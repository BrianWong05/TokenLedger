use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::Value;

use super::codex_repair::{logs_of_old_records, repair};
use super::ctx::{self, est};
use super::{find_files_by_identity, unchanged};
use crate::db;
use crate::limits_artifact::window_key;
use crate::time::iso_to_epoch;
use crate::types::{
    FileState, LimitReading, ModelScope, ReadingProvenance, SourceScanResult, UsageEvent,
};

/// Stays 1. Versions 0.2.0 to 0.4.6 delete and book anew whatever they find under
/// another number, and with it the Requests that only the Ledger still holds
/// (ADR-0028). To have every log read again, clear the scan state instead.
const PARSER_VERSION: i64 = 1;

/// One `rate_limits` slot, with the block's own identity and plan beside it →
/// a Reading, or None when that window does not exist.
/// A null slot is an absent window, never a window at zero; a slot missing the
/// duration or the reset instant cannot be keyed or placed on a time axis, so it
/// is likewise no window. The key comes from the duration and never from the
/// `primary`/`secondary` slot: the slot is a position, not a window — in the
/// local corpus `primary` carries the 7-day window in 88% of observations and
/// the 5-hour one in the rest (#104). ponytail: `resets_in_seconds` (Codex
/// ≤ 0.47) is not read — reading it as an epoch would date the window to 1970.
/// Convert it here if pre-0.48 Artifacts ever turn up.
fn slot_reading(
    slot: Option<&Value>,
    limit_id: &str,
    plan: Option<&str>,
    observed_at: i64,
    source_order: i64,
) -> Option<LimitReading> {
    let slot = slot.filter(|s| !s.is_null())?;
    let used_pct = slot.get("used_percent").and_then(|v| v.as_f64())?;
    let window_minutes = slot.get("window_minutes").and_then(|v| v.as_i64())?;
    // Absolute unix seconds since Codex 0.48; a 0.48.0 pre-release wrote the
    // same field as an RFC3339 string.
    let resets_at = slot
        .get("resets_at")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(iso_to_epoch)))?;
    Some(LimitReading {
        source: "codex".to_string(),
        window_key: window_key(window_minutes),
        window_minutes: Some(window_minutes),
        used_pct,
        resets_at,
        observed_at,
        via: "logs".to_string(),
        plan: plan.map(str::to_string),
        provenance: evidence(limit_id, window_minutes, source_order),
    })
}

/// What a rollout proves about a Reading beyond its figures.
///
/// **Limit identity** is the vendor's own entitlement id with the *canonical*
/// duration of the window it meters, through the same `window_key` grammar the
/// Reading is stored under — one entitlement meters more than one window, and
/// upstream rounding drifts (#104), so a raw 10081 must not start a new Series
/// from the 10080 before it. The `primary`/`secondary` slot never enters it:
/// the slot is a position, and the local corpus carries the weekly window in
/// `primary` in 88% of the blocks it wrote and the five-hour one in the rest.
///
/// **Metering regime** names the meter the adapter can document: the
/// `rate_limits` block itself, whose windows and percentages are what a Reading
/// is made of. It is deliberately constant. `credits`, `individual_limit`,
/// `spend_control_reached` and `rate_limit_reached_type` stay out — every one of
/// them is a state a meter passes through rather than a meter, and `has_credits`
/// in particular flips as a balance depletes, which would split a Series
/// mid-epoch over nothing. None of them has ever been anything but false or null
/// across the whole local corpus, so nothing here is evidence of a second
/// regime; when one turns up, this identity changes deliberately.
///
/// **Model scope** is `all`: the Codex general window meters the whole Source,
/// so every Codex Usage Record participates, Unattributed Usage included.
///
/// **Source order** is the line's byte offset, which orders the Readings one
/// rollout wrote inside a second they share. It means nothing across rollouts,
/// and the column carries no Artifact identity, so a consumer cannot tell a
/// comparable pair from an incomparable one: Readings sharing an `observed_at`
/// must be treated as unordered, and bound no interval, unless something proves
/// they came from one Artifact. Ingest keeps the first offset written rather
/// than the newest, so the order a Reading was given does not move under it.
///
/// **Account identity and completeness coverage stay unknown.** A rollout names
/// no account: the only account ids in the corpus belong to third-party payloads
/// inside tool results, which are user content the Ledger never persists
/// (ADR-0011). Stamping Records with whoever is signed in at scan time would
/// claim a fact no observation proves — a rollout read today may have been
/// written under another account — so Codex stays truthfully Blocked until an
/// account and coverage chain proves otherwise.
fn evidence(limit_id: &str, window_minutes: i64, source_order: i64) -> ReadingProvenance {
    ReadingProvenance {
        limit_id: Some(format!("{limit_id}:{}", window_key(window_minutes))),
        metering_regime: Some("codex:rate_limits".to_string()),
        model_scope: Some(ModelScope::All),
        source_order: Some(source_order),
        account_id: None,
        covered_from: None,
        external_activity: None,
    }
}

/// A rollout file, plain or packed: Codex compresses a log left idle for a week
/// and unpacks it again to go on with the Session.
fn is_rollout(path: &Path) -> bool {
    let name = path.to_string_lossy();
    name.ends_with(".jsonl") || name.ends_with(".jsonl.zst")
}

fn is_packed(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "zst")
}

/// The Session a rollout belongs to: its file name, however the file is packed.
pub(super) fn session_of(path: &Path) -> String {
    let plain = if is_packed(path) { path.with_extension("") } else { path.to_path_buf() };
    plain.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

pub(super) fn open_rollout(path: &Path) -> std::io::Result<Box<dyn BufRead>> {
    let file = std::fs::File::open(path)?;
    Ok(if is_packed(path) {
        Box::new(BufReader::new(zstd::Decoder::new(file)?))
    } else {
        Box::new(BufReader::new(file))
    })
}

/// Scan all rollout files under the ordered Session roots.
/// Missing directories → zero events, no error. Only the default root donates
/// Limit Readings; later roots donate Usage and Context only.
pub fn scan_codex(conn: &mut Connection, session_roots: &[PathBuf]) -> SourceScanResult {
    let mut result = SourceScanResult::default();
    let mut aliases = Vec::new();
    let mut seen = HashSet::new();
    let mut rollouts = Vec::new();
    let named = match logs_of_old_records(conn) {
        Ok(logs) => logs,
        Err(e) => {
            result.error = Some(e.to_string());
            return result;
        }
    };
    for (index, root) in session_roots.iter().chain(&named).enumerate() {
        let mut files = Vec::new();
        find_files_by_identity(root, is_rollout, &mut files, &mut aliases, &mut seen);
        for path in files {
            // Packing and unpacking both leave the two files side by side for a
            // moment. Codex then goes by the plain one, and so does the scan.
            if !(is_packed(&path) && path.with_extension("").is_file()) {
                rollouts.push((path, index));
            }
        }
    }
    // The log read last gives a Session's tool calls. So that is the one Codex wrote
    // last and, of two alike, not the one that only old Records name.
    rollouts.sort_by_cached_key(|(path, root)| {
        let written = path.metadata().and_then(|m| m.modified()).ok();
        (session_of(path), written, *root < session_roots.len())
    });
    let winners: HashSet<&Path> = rollouts.iter().map(|(path, _)| path.as_path()).collect();
    match repair(conn, &winners) {
        // The Overview asks again only when a scan has news.
        Ok(repaired) => result.events_inserted += u64::from(repaired),
        Err(e) => {
            result.error = Some(format!("earlier Records could not be repaired: {e}"));
            return result;
        }
    }
    // Every physical copy of a session is read, never just the first root's:
    // same-stem copies mint the same dedup_key (see `request_key`), so
    // Usage dedupes on content and not on root order, and the session-scoped
    // Context clear in `scan_file` keeps ctx_tools single. Electing one copy
    // by root position instead would let the frozen copy a `cp -a ~/.codex`
    // leaves behind shadow the live session for good.
    for (path, root) in &rollouts {
        match scan_file(conn, path, *root == 0) {
            Ok((inserted, skipped, readings)) => {
                result.events_inserted += inserted;
                result.lines_skipped += skipped;
                result.limit_readings += readings;
            }
            Err(e) => result.error = Some(e),
        }
    }
    for path in &aliases {
        if winners.contains(path.as_path()) {
            continue;
        }
        let source_file = path.to_string_lossy();
        if let Err(error) = db::clear_file_state(conn, &source_file)
            .and_then(|_| db::clear_ctx_tools_for_file(conn, &source_file))
        {
            result.error = Some(error.to_string());
        }
    }
    result
}

pub(super) struct ParsedCodexFile {
    pub(super) events: Vec<UsageEvent>,
    tool_rows: Vec<(String, i64, i64, i64)>,
    readings: Vec<LimitReading>,
    skipped: u64,
}

/// A Request's name: the running total it brought its Session to. Codex rewrites
/// its logs, cuts them down and packs them, so a line's position names nothing;
/// the total moves with every Request the log counts and is copied along
/// unchanged (ADR-0028).
pub(super) fn request_key(session: &str, [input, cached, output]: Tokens) -> String {
    format!("codex-total:{session}:{input}/{cached}/{output}")
}

/// Input, cached and output tokens the way Codex counts them: the cached ones
/// are part of the input.
pub(super) type Tokens = [i64; 3];

pub(super) fn tokens(usage: &Value) -> Tokens {
    ["input_tokens", "cached_input_tokens", "output_tokens"]
        .map(|name| usage.get(name).and_then(|x| x.as_i64()).unwrap_or(0))
}

/// When a UUIDv7 was minted, in milliseconds. None for any other id.
fn minted_at(id: &str) -> Option<i64> {
    let millis = [id.get(..8)?, id.get(9..13)?].concat();
    let is_v7 = id.len() == 36 && id.as_bytes()[14] == b'7';
    is_v7.then(|| i64::from_str_radix(&millis, 16).ok())?
}

// Pure parse core (no Connection): codex re-parses each changed file in full.
pub(super) fn parse_file(
    mut log: impl BufRead,
    session: &str,
    path_str: &str,
) -> std::io::Result<ParsedCodexFile> {
    let mut tool_rows: Vec<(String, i64, i64, i64)> = Vec::new();
    let mut call_names: std::collections::HashMap<String, String> = std::collections::HashMap::new();

    let mut events: Vec<UsageEvent> = Vec::new();
    let mut readings: Vec<LimitReading> = Vec::new();
    let mut skipped: u64 = 0;
    let mut model: Option<String> = None;
    let mut cwd: Option<String> = None;
    // Forked and subagent rollouts replay their parent's history under rewritten
    // envelope timestamps (#104). Advance the cumulative counters through that
    // prefix, but emit nothing until the child's own first turn. The parent's
    // turns are replayed too, so a `turn_context` alone does not end it: a turn's
    // id says when it was minted, and a replayed one is older than the child.
    let mut replay = false;
    let mut started = false;
    let mut born: Option<i64> = None;
    // Previous cumulative snapshot (raw, unclamped), and what stood beside it.
    let mut prev: Tokens = [0; 3];
    let mut prev_own: Option<Value> = None;
    // Whether that total is this Session's own. Only then is all that came on top of
    // it the Session's, too. One whose log names no other begins with nothing used.
    let mut own_past = false;
    // Whether the first total may be that of another log, from which this one goes
    // on. A response of its own is known by the record before it.
    let mut takes_over = false;
    let mut recorded: Option<Tokens> = None;
    let mut prev_reasoning: i64 = 0;
    let mut prev_cache_write: i64 = 0;
    // Running composition for context attribution (est. tokens, bytes/4).
    // Toolcall content is a subset of messages (schema subset rule); shares
    // normalize over known content so the unattributable system prompt is
    // absorbed proportionally and the partition sums to billed exactly.
    let mut msg_est: i64 = 0;
    let mut tool_est: i64 = 0;
    let mut reas_est: i64 = 0;

    let mut offset: usize = 0;
    let mut line = Vec::new();
    loop {
        let line_offset = offset;
        line.clear();
        offset += log.read_until(b'\n', &mut line)?;
        if offset == line_offset {
            break;
        }
        let trimmed = line.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        let v: Value = match serde_json::from_slice(trimmed) {
            Ok(v) => v,
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        let typ = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match typ {
            "session_meta" => {
                if let Some(c) = v.pointer("/payload/cwd").and_then(|c| c.as_str()) {
                    cwd = Some(c.to_string());
                }
                if !started {
                    replay |= v.pointer("/payload/forked_from_id").is_some_and(|f| !f.is_null())
                        || v.pointer("/payload/parent_thread_id").is_some_and(|p| !p.is_null())
                        || v.pointer("/payload/thread_source").and_then(|s| s.as_str())
                            == Some("subagent")
                        // All that Codex 0.119 to 0.128 say of a subagent that was
                        // given only the last turns of its parent.
                        || v.pointer("/payload/source/subagent/thread_spawn").is_some();
                }
                // The first is the log's own; a replay brings the parent's along.
                if born.is_none() {
                    born = v.pointer("/payload/id").and_then(|i| i.as_str()).and_then(minted_at);
                    let goes_on = v.pointer("/payload/history_base").is_some_and(|b| !b.is_null());
                    own_past = !replay && !goes_on;
                    // Builds before 0.153 write no `token_usage_record` to go by.
                    let build = v.pointer("/payload/cli_version").and_then(|c| c.as_str());
                    let mut build =
                        build.unwrap_or("").split('.').map_while(|n| n.parse::<u32>().ok());
                    takes_over = goes_on && (build.next(), build.next()) >= (Some(0), Some(153));
                }
            }
            "token_usage_record" => recorded = v.pointer("/payload/usage").map(tokens),
            "turn_context" => {
                if let Some(m) = v.pointer("/payload/model").and_then(|m| m.as_str()) {
                    model = (!m.trim().is_empty() && !m.eq_ignore_ascii_case("unknown"))
                        .then(|| m.to_string());
                }
                started = true;
                // Without the two ids the first turn has to do, as it always did.
                let turn = v.pointer("/payload/turn_id").and_then(|t| t.as_str());
                if let (true, Some(born), Some(turn)) = (replay, born, turn) {
                    replay = minted_at(turn).is_none_or(|at| at < born);
                } else {
                    replay = false;
                }
            }
            "response_item" => {
                let payload = match v.get("payload") {
                    Some(p) => p,
                    None => continue,
                };
                let bytes = serde_json::to_string(payload).map(|s| s.len()).unwrap_or(0);
                match payload.get("type").and_then(|t| t.as_str()) {
                    Some("message") => {
                        msg_est += est(bytes);
                        if payload.get("role").and_then(|r| r.as_str()) == Some("user") {
                            reas_est = 0; // user turn: reasoning leaves the context
                        }
                    }
                    Some("function_call") | Some("function_call_output") => {
                        msg_est += est(bytes); // subset rule: tool ⊆ messages
                        tool_est += est(bytes);
                        let ts = v.get("timestamp").and_then(|t| t.as_str()).and_then(iso_to_epoch).unwrap_or(0);
                        let is_call = payload.get("type").and_then(|t| t.as_str()) == Some("function_call");
                        let name = if is_call {
                            let n = payload.get("name").and_then(|n| n.as_str()).unwrap_or("unknown").to_string();
                            if let Some(id) = payload.get("call_id").and_then(|c| c.as_str()) {
                                call_names.insert(id.to_string(), n.clone());
                            }
                            n
                        } else {
                            payload
                                .get("call_id")
                                .and_then(|c| c.as_str())
                                .and_then(|id| call_names.get(id))
                                .cloned()
                                .unwrap_or_else(|| "unknown".to_string())
                        };
                        if !replay {
                            tool_rows.push((name, est(bytes), if is_call { 1 } else { 0 }, ts));
                        }
                    }
                    Some("reasoning") => reas_est += est(bytes),
                    _ => {}
                }
            }
            "event_msg" => {
                let payload = match v.get("payload") {
                    Some(p) => p,
                    None => continue,
                };
                if payload.get("type").and_then(|t| t.as_str()) != Some("token_count") {
                    continue;
                }

                // `rate_limits` is a sibling of `info`, so it must be read before
                // any of the token-count skips below: a snapshot whose token
                // deltas are all zero still carries a perfectly good Limit
                // Reading, and the `info: null` control lines carry them too.
                if !replay {
                    if let Some(limits) = payload.get("rate_limits").filter(|l| !l.is_null()) {
                        // A `limit_id` other than "codex" is a different
                        // entitlement: `"premium"` is the fingerprint of a
                        // refused 429 carrying an empty snapshot (#104), and
                        // taking it as "the newest reading" would blank a gauge
                        // that had good data one line earlier.
                        // A snapshot whose envelope carries no readable stamp
                        // cannot be placed in time, and `observed_at` is part of
                        // a Reading's identity: taken as 0 it would claim 1970
                        // and sort before every anchor evidence has. Rejected
                        // like a slot missing its own reset instant.
                        let stamp = v
                            .get("timestamp")
                            .and_then(|t| t.as_str())
                            .and_then(iso_to_epoch);
                        // The matched literal travels on as the Limit identity,
                        // so what a Reading stores is bounded here where it is
                        // proven rather than re-read from the payload (ADR-0011).
                        if let (Some(observed_at), Some(limit_id @ "codex")) =
                            (stamp, limits.get("limit_id").and_then(|i| i.as_str()))
                        {
                            // Extracted beside `limit_id`, so what a Reading is
                            // made of travels together rather than the block
                            // being reached back into per slot.
                            let plan = limits.get("plan_type").and_then(|p| p.as_str());
                            readings.extend(
                                [limits.get("primary"), limits.get("secondary")]
                                    .into_iter()
                                    .flat_map(|slot| {
                                        slot_reading(
                                            slot,
                                            limit_id,
                                            plan,
                                            observed_at,
                                            line_offset as i64,
                                        )
                                    }),
                            );
                        }
                    }
                }

                // Skip info:null control lines.
                let info = match payload.get("info") {
                    Some(i) if !i.is_null() => i,
                    _ => continue,
                };
                let usage = match info.get("total_token_usage") {
                    Some(u) => u,
                    None => continue,
                };
                let running = tokens(usage);
                // What the Request used by Codex's own account, beside the total. A
                // response that broke off moves the total alone (Codex 0.163 and
                // later): beside it stands what stood beside the total before, or
                // nothing.
                let own = info.get("last_token_usage");
                let told = own != prev_own.as_ref()
                    && (!own_past || own.map(tokens) != Some([0; 3]));
                prev_own = own.cloned();
                let own = own.filter(|_| told);
                // The same total again is the same Request again. prev_reasoning is
                // intentionally NOT advanced before this skip: where steps are
                // measured, a reasoning-only advance on a skipped line rides along
                // with the next token-bearing event instead of being lost.
                if running == prev {
                    continue;
                }
                // Cumulative like the rest, but Option: an absent field is this
                // build reporting no cache writes, never a measured zero. Held as
                // Option so prev_cache_write tracks only snapshots that carried a
                // figure — a field that vanishes and returns then books its true
                // increment instead of its whole cumulative total a second time.
                // (First appearance books the running total on one event, exactly
                // as prev does from 0 at the head of a Session.)
                let figure = |of: &Value, name: &str| of.get(name).and_then(|x| x.as_i64());
                let cur_cache_write = figure(usage, "cache_write_input_tokens");

                // The step between two totals is the same figure nearly everywhere.
                // But the first total of a log can hold a past that is not in it, and
                // a counter can start over, so the step only stands in where Codex
                // does not say what the Request used.
                let used = |name: &str, step: i64| {
                    own.map_or(step, |own| figure(own, name).unwrap_or(0)).max(0)
                };
                let d_input = used("input_tokens", running[0] - prev[0]);
                let d_cached = used("cached_input_tokens", running[1] - prev[1]);
                let d_output = used("output_tokens", running[2] - prev[2]);
                let d_cache_write = used(
                    "cache_write_input_tokens",
                    cur_cache_write.map_or(0, |cur| cur - prev_cache_write),
                );

                // Containment is Codex's own: codex-rs maps both figures out of
                // `input_tokens_details` (`cached_tokens` / `cache_write_tokens`),
                // so each is a detail *of* input_tokens. Together they can saturate
                // the prompt — OpenAI's own fixture is 100 = 40 cached + 60 written
                // — but never exceed it. A step that says otherwise has had its
                // shape moved under us: skip it and count it, the way grok.rs
                // rejects the same contradiction, rather than clamp Input to 0 and
                // book a prompt total the Source never reported. Not observed once
                // in 33,467 local delta steps (TOKL-27). No prev has advanced yet,
                // so where steps are measured the next trustworthy snapshot measures
                // from the last trustworthy one and the step is dropped, not lost.
                if d_cached + d_cache_write > d_input {
                    skipped += 1;
                    continue;
                }

                // Whatever else the total took has no line of its own: a turn taken
                // back, which Codex leaves out when it rewrites a log, or a response
                // it sampled again. It goes by the total it brought the Session to,
                // so what was booked while its line was there is not booked twice.
                let before = own.map_or(prev, |own| {
                    let own = tokens(own);
                    [0, 1, 2].map(|n| running[n] - own[n])
                });
                let unlisted = [0, 1, 2].map(|n| before[n] - prev[n]);
                let has_unlisted = own_past
                    && unlisted != [0; 3]
                    && (0..=unlisted[0]).contains(&unlisted[1])
                    && unlisted[2] >= 0;

                // Codex takes over the total of the other log and the figure beside it,
                // and writes them down even if the first response did not finish.
                let taken_over = takes_over && own.map(tokens) != recorded;

                prev = running;
                own_past = !replay;
                takes_over = false;
                if let Some(cur) = cur_cache_write {
                    prev_cache_write = cur;
                }
                // reasoning_output_tokens is cumulative like the other fields.
                // Absent field => this source/build doesn't report reasoning => None.
                let reasoning = figure(usage, "reasoning_output_tokens").map(|cur| {
                    let d = used("reasoning_output_tokens", cur - prev_reasoning);
                    prev_reasoning = cur;
                    d
                });

                // Keep the three prompt buckets mutually exclusive per ADR-0001.
                let input = (d_input - d_cached - d_cache_write).max(0);
                let cache_read = d_cached;
                let cache_write = d_cache_write;
                let output = d_output;
                // A total restated without a Request, as at the head of a cut log.
                if input == 0 && cache_read == 0 && cache_write == 0 && output == 0 {
                    continue;
                }

                if replay || taken_over {
                    continue;
                }

                let ts = v
                    .get("timestamp")
                    .and_then(|t| t.as_str())
                    .and_then(iso_to_epoch)
                    .unwrap_or(0);

                let billed = input + cache_read + cache_write;
                let total = msg_est + reas_est;
                let ctx = if total > 0 && billed > 0 {
                    let mut ctx = ctx::Composition {
                        msg: msg_est,
                        tool: tool_est,
                        reas: reas_est,
                        ..Default::default()
                    }
                    .attribute(billed);
                    // Codex logs cannot observe the system prompt, mcp, or skill
                    // content: null those categories (None vs Some(0) is
                    // load-bearing — the e2e suite asserts it).
                    ctx.system = None;
                    ctx.mcp = None;
                    ctx.skills = None;
                    ctx
                } else {
                    crate::types::CtxTokens::default()
                };

                let request = UsageEvent {
                    dedup_key: request_key(session, running),
                    source: "codex".to_string(),
                    timestamp: ts,
                    model: model.clone(),
                    project: cwd.clone(),
                    api_calls: 1,
                    input_tokens: input,
                    output_tokens: output,
                    cache_read_tokens: cache_read,
                    // ponytail: Codex names no TTL, so every write goes to the
                    // 5-minute bucket; split it if a token_count ever distinguishes
                    // the two.
                    cache_write_5m_tokens: cache_write,
                    cache_write_1h_tokens: 0,
                    source_file: path_str.to_string(),
                    session_id: Some(session.to_string()),
                    reasoning_tokens: reasoning,
                    ctx,
                };
                if has_unlisted {
                    let [input, cached, output] = unlisted;
                    events.push(UsageEvent {
                        dedup_key: request_key(session, before),
                        input_tokens: input - cached,
                        output_tokens: output,
                        cache_read_tokens: cached,
                        cache_write_5m_tokens: 0,
                        reasoning_tokens: None,
                        ctx: Default::default(),
                        ..request.clone()
                    });
                }
                events.push(request);
            }
            _ => {}
        }
    }

    Ok(ParsedCodexFile { events, tool_rows, readings, skipped })
}

/// Returns (events_inserted, lines_skipped, limit_readings_written) for one file.
fn scan_file(
    conn: &mut Connection,
    path: &Path,
    include_limit_readings: bool,
) -> Result<(u64, u64, u64), String> {
    let path_str = path.to_string_lossy().to_string();
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    let size = meta.len() as i64;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // Unchanged file → skip (full re-parse only on change).
    let state = FileState {
        size,
        mtime,
        byte_offset: PARSER_VERSION,
    };
    if unchanged(conn, path, &state) {
        return Ok((0, 0, 0));
    }

    let session = session_of(path);
    let parsed = open_rollout(path)
        .and_then(|log| parse_file(log, &session, &path_str))
        .map_err(|e| format!("{path_str}: {e}"))?;

    // Codex re-parses changed files in full.
    db::clear_codex_ctx_tools_for_session(conn, &session).map_err(|e| e.to_string())?;
    let inserted = db::insert_new_events(conn, &parsed.events).map_err(|e| e.to_string())?;
    let readings = if include_limit_readings {
        db::insert_limit_readings(conn, &parsed.readings).map_err(|e| e.to_string())?
    } else {
        0
    };
    db::add_ctx_tool_rows(conn, "codex", &path_str, &parsed.tool_rows).map_err(|e| e.to_string())?;
    db::set_file_state(conn, &path_str, state).map_err(|e| e.to_string())?;
    Ok((inserted, parsed.skipped, readings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_db;
    use crate::queries::{ctx_tools, Filters};

    fn fixture_root() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex")
    }

    #[test]
    fn codex_cumulative_delta_and_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();

        let r = scan_codex(&mut conn, &[fixture_root()]);
        assert_eq!(r.error, None, "no error expected");
        assert_eq!(r.events_inserted, 2, "info:null + duplicate snapshot dropped");
        assert_eq!(r.lines_skipped, 0, "no malformed lines");

        let (n, si, sc, so): (i64, i64, i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), SUM(input_tokens), SUM(cache_read_tokens), SUM(output_tokens) \
                 FROM events WHERE source='codex'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(n, 2);
        // Adapter total equals the file's FINAL snapshot, not the naive sum.
        assert_eq!(si, 150, "input excludes cached, summed via deltas");
        assert_eq!(sc, 100, "cache_read = cached deltas");
        assert_eq!(so, 30, "output deltas");
        assert_eq!(si + sc, 250, "input+cache_read == final cumulative input_tokens");

        // Model tracked from turn_context; project from session_meta.
        let model: String = conn
            .query_row("SELECT DISTINCT model FROM events WHERE source='codex'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(model, "gpt-5.4");
        let project: String = conn
            .query_row("SELECT DISTINCT project FROM events WHERE source='codex'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(project, "/Users/dev/projects/alpha");

        // Timestamps parsed from the token_count line's ISO field.
        let (min_ts, max_ts): (i64, i64) = conn
            .query_row("SELECT MIN(timestamp), MAX(timestamp) FROM events WHERE source='codex'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(min_ts, 1777122208);
        assert_eq!(max_ts, 1777122215);

        // Re-scan is idempotent: unchanged file inserts nothing, totals stable.
        let r2 = scan_codex(&mut conn, &[fixture_root()]);
        assert_eq!(r2.events_inserted, 0, "unchanged file skipped");
        let n2: i64 = conn
            .query_row("SELECT COUNT(*) FROM events WHERE source='codex'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n2, 2);
    }

    fn write_rollout(dir: &std::path::Path, name: &str, lines: &[&str]) -> std::path::PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, lines.join("\n") + "\n").unwrap();
        p
    }

    #[test]
    fn a_truncated_rollout_does_not_delete_ledger_history() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let path = write_rollout(
            &root,
            "rollout.jsonl",
            &[
                r#"{"type":"session_meta","timestamp":"2026-08-12T12:00:00.000Z","payload":{"id":"parent","thread_source":"user","cwd":"/p"}}"#,
                r#"{"type":"turn_context","timestamp":"2026-08-12T12:00:01.000Z","payload":{"model":"gpt-5.6-sol"}}"#,
                r#"{"type":"event_msg","timestamp":"2026-08-12T12:00:02.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":20,"output_tokens":10,"total_tokens":110}}}}"#,
                r#"{"type":"event_msg","timestamp":"2026-08-12T12:00:03.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":200,"cached_input_tokens":40,"output_tokens":20,"total_tokens":220}}}}"#,
            ],
        );
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        scan_codex(&mut conn, std::slice::from_ref(&root));

        std::fs::write(&path, "{\"type\":\"session_meta\"}\n").unwrap();
        scan_codex(&mut conn, std::slice::from_ref(&root));

        let rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM events WHERE source = 'codex'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 2, "a normal rescan must never erase prior usage");
    }

    #[test]
    fn codex_reasoning_deltas_and_session_id() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        write_rollout(&root, "rollout-2026-04-23-abc.jsonl", &[
            r#"{"type":"session_meta","timestamp":"2026-04-23T12:23:20.000Z","payload":{"id":"sess-1","cwd":"/Users/dev/projects/alpha"}}"#,
            r#"{"type":"turn_context","timestamp":"2026-04-23T12:23:25.000Z","payload":{"model":"gpt-5.4"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-04-23T12:23:28.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":20,"output_tokens":50,"reasoning_output_tokens":10,"total_tokens":150}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-04-23T12:23:35.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":200,"cached_input_tokens":60,"output_tokens":90,"reasoning_output_tokens":25,"total_tokens":290}}}}"#,
        ]);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let r = scan_codex(&mut conn, std::slice::from_ref(&root));
        assert_eq!(r.events_inserted, 2);

        let rows: Vec<(Option<String>, Option<i64>)> = {
            let mut stmt = conn
                .prepare("SELECT session_id, reasoning_tokens FROM events WHERE source='codex' ORDER BY timestamp")
                .unwrap();
            let it = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            it.collect::<rusqlite::Result<Vec<_>>>().unwrap()
        };
        assert_eq!(rows[0], (Some("rollout-2026-04-23-abc".to_string()), Some(10)));
        assert_eq!(rows[1], (Some("rollout-2026-04-23-abc".to_string()), Some(15)));
    }

    #[test]
    fn parent_and_subagent_replays_count_only_sol_work() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        write_rollout(&root, "parent.jsonl", &[
            r#"{"type":"session_meta","timestamp":"2026-08-12T12:00:00.000Z","payload":{"id":"parent","thread_source":"user","cwd":"/p"}}"#,
            r#"{"type":"turn_context","timestamp":"2026-08-12T12:00:01.000Z","payload":{"model":"gpt-5.6-sol"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-08-12T12:00:02.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":20,"output_tokens":10,"total_tokens":110}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-08-12T12:00:03.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":200,"cached_input_tokens":40,"output_tokens":20,"total_tokens":220}}}}"#,
        ]);
        write_rollout(&root, "child-1.jsonl", &[
            r#"{"type":"session_meta","timestamp":"2026-08-12T12:05:00.000Z","payload":{"id":"child-1","parent_thread_id":"parent","thread_source":"subagent","cwd":"/p"}}"#,
            r#"{"type":"session_meta","timestamp":"2026-08-12T12:05:00.001Z","payload":{"id":"parent","thread_source":"user","cwd":"/p"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-08-12T12:05:00.002Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":20,"output_tokens":10,"total_tokens":110}}}}"#,
            r#"{"type":"turn_context","timestamp":"2026-08-12T12:05:01.000Z","payload":{"model":"gpt-5.6-sol"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-08-12T12:05:02.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":130,"cached_input_tokens":30,"output_tokens":17,"total_tokens":147}}}}"#,
        ]);
        write_rollout(&root, "child-2.jsonl", &[
            r#"{"type":"session_meta","timestamp":"2026-08-12T12:10:00.000Z","payload":{"id":"child-2","forked_from_id":"parent","thread_source":"user","cwd":"/p"}}"#,
            r#"{"type":"session_meta","timestamp":"2026-08-12T12:10:00.001Z","payload":{"id":"parent","thread_source":"user","cwd":"/p"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-08-12T12:10:00.002Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":200,"cached_input_tokens":40,"output_tokens":20,"total_tokens":220}}}}"#,
            r#"{"type":"turn_context","timestamp":"2026-08-12T12:10:01.000Z","payload":{"model":"gpt-5.6-sol"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-08-12T12:10:02.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":240,"cached_input_tokens":50,"output_tokens":29,"total_tokens":269}}}}"#,
        ]);

        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let result = scan_codex(&mut conn, std::slice::from_ref(&root));
        assert_eq!(result.events_inserted, 4, "two parent requests plus two child requests");
        let (tokens, requests, sol, other): (i64, i64, i64, i64) = conn
            .query_row(
                "SELECT SUM(input_tokens + output_tokens + cache_read_tokens), \
                        SUM(api_calls), \
                        COUNT(*) FILTER (WHERE model = 'gpt-5.6-sol'), \
                        COUNT(*) FILTER (WHERE model IS NULL OR model <> 'gpt-5.6-sol') \
                 FROM events WHERE source = 'codex'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(tokens, 306, "parent 220 + child deltas 37 + 49; replay prefixes excluded");
        assert_eq!((requests, sol, other), (4, 4, 0));
    }

    #[test]
    fn codex_reasoning_only_snapshot_rides_along() {
        // A snapshot whose input/cached/output are unchanged but whose
        // reasoning advanced must not lose those reasoning tokens: the line is
        // skipped, prev_reasoning stays put, and the next token-bearing event
        // books the accumulated delta.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        write_rollout(&root, "rollout-2026-04-25-ghi.jsonl", &[
            r#"{"type":"event_msg","timestamp":"2026-04-25T09:00:00.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":50,"reasoning_output_tokens":10,"total_tokens":150}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-04-25T09:00:05.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":50,"reasoning_output_tokens":25,"total_tokens":150}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-04-25T09:00:10.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":150,"cached_input_tokens":0,"output_tokens":80,"reasoning_output_tokens":30,"total_tokens":230}}}}"#,
        ]);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let r = scan_codex(&mut conn, std::slice::from_ref(&root));
        assert_eq!(r.events_inserted, 2, "reasoning-only line still skipped as an event");
        let total: i64 = conn
            .query_row(
                "SELECT SUM(reasoning_tokens) FROM events WHERE source='codex'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(total, 30, "sum of reasoning deltas equals the final cumulative value");
    }

    #[test]
    fn codex_cache_write_is_booked_to_five_minutes_and_excluded_from_input() {
        // cache_write_input_tokens is cumulative and sits *inside* input_tokens:
        // codex-rs builds it from `input_tokens_details.cache_write_tokens`,
        // the sibling of the `cached_tokens` this adapter already subtracts, so
        // ADR-0001 requires Input to exclude both. The first line here is the
        // exact payload OpenAI's own parser test asserts — 100 = 40 cached + 60
        // written — which is also the saturating case: Input Tokens are
        // legitimately 0 while 100 tokens of prompt were billed.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        write_rollout(&root, "rollout-2026-08-20-cw.jsonl", &[
            r#"{"type":"event_msg","timestamp":"2026-08-20T09:00:00.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":40,"cache_write_input_tokens":60,"output_tokens":10,"reasoning_output_tokens":5,"total_tokens":110}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-08-20T09:00:05.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":250,"cached_input_tokens":90,"cache_write_input_tokens":100,"output_tokens":30,"reasoning_output_tokens":12,"total_tokens":280}}}}"#,
        ]);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let r = scan_codex(&mut conn, std::slice::from_ref(&root));
        assert_eq!(r.events_inserted, 2);

        let rows: Vec<(i64, i64, i64, i64)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT input_tokens, cache_read_tokens, cache_write_5m_tokens, \
                            cache_write_1h_tokens \
                     FROM events WHERE source='codex' ORDER BY timestamp",
                )
                .unwrap();
            let it = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .unwrap();
            it.collect::<rusqlite::Result<Vec<_>>>().unwrap()
        };
        assert_eq!(rows[0], (0, 40, 60, 0), "cache saturates the prompt: Input is 0");
        assert_eq!(rows[1], (60, 50, 40, 0), "deltas: 150 - 50 cached - 40 written");

        // The three prompt buckets partition the final cumulative input_tokens:
        // nothing double counted, nothing dropped. Codex names no TTL, so every
        // write lands in the 5-minute bucket.
        let prompt: i64 = conn
            .query_row(
                "SELECT SUM(input_tokens + cache_read_tokens + cache_write_5m_tokens) \
                 FROM events WHERE source='codex'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(prompt, 250, "exclusive buckets sum to the reported prompt");
    }

    #[test]
    fn codex_cache_write_only_snapshot_is_still_booked() {
        // A snapshot whose whole advance is a cache write: Input, Cache Read and
        // Output all net to zero. The all-zero-delta skip must not swallow it.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        write_rollout(&root, "rollout-2026-08-20-cwonly.jsonl", &[
            r#"{"type":"event_msg","timestamp":"2026-08-20T10:00:00.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":10,"total_tokens":110}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-08-20T10:00:05.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":140,"cached_input_tokens":0,"cache_write_input_tokens":40,"output_tokens":10,"total_tokens":150}}}}"#,
        ]);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let r = scan_codex(&mut conn, std::slice::from_ref(&root));
        assert_eq!(r.events_inserted, 2, "the cache-write-only advance is an event");

        let (input, write): (i64, i64) = conn
            .query_row(
                "SELECT SUM(input_tokens), SUM(cache_write_5m_tokens) \
                 FROM events WHERE source='codex'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((input, write), (100, 40), "the 40 written tokens survive");
    }

    #[test]
    fn codex_absent_cache_write_field_leaves_input_unchanged() {
        // 9,429 of 33,476 real token_count events never report the field
        // (measured across 335 local Sessions, TOKL-27). Absent is not a measured
        // zero: those Sessions must book exactly what they book today.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        write_rollout(&root, "rollout-2026-08-20-nocw.jsonl", &[
            r#"{"type":"event_msg","timestamp":"2026-08-20T11:00:00.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":20,"output_tokens":10,"total_tokens":110}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-08-20T11:00:05.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":200,"cached_input_tokens":50,"output_tokens":20,"total_tokens":220}}}}"#,
        ]);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let r = scan_codex(&mut conn, std::slice::from_ref(&root));
        assert_eq!(r.events_inserted, 2);

        let (input, read, write): (i64, i64, i64) = conn
            .query_row(
                "SELECT SUM(input_tokens), SUM(cache_read_tokens), \
                        SUM(cache_write_5m_tokens) \
                 FROM events WHERE source='codex'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((input, read, write), (150, 50, 0), "unchanged from before the field existed");
    }

    #[test]
    fn codex_a_step_whose_cache_exceeds_the_prompt_is_skipped_not_clamped() {
        // cached + written can equal input_tokens but never exceed it. A step
        // that breaks containment is a shape moved under us, so it is counted as
        // a skipped line rather than clamped: clamping books Input 0 *and* still
        // books the excess as cache, inflating the prompt above what Codex said.
        // No prev advances, so the next good snapshot measures from the last good
        // one and the tokens ride along instead of vanishing.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        write_rollout(&root, "rollout-2026-08-20-bad.jsonl", &[
            r#"{"type":"event_msg","timestamp":"2026-08-20T12:00:00.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":10,"total_tokens":110}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-08-20T12:00:05.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":150,"cached_input_tokens":0,"cache_write_input_tokens":80,"output_tokens":20,"total_tokens":170}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-08-20T12:00:10.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":300,"cached_input_tokens":0,"cache_write_input_tokens":80,"output_tokens":30,"total_tokens":330}}}}"#,
        ]);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let r = scan_codex(&mut conn, std::slice::from_ref(&root));
        assert_eq!(
            (r.events_inserted, r.lines_skipped),
            (2, 1),
            "the contradictory step is skipped, and counted"
        );

        let prompt: i64 = conn
            .query_row(
                "SELECT SUM(input_tokens + cache_read_tokens + cache_write_5m_tokens) \
                 FROM events WHERE source='codex'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(prompt, 300, "never more prompt than the Source reported");
    }

    #[test]
    fn codex_cache_write_that_vanishes_and_returns_books_only_its_increment() {
        // The middle snapshot drops the field. prev_cache_write must hold at 30,
        // or the third books its whole cumulative 50 a second time.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        write_rollout(&root, "rollout-2026-08-20-gap.jsonl", &[
            r#"{"type":"event_msg","timestamp":"2026-08-20T13:00:00.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"cache_write_input_tokens":30,"output_tokens":10,"total_tokens":110}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-08-20T13:00:05.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":200,"cached_input_tokens":0,"output_tokens":20,"total_tokens":220}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-08-20T13:00:10.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":300,"cached_input_tokens":0,"cache_write_input_tokens":50,"output_tokens":30,"total_tokens":330}}}}"#,
        ]);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let r = scan_codex(&mut conn, std::slice::from_ref(&root));
        assert_eq!(r.events_inserted, 3);

        let (input, write): (i64, i64) = conn
            .query_row(
                "SELECT SUM(input_tokens), SUM(cache_write_5m_tokens) \
                 FROM events WHERE source='codex'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((input, write), (250, 50), "the final cumulative 50, booked once");
    }

    #[test]
    fn codex_missing_reasoning_field_is_null() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        write_rollout(&root, "rollout-2026-04-24-def.jsonl", &[
            r#"{"type":"event_msg","timestamp":"2026-04-24T09:00:00.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":50,"total_tokens":150}}}}"#,
        ]);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let r = scan_codex(&mut conn, std::slice::from_ref(&root));
        assert_eq!(r.events_inserted, 1);
        let (rt, model): (Option<i64>, Option<String>) = conn
            .query_row(
                "SELECT reasoning_tokens, model FROM events WHERE source='codex'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(rt, None, "absent field means not-reported, never 0");
        assert_eq!(
            model, None,
            "absent Model means unattributed usage, never a sentinel"
        );
    }

    #[test]
    fn codex_attributes_context_from_response_items() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        write_rollout(&root, "rollout-2026-05-01-ctx.jsonl", &[
            r#"{"type":"response_item","timestamp":"2026-05-01T09:00:00.000Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}}"#,
            r#"{"type":"response_item","timestamp":"2026-05-01T09:00:01.000Z","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}]}}"#,
            r#"{"type":"response_item","timestamp":"2026-05-01T09:00:02.000Z","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":[\"ls\"]}"}}"#,
            r#"{"type":"response_item","timestamp":"2026-05-01T09:00:03.000Z","payload":{"type":"function_call_output","output":"cccccccccccccccccccccccccccccccccccccccc"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-05-01T09:00:04.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":900,"cached_input_tokens":100,"output_tokens":50,"total_tokens":950}}}}"#,
        ]);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let r = scan_codex(&mut conn, std::slice::from_ref(&root));
        assert_eq!(r.events_inserted, 1);

        let (cm, cs, cr, ct, ca): (i64, Option<i64>, i64, i64, Option<i64>) = conn
            .query_row(
                "SELECT ctx_messages, ctx_system, ctx_reasoning, ctx_toolcalls, ctx_agents \
                 FROM events WHERE source='codex'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        // billed = Δinput(900, incl. cached) → partition exact over msg+reas.
        assert_eq!(cm + cr, 900, "messages + reasoning == billed (system NULL, absorbed)");
        assert!(cr > 0, "reasoning share attributed");
        assert!(ct > 0 && ct <= cm, "toolcalls ⊆ messages");
        assert_eq!(cs, None, "codex cannot attribute a system prompt");
        assert_eq!(ca, None, "codex has no agent concept");
    }

    #[test]
    fn codex_user_message_resets_reasoning() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        write_rollout(&root, "rollout-2026-05-02-rst.jsonl", &[
            r#"{"type":"response_item","timestamp":"2026-05-02T09:00:00.000Z","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}]}}"#,
            r#"{"type":"response_item","timestamp":"2026-05-02T09:00:01.000Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}}"#,
            r#"{"type":"event_msg","timestamp":"2026-05-02T09:00:02.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":500,"cached_input_tokens":0,"output_tokens":10,"total_tokens":510}}}}"#,
        ]);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        scan_codex(&mut conn, std::slice::from_ref(&root));
        let cr: i64 = conn
            .query_row("SELECT ctx_reasoning FROM events WHERE source='codex'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cr, 0, "user turn strips prior reasoning from context");
    }

    #[test]
    fn codex_populates_ctx_tools_idempotently() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        write_rollout(&root, "rollout-2026-05-03-tools.jsonl", &[
            r#"{"type":"response_item","timestamp":"2026-05-03T09:00:00.000Z","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{\"command\":[\"ls\"]}"}}"#,
            r#"{"type":"response_item","timestamp":"2026-05-03T09:00:01.000Z","payload":{"type":"function_call_output","call_id":"c1","output":"cccccccccccccccccccc"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-05-03T09:00:02.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":10,"total_tokens":110}}}}"#,
        ]);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        scan_codex(&mut conn, std::slice::from_ref(&root));
        let (est1, calls1): (i64, i64) = conn.query_row(
            "SELECT est_tokens, calls FROM ctx_tools WHERE source='codex' AND name='shell'",
            [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert!(est1 > 0);
        assert_eq!(calls1, 1);

        // Touch the file (size/mtime change) → full re-parse must REPLACE rows.
        let fp = root.join("rollout-2026-05-03-tools.jsonl");
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&fp).unwrap();
            writeln!(f, r#"{{"type":"event_msg","timestamp":"2026-05-03T09:00:03.000Z","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":150,"cached_input_tokens":0,"output_tokens":20,"total_tokens":170}}}}}}}}"#).unwrap();
        }
        scan_codex(&mut conn, std::slice::from_ref(&root));
        let (est2, calls2): (i64, i64) = conn.query_row(
            "SELECT est_tokens, calls FROM ctx_tools WHERE source='codex' AND name='shell'",
            [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((est2, calls2), (est1, calls1), "re-parse replaced, not doubled");
    }

    #[test]
    fn codex_dedupes_copied_sessions_across_ordered_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let default_root = tmp.path().join("default/sessions");
        let relocated_root = tmp.path().join("relocated/sessions");
        let default_rollout = write_rollout(
            &default_root,
            "rollout-overlap.jsonl",
            &[
                r#"{"type":"response_item","timestamp":"2026-08-10T03:16:17.000Z","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{\"command\":[\"pwd\"]}"}}"#,
                r#"{"type":"response_item","timestamp":"2026-08-10T03:16:18.000Z","payload":{"type":"function_call_output","call_id":"c1","output":"done"}}"#,
                REAL_BLOCK,
            ],
        );
        std::fs::create_dir_all(&relocated_root).unwrap();
        std::fs::copy(
            &default_rollout,
            relocated_root.join("rollout-overlap.jsonl"),
        )
        .unwrap();
        let relocated_limit = limits_line(
            r#"{"limit_id":"codex","primary":{"used_percent":42.0,"window_minutes":10080,"resets_at":1786879486},"secondary":null,"plan_type":"plus"}"#,
            "2026-08-10T03:20:19.385Z",
        );
        write_rollout(
            &relocated_root,
            "rollout-extra.jsonl",
            &[
                r#"{"type":"response_item","timestamp":"2026-08-10T03:20:17.000Z","payload":{"type":"function_call","call_id":"c2","name":"shell","arguments":"{\"command\":[\"ls\"]}"}}"#,
                r#"{"type":"response_item","timestamp":"2026-08-10T03:20:18.000Z","payload":{"type":"function_call_output","call_id":"c2","output":"done"}}"#,
                &relocated_limit,
            ],
        );

        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let scan = scan_codex(&mut conn, &[default_root, relocated_root]);
        let summary = crate::queries::summary(&conn, &Filters::default()).unwrap();
        let tools = ctx_tools(&conn, &Filters::default()).unwrap();
        let readings: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM limit_readings WHERE source='codex'",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!((scan.events_inserted, summary.requests), (2, 2));
        assert_eq!((tools.len(), tools[0].calls), (1, 2));
        assert_eq!(readings, 1);
    }

    #[test]
    fn codex_reads_the_longer_copy_when_a_stale_same_named_rollout_sits_in_an_earlier_root() {
        // `cp -a ~/.codex ~/codex-home` leaves a frozen copy of every session
        // behind under the default root while the live rollout keeps growing
        // under the relocated one. The two copies share a stem, so electing one
        // per stem hands the session to whichever root is listed first and the
        // live file is never opened again.
        let tmp = tempfile::tempdir().unwrap();
        let default_root = tmp.path().join("default/sessions");
        let relocated_root = tmp.path().join("relocated/sessions");
        let call = r#"{"type":"response_item","timestamp":"2026-08-11T09:00:00.000Z","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{\"command\":[\"ls\"]}"}}"#;
        let output = r#"{"type":"response_item","timestamp":"2026-08-11T09:00:01.000Z","payload":{"type":"function_call_output","call_id":"c1","output":"done"}}"#;
        let first_snapshot = r#"{"type":"event_msg","timestamp":"2026-08-11T09:00:02.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":10,"total_tokens":110}}}}"#;
        let second_snapshot = r#"{"type":"event_msg","timestamp":"2026-08-11T09:05:02.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":200,"cached_input_tokens":0,"output_tokens":90,"total_tokens":290}}}}"#;
        write_rollout(&default_root, "rollout-live.jsonl", &[call, output, first_snapshot]);
        write_rollout(
            &relocated_root,
            "rollout-live.jsonl",
            &[call, output, first_snapshot, second_snapshot],
        );

        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let scan = scan_codex(&mut conn, &[default_root, relocated_root]);
        let summary = crate::queries::summary(&conn, &Filters::default()).unwrap();
        let tools = ctx_tools(&conn, &Filters::default()).unwrap();

        assert!(scan.error.is_none());
        assert_eq!((summary.requests, summary.total_tokens), (2, 290));
        // Both copies replay the same call, and the session-scoped Context clear
        // keeps the drill-down single rather than doubling it.
        assert_eq!((tools.len(), tools[0].calls), (1, 1));
    }

    #[test]
    fn the_log_written_last_gives_the_tool_calls_in_whichever_home_it_is() {
        let call = r#"{"type":"response_item","timestamp":"2026-08-11T09:00:00.000Z","payload":{"type":"function_call","name":"shell"}}"#;
        for live in [0, 1] {
            let tmp = tempfile::tempdir().unwrap();
            let homes = ["a", "b"].map(|home| tmp.path().join(home));
            for (n, home) in homes.iter().enumerate() {
                let calls = if n == live { [call].repeat(2) } else { vec![call] };
                let log = write_rollout(home, "rollout-a.jsonl", &calls);
                let written = std::time::Duration::from_secs(if n == live { 2 } else { 1 });
                let log = std::fs::File::options().write(true).open(log).unwrap();
                log.set_modified(std::time::UNIX_EPOCH + written).unwrap();
            }
            let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
            scan_codex(&mut conn, &homes);
            let tools = ctx_tools(&conn, &Filters::default()).unwrap();
            assert_eq!(tools[0].calls, 2, "home {live}");
        }
    }

    #[test]
    fn codex_missing_default_root_does_not_promote_relocated_limits() {
        let tmp = tempfile::tempdir().unwrap();
        let missing_default = tmp.path().join("missing/sessions");
        let relocated_root = tmp.path().join("relocated/sessions");
        write_rollout(&relocated_root, "rollout-relocated.jsonl", &[REAL_BLOCK]);

        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let scan = scan_codex(&mut conn, &[missing_default, relocated_root]);
        let readings: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM limit_readings WHERE source='codex'",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(scan.events_inserted, 1);
        assert_eq!(readings, 0);
    }

    #[cfg(unix)]
    #[test]
    fn codex_counts_a_hard_linked_rollout_once() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let rollout = write_rollout(&root, "rollout-b.jsonl", &[
            r#"{"type":"response_item","timestamp":"2026-05-03T09:00:00.000Z","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{\"command\":[\"ls\"]}"}}"#,
            r#"{"type":"response_item","timestamp":"2026-05-03T09:00:01.000Z","payload":{"type":"function_call_output","call_id":"c1","output":"done"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-05-03T09:00:02.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":10,"total_tokens":110}}}}"#,
        ]);
        let alias = root.join("rollout-a.jsonl");
        std::fs::hard_link(&rollout, &alias).unwrap();

        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let scan = scan_codex(&mut conn, std::slice::from_ref(&root));
        let tools = ctx_tools(&conn, &Filters::default()).unwrap();
        let source_file: String = conn
            .query_row("SELECT source_file FROM events WHERE source='codex'", [], |row| row.get(0))
            .unwrap();

        assert_eq!((scan.events_inserted, tools.len(), tools[0].calls), (1, 1, 1));
        assert_eq!(source_file, alias.to_string_lossy());
    }

    #[cfg(unix)]
    #[test]
    fn codex_keeps_the_real_rollout_as_winner_when_a_symlink_to_it_appears() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let rollout = write_rollout(&root, "rollout-real.jsonl", &[
            r#"{"type":"response_item","timestamp":"2026-05-03T09:00:00.000Z","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{\"command\":[\"ls\"]}"}}"#,
            r#"{"type":"response_item","timestamp":"2026-05-03T09:00:01.000Z","payload":{"type":"function_call_output","call_id":"c1","output":"done"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-05-03T09:00:02.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":10,"total_tokens":110}}}}"#,
        ]);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        scan_codex(&mut conn, std::slice::from_ref(&root));

        // `archived` sorts first, so a plain path sort would hand it the shared
        // identity and re-key the whole Session off the link's stem.
        std::os::unix::fs::symlink(&rollout, root.join("archived.jsonl")).unwrap();
        scan_codex(&mut conn, std::slice::from_ref(&root));

        let (requests, total): (i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), SUM(input_tokens + cache_read_tokens + output_tokens) \
                 FROM events WHERE source='codex'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let linked_state: i64 = conn
            .query_row("SELECT COUNT(*) FROM scanned_files WHERE path LIKE '%archived%'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let tools = ctx_tools(&conn, &Filters::default()).unwrap();

        assert_eq!((requests, total), (1, 110), "the link is an alias, not a second Session");
        assert_eq!((tools.len(), tools[0].calls), (1, 1));
        assert_eq!(linked_state, 0, "the link never becomes the scanned winner");
    }

    #[cfg(unix)]
    #[test]
    fn codex_replaces_context_when_alias_winner_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let rollout = write_rollout(&root, "rollout-b.jsonl", &[
            r#"{"type":"response_item","timestamp":"2026-05-03T09:00:00.000Z","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{\"command\":[\"ls\"]}"}}"#,
            r#"{"type":"response_item","timestamp":"2026-05-03T09:00:01.000Z","payload":{"type":"function_call_output","call_id":"c1","output":"done"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-05-03T09:00:02.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":10,"total_tokens":110}}}}"#,
        ]);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();

        scan_codex(&mut conn, std::slice::from_ref(&root));
        let alias = root.join("rollout-a.jsonl");
        std::fs::hard_link(&rollout, &alias).unwrap();
        scan_codex(&mut conn, std::slice::from_ref(&root));

        let tools = ctx_tools(&conn, &Filters::default()).unwrap();
        assert_eq!((tools.len(), tools[0].calls), (1, 1));

        std::fs::remove_file(alias).unwrap();
        scan_codex(&mut conn, std::slice::from_ref(&root));
        db::prune_missing_files(&conn).unwrap();

        let tools = ctx_tools(&conn, &Filters::default()).unwrap();
        assert_eq!((tools.len(), tools[0].calls), (1, 1));
    }

    #[cfg(unix)]
    #[test]
    fn codex_scans_ordered_roots_without_duplicate_usage_or_extra_limits() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let default_root = tmp.path().join("default/sessions");
        let relocated_root = tmp.path().join("relocated/sessions");
        let relocated_link = tmp.path().join("configured-sessions");

        // The duplicated rollout carries a toolcall of its own: it is both a
        // winner and an identity alias here, so it is the only fixture that can
        // tell the alias cleanup and the session-scoped Context clear apart.
        let default_rollout = write_rollout(
            &default_root,
            "rollout-default.jsonl",
            &[
                r#"{"type":"response_item","timestamp":"2026-08-10T03:16:17.000Z","payload":{"type":"function_call","call_id":"c2","name":"shell","arguments":"{\"command\":[\"pwd\"]}"}}"#,
                r#"{"type":"response_item","timestamp":"2026-08-10T03:16:18.000Z","payload":{"type":"function_call_output","call_id":"c2","output":"done"}}"#,
                REAL_BLOCK,
            ],
        );
        std::fs::create_dir_all(&relocated_root).unwrap();
        std::fs::hard_link(
            &default_rollout,
            relocated_root.join("rollout-default.jsonl"),
        )
        .unwrap();
        let extra_limit = limits_line(
            r#"{"limit_id":"codex","primary":{"used_percent":42.0,"window_minutes":10080,"resets_at":1786879486},"secondary":null,"plan_type":"plus"}"#,
            "2026-08-10T03:20:19.385Z",
        );
        write_rollout(
            &relocated_root,
            "rollout-extra.jsonl",
            &[
                r#"{"type":"response_item","timestamp":"2026-08-10T03:20:17.000Z","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{\"command\":[\"pwd\"]}"}}"#,
                r#"{"type":"response_item","timestamp":"2026-08-10T03:20:18.000Z","payload":{"type":"function_call_output","call_id":"c1","output":"done"}}"#,
                &extra_limit,
                "not json",
            ],
        );
        symlink(&relocated_root, &relocated_link).unwrap();

        let roots = vec![
            default_root.clone(),
            default_root.clone(),
            relocated_link.clone(),
        ];
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let context_totals = |conn: &Connection| -> (i64, i64) {
            conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(est_tokens), 0) FROM ctx_tools WHERE source='codex'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
        };
        let first = scan_codex(&mut conn, &roots);
        let summary = crate::queries::summary(&conn, &Filters::default()).unwrap();
        let tools = ctx_tools(&conn, &Filters::default()).unwrap();
        let context = context_totals(&conn);
        // Absolute, not just self-consistent: the three legs below assert that
        // Context does not move, which a fixture that stopped producing rows
        // would satisfy vacuously. Two rows — the duplicated rollout's own
        // call, and rollout-extra's.
        assert_eq!(context, (2, 76));
        let (readings, used_pct): (i64, f64) = conn
            .query_row(
                "SELECT COUNT(*), MAX(used_pct) FROM limit_readings WHERE source='codex'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let source_file: String = conn
            .query_row(
                "SELECT source_file FROM events WHERE session_id='rollout-default'",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!((first.events_inserted, first.lines_skipped), (2, 1));
        assert!(first.error.is_none());
        assert_eq!((summary.total_tokens, summary.requests), (300, 2));
        assert_eq!((tools.len(), tools[0].calls), (1, 2));
        assert_eq!((readings, used_pct), (1, 100.0));
        assert_eq!(source_file, default_rollout.to_string_lossy());

        let second = scan_codex(&mut conn, &roots);
        let second_summary = crate::queries::summary(&conn, &Filters::default()).unwrap();
        assert_eq!(second.events_inserted, 0);
        assert_eq!(
            (second_summary.total_tokens, second_summary.requests),
            (summary.total_tokens, summary.requests)
        );
        assert_eq!(context_totals(&conn), context);

        std::fs::remove_file(&relocated_link).unwrap();
        let after_configured_disappearance = scan_codex(&mut conn, &roots);
        let durable = crate::queries::summary(&conn, &Filters::default()).unwrap();
        assert!(after_configured_disappearance.error.is_none());
        assert_eq!((durable.total_tokens, durable.requests), (300, 2));
        assert_eq!(context_totals(&conn), context);

        symlink(&relocated_root, &relocated_link).unwrap();
        std::fs::remove_dir_all(&default_root).unwrap();
        let after_default_disappearance = scan_codex(&mut conn, &roots);
        let durable = crate::queries::summary(&conn, &Filters::default()).unwrap();
        assert!(after_default_disappearance.error.is_none());
        assert_eq!(after_default_disappearance.events_inserted, 0);
        assert_eq!((durable.total_tokens, durable.requests), (300, 2));
        assert_eq!(context_totals(&conn), context);
        let readings_after: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM limit_readings WHERE source='codex'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(readings_after, readings);
    }

    // ---- Limit Readings (#104 ingest rules) ----

    // The real nine-field block, verbatim from a local rollout (2026-08-10,
    // cli_version 0.147.0-alpha.6.5): one weekly window in `primary`, a null
    // `secondary`, and the credit state the whole corpus carries.
    const REAL_BLOCK: &str = r#"{"type":"event_msg","timestamp":"2026-08-10T03:16:19.385Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":50,"total_tokens":150}},"rate_limits":{"limit_id":"codex","limit_name":null,"primary":{"used_percent":100.0,"window_minutes":10080,"resets_at":1786879486},"secondary":null,"credits":{"has_credits":false,"unlimited":false,"balance":"0"},"individual_limit":null,"spend_control_reached":null,"plan_type":"plus","rate_limit_reached_type":null}}}"#;

    fn limits_line(rate_limits: &str, ts: &str) -> String {
        format!(
            r#"{{"type":"event_msg","timestamp":"{ts}","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":100,"cached_input_tokens":0,"output_tokens":50,"total_tokens":150}}}},"rate_limits":{rate_limits}}}}}"#
        )
    }

    fn parse(content: &str) -> ParsedCodexFile {
        parse_file(content.as_bytes(), "rollout", "/p/rollout.jsonl").unwrap()
    }

    fn readings_of(content: &str) -> Vec<LimitReading> {
        parse(content).readings
    }

    /// The evidence facts a Codex Reading proves, and the two it cannot.
    #[test]
    fn readings_carry_the_evidence_facts_the_rollout_proves() {
        let readings = readings_of(&format!("{REAL_BLOCK}\n"));
        assert_eq!(
            readings[0].provenance,
            ReadingProvenance {
                // The vendor's own entitlement id and the canonical duration
                // of the window it meters — never the `primary`/`secondary`
                // slot, which is a position, and never the raw minutes.
                limit_id: Some("codex:w10080".to_string()),
                metering_regime: Some("codex:rate_limits".to_string()),
                // The Codex general window meters the whole Source, so every
                // Codex Usage Record is in scope, Unattributed Usage included.
                model_scope: Some(ModelScope::All),
                source_order: Some(0),
                // A rollout names no account and proves no historical coverage:
                // both stay unknown rather than being taken from whoever is
                // signed in at scan time, so Codex is truthfully Blocked.
                account_id: None,
                covered_from: None,
                external_activity: None,
            },
        );
        // Plan identity is the Reading's own raw `plan_type`, not provenance.
        assert_eq!(readings[0].plan.as_deref(), Some("plus"));
    }

    #[test]
    fn the_slot_a_window_arrives_in_is_never_its_identity() {
        let five_hour = r#"{"used_percent":10.0,"window_minutes":300,"resets_at":1786879486}"#;
        let weekly = r#"{"used_percent":40.0,"window_minutes":10080,"resets_at":1787212699}"#;
        let identities = |primary: &str, secondary: &str| -> Vec<(String, Option<String>)> {
            readings_of(&limits_line(
                &format!(
                    r#"{{"limit_id":"codex","primary":{primary},"secondary":{secondary},"plan_type":"plus"}}"#
                ),
                "2026-08-10T03:16:19.385Z",
            ))
            .into_iter()
            .map(|r| (r.window_key, r.provenance.limit_id))
            .collect()
        };
        // The same two windows, swapped between the slots, which the corpus
        // does constantly (see `evidence`): identity has to survive it.
        let mut straight = identities(weekly, five_hour);
        let mut swapped = identities(five_hour, weekly);
        straight.sort();
        swapped.sort();
        assert_eq!(straight, swapped);
        assert_eq!(
            straight,
            vec![
                ("w10080".to_string(), Some("codex:w10080".to_string())),
                ("w300".to_string(), Some("codex:w300".to_string())),
            ],
        );
    }

    #[test]
    fn credit_and_limit_states_are_not_metering_regimes() {
        let regime = |extra: &str| -> Option<String> {
            readings_of(&limits_line(
                &format!(
                    r#"{{"limit_id":"codex","primary":{{"used_percent":10.0,"window_minutes":300,"resets_at":1786879486}},"secondary":null,{extra}"plan_type":"plus"}}"#
                ),
                "2026-08-10T03:16:19.385Z",
            ))
            .remove(0)
            .provenance
            .metering_regime
        };
        // Credits, an unlimited grant and an individual limit are states the
        // meter passes through, not meters: `has_credits` alone flips as a
        // balance depletes, and reading identity off it would split a Series
        // mid-epoch. The regime is what the adapter can document, and holds.
        let plain = r#""credits":{"has_credits":false,"unlimited":false,"balance":"0"},"#;
        assert_eq!(regime(plain), Some("codex:rate_limits".to_string()));
        for state in [
            r#""credits":{"has_credits":true,"unlimited":false,"balance":"500"},"#,
            r#""credits":{"has_credits":false,"unlimited":true,"balance":"0"},"#,
            r#""individual_limit":{"used_percent":3.0},"#,
            r#""spend_control_reached":true,"#,
        ] {
            assert_eq!(regime(state), regime(plain), "{state} is not a regime");
        }
    }

    #[test]
    fn the_canonical_duration_carries_the_identity_not_the_reported_minutes() {
        let identity = |minutes: i64| -> (String, String) {
            let reading = readings_of(&limits_line(
                &format!(
                    r#"{{"limit_id":"codex","primary":{{"used_percent":10.0,"window_minutes":{minutes},"resets_at":1786879486}},"secondary":null,"plan_type":"plus"}}"#
                ),
                "2026-08-10T03:16:19.385Z",
            ))
            .remove(0);
            (reading.window_key, reading.provenance.limit_id.unwrap())
        };
        // Upstream rounding drifts (#104), and the window key already absorbs it
        // within 5%. Identity has to absorb it identically, or a Series would
        // restart on the drift the canonical set exists to swallow.
        assert_eq!(identity(10_081), identity(10_080));
        assert_eq!(identity(10_081).1, "codex:w10080");
        // An unrecognised duration is still its own window, and its own Limit.
        assert_eq!(identity(77).1, "codex:w77");
    }

    #[test]
    fn each_reading_shares_its_instant_with_the_delta_of_its_own_snapshot() {
        // The `(t0, t1]` boundary includes the token delta emitted in the same
        // snapshot as the later Reading and excludes the one at the earlier
        // anchor, which holds only while each Reading and the Record beside it
        // take their instant from the one envelope stamp they were written with.
        let block = |ts: &str, total: i64, pct: f64| {
            format!(
                r#"{{"type":"event_msg","timestamp":"{ts}","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{total},"cached_input_tokens":0,"output_tokens":0,"total_tokens":{total}}}}},"rate_limits":{{"limit_id":"codex","primary":{{"used_percent":{pct},"window_minutes":10080,"resets_at":1786879486}},"secondary":null,"plan_type":"plus"}}}}}}"#
            )
        };
        let parsed = parse(&format!(
            "{}\n{}\n",
            block("2026-08-10T03:16:19.385Z", 100, 40.0),
            block("2026-08-10T04:16:19.385Z", 300, 41.0),
        ));
        let stamps: Vec<(i64, i64)> = parsed
            .readings
            .iter()
            .zip(&parsed.events)
            .map(|(r, e)| (r.observed_at, e.timestamp))
            .collect();
        assert_eq!(stamps, vec![(1_786_331_779, 1_786_331_779), (1_786_335_379, 1_786_335_379)]);
        // So the earlier Record sits exactly at t0, which `t0 < usage.timestamp`
        // excludes, and the later one exactly at t1, which `<= t1` includes.
        let (t0, t1) = (parsed.readings[0].observed_at, parsed.readings[1].observed_at);
        assert!(!(t0 < parsed.events[0].timestamp && parsed.events[0].timestamp <= t1));
        assert!(t0 < parsed.events[1].timestamp && parsed.events[1].timestamp <= t1);
    }

    #[test]
    fn source_order_follows_the_rollout() {
        let block = |pct: f64| {
            limits_line(
                &format!(
                    r#"{{"limit_id":"codex","primary":{{"used_percent":{pct},"window_minutes":10080,"resets_at":1786879486}},"secondary":null,"plan_type":"plus"}}"#
                ),
                // One second, two Readings: the case an order has to settle.
                "2026-08-10T03:16:19.385Z",
            )
        };
        // Distinct percentages, so both survive as their own stored Reading —
        // two identical ones are one Reading, and would need no ordering.
        let first = block(40.0);
        let content = format!("{first}\n{}\n", block(41.0));
        let orders: Vec<Option<i64>> =
            readings_of(&content).into_iter().map(|r| r.provenance.source_order).collect();
        assert_eq!(orders, vec![Some(0), Some(first.len() as i64 + 1)]);
    }

    #[test]
    fn the_real_block_yields_one_reading_per_window_that_exists() {
        let readings = readings_of(&format!("{REAL_BLOCK}\n"));
        assert_eq!(readings.len(), 1, "a null `secondary` is a window that does not exist");
        // The figures. What the Reading proves about itself is asserted by
        // readings_carry_the_evidence_facts_the_rollout_proves — destructured
        // rather than compared field by field, so a new field has to be answered
        // here too instead of quietly going untested.
        let LimitReading {
            source,
            window_key,
            window_minutes,
            used_pct,
            resets_at,
            observed_at,
            via,
            plan,
            provenance: _,
        } = &readings[0];
        assert_eq!(
            (
                source.as_str(),
                window_key.as_str(),
                *window_minutes,
                *used_pct,
                *resets_at,
                // The envelope timestamp, never the filename date: 123 of 212
                // local files have a name-date that differs from it (#104).
                *observed_at,
                via.as_str(),
                plan.as_deref(),
            ),
            (
                "codex", "w10080", Some(10080), 100.0, 1_786_879_486, 1_786_331_779, "logs",
                Some("plus"),
            ),
        );
    }

    #[test]
    fn a_premium_record_yields_no_readings() {
        // The fingerprint of a refused 429: an empty snapshot against a limit
        // family whose usage the server does not report (#104).
        let content = limits_line(
            r#"{"limit_id":"premium","limit_name":null,"primary":null,"secondary":null,"plan_type":"plus"}"#,
            "2026-07-03T10:16:42.271Z",
        ) + "\n";
        assert_eq!(readings_of(&content), vec![]);
    }

    #[test]
    fn windows_are_classified_by_duration_not_by_slot() {
        // Both slots populated, the 5-hour window in `secondary` — the slot
        // carries no window meaning, so the key comes from the duration alone.
        let content = limits_line(
            r#"{"limit_id":"codex","primary":{"used_percent":80.0,"window_minutes":10080,"resets_at":1786879486},"secondary":{"used_percent":61.0,"window_minutes":300,"resets_at":1783537868},"plan_type":"plus"}"#,
            "2026-08-10T03:16:19.385Z",
        ) + "\n";
        let keys: Vec<String> = readings_of(&content).into_iter().map(|r| r.window_key).collect();
        assert_eq!(keys, vec!["w10080", "w300"]);
    }

    #[test]
    fn durations_snap_to_the_canonical_set_within_five_percent() {
        let key = |minutes: i64| {
            let content = limits_line(
                &format!(
                    r#"{{"limit_id":"codex","primary":{{"used_percent":1.0,"window_minutes":{minutes},"resets_at":1786879486}},"secondary":null}}"#
                ),
                "2026-08-10T03:16:19.385Z",
            ) + "\n";
            readings_of(&content).remove(0).window_key
        };
        assert_eq!(key(300), "w300");
        assert_eq!(key(10080), "w10080");
        assert_eq!(key(10081), "w10080", "upstream rounding drift is the same window");
        assert_eq!(key(4321), "w4321", "an unrecognised duration is kept, not treated as corrupt");
    }

    #[test]
    fn a_zero_delta_snapshot_still_carries_its_reading() {
        // The token-count skips must not swallow the limits block: `info: null`
        // control lines and duplicate snapshots both carry one.
        let content = [
            r#"{"type":"event_msg","timestamp":"2026-08-10T03:16:19.385Z","payload":{"type":"token_count","info":null,"rate_limits":{"limit_id":"codex","primary":{"used_percent":42.0,"window_minutes":10080,"resets_at":1786879486},"secondary":null}}}"#,
        ]
        .join("\n") + "\n";
        let parsed = parse(&content);
        assert_eq!(parsed.events.len(), 0, "an info:null line is still no usage event");
        assert_eq!(parsed.readings.len(), 1, "but it is a Limit Reading");
        assert_eq!(parsed.readings[0].used_pct, 42.0);
    }

    #[test]
    fn a_subagent_replay_contributes_no_usage_or_readings() {
        let content = [
            r#"{"type":"session_meta","timestamp":"2026-07-03T06:37:20.985Z","payload":{"id":"019f26b2","parent_thread_id":"019f2681","thread_source":"subagent","cwd":"/p"}}"#,
            r#"{"type":"session_meta","timestamp":"2026-07-03T06:37:20.986Z","payload":{"id":"019f2681","parent_thread_id":null,"thread_source":"user","cwd":"/p"}}"#,
            REAL_BLOCK,
            r#"{"type":"turn_context","timestamp":"2026-07-03T06:37:22.000Z","payload":{"model":"gpt-5.6-sol"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-07-03T06:37:23.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":130,"cached_input_tokens":10,"output_tokens":60,"total_tokens":190}}}}"#,
        ]
        .join("\n") + "\n";
        let parsed = parse(&content);
        assert!(
            parsed
                .events
                .iter()
                .all(|event| event.model.as_deref() != Some("unknown")),
            "replayed parent usage must not surface as an unknown Model"
        );
        assert_eq!(
            parsed.readings,
            vec![],
            "a replay must not donate a fresh observed_at"
        );
        assert_eq!(
            parsed.events.len(),
            1,
            "only usage after the child turn starts is new"
        );
        let event = &parsed.events[0];
        assert_eq!(event.model.as_deref(), Some("gpt-5.6-sol"));
        assert_eq!(
            (event.input_tokens, event.cache_read_tokens, event.output_tokens),
            (20, 10, 10)
        );
    }

    #[test]
    fn readings_dedup_per_observation_across_scans_and_repeats() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        // Two requests at the same used_percent in the same epoch, then a third
        // that advanced the fill: three Readings, and the estimator needs the
        // repeat as the anchor a post-gap run would start from.
        let window = |pct: &str, ts: &str| {
            limits_line(
                &format!(
                    r#"{{"limit_id":"codex","primary":{{"used_percent":{pct},"window_minutes":10080,"resets_at":1786879486}},"secondary":null,"plan_type":"plus"}}"#
                ),
                ts,
            )
        };
        let lines = [
            window("40.0", "2026-08-10T03:16:19.385Z"),
            window("40.0", "2026-08-10T03:17:19.385Z"),
            window("41.0", "2026-08-10T03:18:19.385Z"),
        ];
        write_rollout(
            &root,
            "rollout-2026-08-10-lim.jsonl",
            &lines.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let first = scan_codex(&mut conn, std::slice::from_ref(&root));
        let rows = |conn: &Connection| -> i64 {
            conn.query_row("SELECT COUNT(*) FROM limit_readings", [], |r| r.get(0)).unwrap()
        };
        assert_eq!(
            rows(&conn),
            3,
            "each observation is a Reading, the repeat at an unchanged percentage included",
        );
        // The change signal rides the scan result up to the notification gate
        // (#187): what landed is what an open Limits page re-queries for.
        assert_eq!(first.limit_readings, 3);

        // Re-scanning the same file — after clearing scan state, so the parse
        // genuinely re-runs — inserts nothing new.
        conn.execute("DELETE FROM scanned_files", []).unwrap();
        let again = scan_codex(&mut conn, std::slice::from_ref(&root));
        assert_eq!(rows(&conn), 3, "a re-parse re-reads the same three observations");
        assert_eq!(again.limit_readings, 0, "nothing changed, so nothing signals");
    }

    // ---- requests keep their name, copies stay copies (ADR-0028) ----

    /// The UUIDv7 Codex would mint `ms` after 2026-08-12T12:00:00Z.
    fn minted(ms: u64) -> String {
        let at = 1_786_536_000_000u64 + ms;
        format!("{:08x}-{:04x}-7000-8000-000000000000", at >> 16, at & 0xffff)
    }

    /// One `token_count` line: the running total and the request's own figures,
    /// each as (input, cached, output).
    fn count(ts: &str, total: (i64, i64, i64), last: (i64, i64, i64)) -> String {
        let usage = |(input, cached, output): (i64, i64, i64)| {
            format!(
                r#"{{"input_tokens":{input},"cached_input_tokens":{cached},"output_tokens":{output},"reasoning_output_tokens":{},"total_tokens":{}}}"#,
                output / 2,
                input + output
            )
        };
        format!(
            r#"{{"timestamp":"{ts}","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{},"last_token_usage":{}}}}}}}"#,
            usage(total),
            usage(last)
        )
    }

    fn turn(id: &str) -> String {
        format!(
            r#"{{"timestamp":"2026-08-12T12:00:01.000Z","type":"turn_context","payload":{{"turn_id":"{id}","model":"gpt-5.6-sol"}}}}"#
        )
    }

    fn child_meta(id: &str) -> String {
        format!(
            r#"{{"timestamp":"2026-08-12T12:10:00.000Z","type":"session_meta","payload":{{"id":"{id}","forked_from_id":"{}","parent_thread_id":"{}","thread_source":"subagent","cwd":"/p"}}}}"#,
            minted(0),
            minted(0)
        )
    }

    /// The first line of a log that is not said to open with a copy, unless `more` does.
    fn own_meta(more: &str) -> String {
        format!(
            r#"{{"timestamp":"2026-08-12T12:10:00.000Z","type":"session_meta","payload":{{{more}"id":"{}","cwd":"/p"}}}}"#,
            minted(600_000)
        )
    }

    fn write_log(dir: &std::path::Path, name: &str, lines: &[String]) -> std::path::PathBuf {
        write_rollout(dir, name, &lines.iter().map(String::as_str).collect::<Vec<_>>())
    }

    /// (prompt, cached, output) of every Codex Record, in the order booked.
    fn sizes(conn: &Connection) -> Vec<(i64, i64, i64)> {
        conn.prepare(
            "SELECT input_tokens + cache_read_tokens, cache_read_tokens, output_tokens \
             FROM events WHERE source = 'codex' ORDER BY rowid",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    #[test]
    fn a_log_codex_rewrites_in_place_books_nothing_again() {
        // September 2026: Codex added an `ordinal` to every line of its old
        // logs. Same requests, every one of them at a new position.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let lines = [
            turn(&minted(1_000)),
            count("2026-08-12T12:00:02.000Z", (100, 20, 10), (100, 20, 10)),
            count("2026-08-12T12:00:03.000Z", (250, 90, 30), (150, 70, 20)),
        ];
        write_log(&root, "rollout-a.jsonl", &lines);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        scan_codex(&mut conn, std::slice::from_ref(&root));

        let rewritten: Vec<String> = lines
            .iter()
            .enumerate()
            .map(|(n, line)| line.replacen('{', &format!(r#"{{"ordinal":{n},"#), 1))
            .chain([count("2026-08-12T12:00:09.000Z", (400, 200, 45), (150, 110, 15))])
            .collect();
        write_log(&root, "rollout-a.jsonl", &rewritten);
        let again = scan_codex(&mut conn, std::slice::from_ref(&root));

        assert_eq!(again.events_inserted, 1, "only the request that is new");
        assert_eq!(sizes(&conn), [(100, 20, 10), (150, 70, 20), (150, 110, 15)]);
        // The Ledger keeps the name, so any other would book everything again.
        let name: String = conn
            .query_row("SELECT dedup_key FROM events ORDER BY rowid DESC LIMIT 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "codex-total:rollout-a:400/200/45");
    }

    #[test]
    fn a_later_reading_of_a_cut_down_log_leaves_the_stored_record_alone() {
        // The copy Codex cut down has lost the history the first reading saw,
        // so what it makes of the request's Context is worth less, not more.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let message = |text: &str| {
            format!(
                r#"{{"timestamp":"2026-08-12T12:00:01.000Z","type":"response_item","payload":{{"type":"message","role":"user","content":"{text}"}}}}"#
            )
        };
        let reasoning = r#"{"timestamp":"2026-08-12T12:00:01.000Z","type":"response_item","payload":{"type":"reasoning","summary":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}"#;
        let request = count("2026-08-12T12:00:02.000Z", (1000, 0, 10), (1000, 0, 10));
        write_log(&root, "rollout-a.jsonl", &[
            message(&"a".repeat(400)),
            reasoning.to_string(),
            turn(&minted(1_000)),
            request.clone(),
        ]);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        scan_codex(&mut conn, std::slice::from_ref(&root));
        let stored = |conn: &Connection| -> (Option<String>, i64, i64) {
            conn.query_row("SELECT model, ctx_messages, ctx_reasoning FROM events", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap()
        };
        let first = stored(&conn);
        assert!(first.1 > first.2 && first.2 > 0, "{first:?}");

        write_log(&root, "rollout-a.jsonl", &[reasoning.to_string(), message("a"), request]);
        scan_codex(&mut conn, std::slice::from_ref(&root));

        assert_eq!(stored(&conn), first);
    }

    #[test]
    fn a_childs_replay_ends_at_its_own_first_turn_not_at_a_copied_one() {
        // The copy brings the parent's turns along with its requests. A turn's
        // id carries the moment it was minted, and a copied one is older than
        // the child itself.
        let call = |name: &str| {
            format!(
                r#"{{"timestamp":"2026-08-12T12:10:00.000Z","type":"response_item","payload":{{"type":"function_call","call_id":"c","name":"{name}","arguments":"{{}}"}}}}"#
            )
        };
        let log = [
            child_meta(&minted(600_000)),
            turn(&minted(1_000)),
            call("parents_tool"),
            count("2026-08-12T12:10:00.000Z", (100, 20, 10), (100, 20, 10)),
            turn("auto-compact-1"),
            count("2026-08-12T12:10:00.000Z", (250, 90, 30), (150, 70, 20)),
            turn(&minted(600_001)),
            // Codex writes the last total once more before the first Request.
            count("2026-08-12T12:10:01.000Z", (250, 90, 30), (150, 70, 20)),
            call("childs_tool"),
            count("2026-08-12T12:10:05.000Z", (400, 200, 45), (150, 110, 15)),
            turn("auto-compact-1"),
            count("2026-08-12T12:10:09.000Z", (500, 290, 50), (100, 90, 5)),
        ]
        .join("\n");
        let parsed = parse(&log);
        let own: Vec<i64> = parsed.events.iter().map(|e| e.output_tokens).collect();
        assert_eq!(own, [15, 5]);
        let tools: Vec<&str> = parsed.tool_rows.iter().map(|row| row.0.as_str()).collect();
        assert_eq!(tools, ["childs_tool"], "the parent's calls are the parent's");
    }

    #[test]
    fn a_child_whose_ids_tell_no_time_still_ends_its_replay_at_the_first_turn() {
        // Either the turn has no id, or the thread has one that is no UUIDv7.
        let random = "ffffffff-ffff-4fff-8fff-ffffffffffff".to_string();
        for (thread, first_turn) in [
            (minted(600_000), turn("").replace(r#""turn_id":"","#, "")),
            (random, turn(&minted(600_001))),
        ] {
            let log = [
                child_meta(&thread),
                count("2026-08-12T12:10:00.000Z", (100, 20, 10), (100, 20, 10)),
                first_turn,
                count("2026-08-12T12:10:05.000Z", (250, 90, 30), (150, 70, 20)),
            ]
            .join("\n");
            assert_eq!(parse(&log).events.len(), 1, "{thread}");
        }
    }

    #[test]
    fn the_first_line_of_a_cut_down_log_books_the_request_not_the_whole_past() {
        // Codex keeps only the end of a migrated subagent log. Its first
        // running total holds everything used before the cut.
        let log = [
            child_meta(&minted(600_000)),
            turn(&minted(600_001)),
            count("2026-08-12T12:10:00.000Z", (900_000, 800_000, 5_000), (3_000, 2_000, 40)),
            count("2026-08-12T12:10:00.000Z", (904_000, 803_000, 5_050), (4_000, 3_000, 50)),
        ]
        .join("\n");
        let parsed = parse(&log);
        let booked: Vec<_> = parsed
            .events
            .iter()
            .map(|e| (e.input_tokens, e.cache_read_tokens, e.output_tokens, e.reasoning_tokens))
            .collect();
        assert_eq!(booked, [(1_000, 2_000, 40, Some(20)), (1_000, 3_000, 50, Some(25))]);

        // Or the line restates the total and no request at all.
        let baseline = [
            child_meta(&minted(600_000)),
            turn(&minted(600_001)),
            count("2026-08-12T12:10:00.000Z", (900_000, 800_000, 5_000), (0, 0, 0)),
            count("2026-08-12T12:10:00.000Z", (904_000, 803_000, 5_050), (4_000, 3_000, 50)),
        ]
        .join("\n");
        assert_eq!(parse(&baseline).events.len(), 1);
    }

    #[test]
    fn a_counter_that_starts_over_loses_no_request() {
        // Codex zeroes the running total when a prompt overflows the window.
        let log = [
            count("2026-08-12T12:00:02.000Z", (90_000, 0, 700), (90_000, 0, 700)),
            count("2026-08-12T12:00:03.000Z", (80_000, 0, 82), (80_000, 0, 82)),
            count("2026-08-12T12:00:04.000Z", (170_000, 70_000, 100), (90_000, 70_000, 18)),
        ]
        .join("\n");
        let parsed = parse(&log);
        let booked: Vec<_> = parsed
            .events
            .iter()
            .map(|e| (e.input_tokens + e.cache_read_tokens, e.output_tokens, e.reasoning_tokens))
            .collect();
        assert_eq!(
            booked,
            [(90_000, 700, Some(350)), (80_000, 82, Some(41)), (90_000, 18, Some(9))]
        );
    }

    /// (prompt, cached, output, reasoning) of every Request in a log.
    fn figures(log: &[String]) -> Vec<(i64, i64, i64, Option<i64>)> {
        parse(&log.join("\n"))
            .events
            .iter()
            .map(|e| {
                let prompt = e.input_tokens + e.cache_read_tokens;
                (prompt, e.cache_read_tokens, e.output_tokens, e.reasoning_tokens)
            })
            .collect()
    }

    #[test]
    fn a_response_that_broke_off_is_booked_with_what_it_used() {
        // Codex 0.163 and later add it to the total and leave the figures beside
        // the total as they were: those of the Request before, or nothing after
        // the Session was compacted.
        let first = count("2026-12-12T12:00:02.000Z", (100, 20, 10), (100, 20, 10));
        let next = count("2026-12-12T12:00:04.000Z", (9_300, 8_100, 5_040), (200, 80, 30));
        for beside in [(100, 20, 10), (0, 0, 0)] {
            let broke_off = count("2026-12-12T12:00:03.000Z", (9_100, 8_020, 5_010), beside);
            assert_eq!(
                figures(&[first.clone(), broke_off, next.clone()]),
                [
                    (100, 20, 10, Some(5)),
                    (9_000, 8_000, 5_000, Some(2_500)),
                    (200, 80, 30, Some(15)),
                ],
                "{beside:?}",
            );
        }
        // Compacting restates the total with nothing beside it first.
        let compacted = count("2026-12-12T12:00:03.000Z", (100, 20, 10), (0, 0, 0));
        let broke_off = count("2026-12-12T12:00:04.000Z", (9_100, 8_020, 5_010), (0, 0, 0));
        assert_eq!(figures(&[first, compacted, broke_off]).len(), 2);
    }

    #[test]
    fn what_a_turn_taken_back_used_is_booked_once_whenever_the_log_was_read() {
        // Rewriting a log, Codex leaves out the turns that were taken back. The
        // total still holds what they used.
        let whole = [
            turn(&minted(1_000)),
            count("2026-08-12T12:00:02.000Z", (100, 20, 10), (100, 20, 10)),
            count("2026-08-12T12:00:03.000Z", (250, 90, 30), (150, 70, 20)),
        ];
        let next = count("2026-08-12T12:00:09.000Z", (400, 200, 45), (150, 110, 15));
        let rewritten = [whole[0].clone(), whole[1].clone(), next];
        for before in [&whole[..], &whole[..2], &[]] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("sessions");
            let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
            for log in [before, &rewritten[..]] {
                write_log(&root, "rollout-a.jsonl", log);
                scan_codex(&mut conn, std::slice::from_ref(&root));
            }
            assert_eq!(
                sizes(&conn),
                [(100, 20, 10), (150, 70, 20), (150, 110, 15)],
                "{} lines were read before",
                before.len(),
            );
        }
    }

    #[test]
    fn what_has_no_line_of_its_own_brings_nothing_but_its_size() {
        let parsed = parse(&[
            r#"{"timestamp":"2026-08-12T12:00:01.000Z","type":"response_item","payload":{"type":"message","role":"user","content":"hello"}}"#.to_string(),
            count("2026-08-12T12:00:02.000Z", (100, 20, 10), (100, 20, 10)),
            count("2026-08-12T12:00:09.000Z", (400, 200, 45), (150, 110, 15)),
        ].join("\n"));
        let told: Vec<_> = parsed
            .events
            .iter()
            .map(|e| (e.input_tokens, e.reasoning_tokens, e.ctx.messages.is_some()))
            .collect();
        assert_eq!(told, [(80, Some(5), true), (80, None, false), (40, Some(7), true)]);
    }

    #[test]
    fn a_total_that_starts_over_leaves_nothing_out() {
        for (total, own) in [
            // The next Request alone is more than the whole total was.
            ((900, 80, 30), (900, 80, 30)),
            // More would have been read from the cache than there was prompt.
            ((1_000, 900, 60), (700, 650, 30)),
            // Less would have been written than nothing.
            ((1_000, 90, 35), (700, 30, 30)),
        ] {
            let log = [
                count("2026-08-12T12:00:02.000Z", (100, 20, 10), (100, 20, 10)),
                count("2026-08-12T12:00:03.000Z", total, own),
            ];
            assert_eq!(figures(&log).len(), 2, "{total:?}");
        }
    }

    #[test]
    fn what_a_copy_leaves_out_is_the_parents() {
        let meta = child_meta(&minted(600_000));
        let first = count("2026-08-12T12:10:00.000Z", (100, 20, 10), (100, 20, 10));
        let last = count("2026-08-12T12:10:00.000Z", (400, 200, 45), (150, 110, 15));
        let turn = turn(&minted(600_001));
        let restated = count("2026-08-12T12:10:05.000Z", (400, 200, 45), (0, 0, 0));
        let own = count("2026-08-12T12:10:05.000Z", (500, 290, 50), (100, 90, 5));
        for log in [
            vec![&meta, &first, &last, &turn, &own],
            // The parent took its last turn back just before.
            vec![&meta, &first, &turn, &own],
            vec![&meta, &first, &turn, &restated, &own],
        ] {
            let log: Vec<String> = log.into_iter().cloned().collect();
            assert_eq!(figures(&log), [(100, 90, 5, Some(2))], "{} lines", log.len());
        }
    }

    #[test]
    fn what_a_log_takes_over_from_another_is_not_booked_again() {
        // A fork or a Session taken back goes on from the other log's total and
        // from the figure beside it, here that of `last`. Codex writes both down
        // when the first response is interrupted, and the figure when it breaks off.
        let goes_on = |build: &str| {
            own_meta(&format!(
                r#""history_base":{{"thread_id":"{}"}},"cli_version":"{build}","#,
                minted(0)
            ))
        };
        // The line for a response that used `own`, then the total after it.
        let response = |own: (i64, i64, i64), total, beside| {
            let (input, cached, output) = own;
            let record = format!(
                r#"{{"timestamp":"2026-12-12T12:10:05.000Z","type":"token_usage_record","payload":{{"usage":{{"input_tokens":{input},"cached_input_tokens":{cached},"output_tokens":{output}}}}}}}"#
            );
            vec![record, count("2026-12-12T12:10:05.000Z", total, beside)]
        };
        let (last, own, broken) = ((150, 70, 20), (150, 110, 15), (9_000, 8_000, 5_000));
        let interrupted = vec![count("2026-12-12T12:10:02.000Z", (250, 90, 30), last)];
        let finished = response(own, (400, 200, 45), own);
        let breaks_off = response(broken, (9_250, 8_090, 5_030), last);
        let breaks_off_later = response(broken, (9_400, 8_200, 5_045), own);
        // The context window ran over, and the counter began again.
        let over = vec![count("2026-12-12T12:10:05.000Z", (0, 0, 0), (0, 0, 0))];
        let breaks_off_after = response(broken, broken, (0, 0, 0));
        let (own, broken) = ((150, 110, 15, Some(7)), (9_000, 8_000, 5_000, Some(2_500)));
        for build in ["0.153.0-alpha.3", "0.177.1", "1.0.0"] {
            for (responses, booked) in [
                (vec![&finished, &breaks_off_later], vec![own, broken]),
                (vec![&finished, &over, &breaks_off_after], vec![own, broken]),
                (vec![&interrupted, &finished], vec![own]),
                (vec![&interrupted, &breaks_off], vec![broken]),
                (vec![&breaks_off], vec![]),
            ] {
                let mut log = vec![goes_on(build), turn(&minted(600_001))];
                log.extend(responses.into_iter().flatten().cloned());
                assert_eq!(figures(&log), booked, "{build}");
            }
        }
        // A fork whose history was compacted before its first turn began.
        let log = [
            vec![goes_on("0.177.1").replace("history_base", r#"forked_from_id":"x","history_base"#)],
            vec![count("2026-12-12T12:10:01.000Z", (250, 90, 30), (0, 0, 0)), turn(&minted(600_001))],
            response((9_000, 8_000, 5_000), (9_250, 8_090, 5_030), (0, 0, 0)),
        ];
        assert_eq!(figures(&log.concat()), [broken]);
        // A Session that goes on from no other has nothing to take over.
        let log = [
            vec![own_meta(r#""cli_version":"0.177.1","#), turn(&minted(600_001))],
            breaks_off_after,
        ];
        assert_eq!(figures(&log.concat()), [broken]);
        // Older builds have no such line, so there the first total is believed.
        let log = [goes_on("0.152.9"), turn(&minted(600_001)), finished[1].clone()];
        assert_eq!(figures(&log), [own]);
    }

    #[test]
    fn a_session_that_goes_on_from_no_other_begins_with_nothing_used() {
        let request = |own| count("2026-08-12T12:10:05.000Z", (250, 90, 30), own);
        for (own, booked) in [
            // The first turn was taken back, and Codex left it out of the log.
            ((150, 70, 20), vec![(100, 20, 10, None), (150, 70, 20, Some(10))]),
            // The first response broke off.
            ((0, 0, 0), vec![(250, 90, 30, Some(15))]),
        ] {
            let log = [own_meta(""), turn(&minted(600_001)), request(own)];
            assert_eq!(figures(&log), booked);
        }
    }

    #[test]
    fn a_subagent_given_only_its_parents_last_turns_is_known_by_its_source() {
        // With Codex 0.119 to 0.128 nothing else in the log tells.
        let log = [
            own_meta(r#""source":{"subagent":{"thread_spawn":{"depth":1}}},"#),
            count("2026-08-12T12:10:00.000Z", (900_000, 800_000, 5_000), (3_000, 2_000, 40)),
            turn(&minted(600_001)),
            count("2026-08-12T12:10:05.000Z", (904_000, 803_000, 5_050), (4_000, 3_000, 50)),
        ];
        assert_eq!(figures(&log), [(4_000, 3_000, 50, Some(25))]);
    }

    #[test]
    fn a_requests_own_cache_writes_are_booked_and_checked() {
        let usage = |[input, cached, written, output]: [i64; 4]| {
            format!(
                r#"{{"input_tokens":{input},"cached_input_tokens":{cached},"cache_write_input_tokens":{written},"output_tokens":{output}}}"#
            )
        };
        let line = |total, own| {
            format!(
                r#"{{"timestamp":"2026-08-12T12:00:02.000Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{},"last_token_usage":{}}}}}}}"#,
                usage(total),
                usage(own)
            )
        };
        let parsed = parse(&[
            line([9_000, 6_000, 700, 90], [1_000, 200, 300, 10]),
            // More read and written than the prompt was long.
            line([9_100, 6_090, 720, 95], [100, 90, 20, 5]),
        ].join("\n"));
        let booked: Vec<_> = parsed
            .events
            .iter()
            .map(|e| (e.input_tokens, e.cache_read_tokens, e.cache_write_5m_tokens, e.output_tokens))
            .collect();
        assert_eq!((booked, parsed.skipped), (vec![(500, 200, 300, 10)], 1));
    }

    // ---- logs Codex has compressed ----

    fn compress(path: &std::path::Path) -> std::path::PathBuf {
        let packed = path.with_extension("jsonl.zst");
        std::fs::write(&packed, zstd::encode_all(&std::fs::read(path).unwrap()[..], 0).unwrap())
            .unwrap();
        packed
    }

    #[test]
    fn a_compressed_log_is_read_like_the_plain_one() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let plain = write_log(&root, "rollout-a.jsonl", &[
            turn(&minted(1_000)),
            r#"{"timestamp":"2026-08-12T12:00:01.000Z","type":"response_item","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{}"}}"#.to_string(),
            count("2026-08-12T12:00:02.000Z", (100, 20, 10), (100, 20, 10)),
        ]);
        let packed = compress(&plain);
        std::fs::remove_file(&plain).unwrap();

        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let first = scan_codex(&mut conn, std::slice::from_ref(&root));
        assert_eq!((first.error, first.events_inserted), (None, 1));
        let (session, source_file): (String, String) = conn
            .query_row("SELECT session_id, source_file FROM events", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(session, "rollout-a", "the Session is not named after its packing");
        assert_eq!(source_file, packed.to_string_lossy());
        assert_eq!(scan_codex(&mut conn, std::slice::from_ref(&root)).events_inserted, 0);
    }

    #[test]
    fn a_log_changing_between_plain_and_compressed_stays_one_session() {
        // A week idle packs a log, going on with the Session unpacks it.
        // Between the two steps both files are there, and Codex itself then
        // goes by the plain one.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut lines = vec![
            turn(&minted(1_000)),
            r#"{"timestamp":"2026-08-12T12:00:01.000Z","type":"response_item","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{}"}}"#.to_string(),
            count("2026-08-12T12:00:02.000Z", (100, 20, 10), (100, 20, 10)),
        ];
        let plain = write_log(&root, "rollout-a.jsonl", &lines);
        // Neither is one that Codex has not finished writing.
        for unfinished in ["rollout-a.jsonl.tmp", "rollout-a.jsonl.zst.tmp"] {
            std::fs::copy(&plain, root.join(unfinished)).unwrap();
        }
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let mut check = |requests: usize, when: &str| {
            let result = scan_codex(&mut conn, std::slice::from_ref(&root));
            db::prune_missing_files(&conn).unwrap();
            assert_eq!(result.error, None);
            let tools = ctx_tools(&conn, &Filters::default()).unwrap();
            assert_eq!((sizes(&conn).len(), tools[0].calls), (requests, 1), "{when}");
        };
        check(1, "plain");
        let packed = compress(&plain);
        check(1, "both");
        std::fs::remove_file(&plain).unwrap();
        check(1, "compressed");
        lines.push(count("2026-08-20T12:00:02.000Z", (250, 90, 30), (150, 70, 20)));
        write_log(&root, "rollout-a.jsonl", &lines);
        check(2, "unpacked, the old copy still there");
        std::fs::remove_file(&packed).unwrap();
        check(2, "plain again");
    }

    #[test]
    fn of_a_log_and_its_compressed_copy_the_plain_one_is_read() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let plain = write_log(&root, "rollout-a.jsonl", &[
            turn(&minted(1_000)),
            r#"{"timestamp":"2026-08-12T12:00:01.000Z","type":"response_item","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{}"}}"#.to_string(),
            count("2026-08-12T12:00:02.000Z", (100, 20, 10), (100, 20, 10)),
        ]);
        let packed = compress(&plain);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        scan_codex(&mut conn, std::slice::from_ref(&root));
        // Codex had just unpacked it and now removes the copy.
        std::fs::remove_file(packed).unwrap();
        scan_codex(&mut conn, std::slice::from_ref(&root));
        db::prune_missing_files(&conn).unwrap();
        assert_eq!(ctx_tools(&conn, &Filters::default()).unwrap().len(), 1);
    }

    #[test]
    fn a_log_two_homes_share_keeps_its_tool_calls_single_once_one_has_packed_it() {
        let tmp = tempfile::tempdir().unwrap();
        let roots = ["a", "b"].map(|home| tmp.path().join(home));
        let plain = write_log(&roots[0], "rollout-a.jsonl", &[
            turn(&minted(1_000)),
            r#"{"timestamp":"2026-08-12T12:00:01.000Z","type":"response_item","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{}"}}"#.to_string(),
            count("2026-08-12T12:00:02.000Z", (100, 20, 10), (100, 20, 10)),
        ]);
        std::fs::create_dir_all(&roots[1]).unwrap();
        std::fs::hard_link(&plain, roots[1].join("rollout-a.jsonl")).unwrap();
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        let mut calls = || {
            assert_eq!(scan_codex(&mut conn, &roots).error, None);
            db::prune_missing_files(&conn).unwrap();
            ctx_tools(&conn, &Filters::default()).unwrap()[0].calls
        };
        assert_eq!(calls(), 1);
        compress(&plain);
        std::fs::remove_file(&plain).unwrap();
        assert_eq!(calls(), 1);
    }

    #[test]
    fn a_damaged_compressed_log_is_reported_and_read_once_it_is_whole() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let mut lines = vec![
            turn(&minted(1_000)),
            r#"{"timestamp":"2026-08-12T12:00:01.000Z","type":"response_item","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{}"}}"#.to_string(),
            count("2026-08-12T12:00:02.000Z", (100, 20, 10), (100, 20, 10)),
        ];
        write_log(&root, "rollout-a.jsonl", &lines);
        let mut conn = open_db(&tmp.path().join("t.db")).unwrap();
        scan_codex(&mut conn, std::slice::from_ref(&root));

        lines.push(count("2026-08-12T12:00:03.000Z", (250, 90, 30), (150, 70, 20)));
        let plain = write_log(&root, "rollout-a.jsonl", &lines);
        let packed = compress(&plain);
        std::fs::remove_file(&plain).unwrap();
        let whole = std::fs::read(&packed).unwrap();
        std::fs::write(&packed, &whole[..whole.len() / 2]).unwrap();

        let error = scan_codex(&mut conn, std::slice::from_ref(&root)).error.unwrap();
        assert!(error.contains("rollout-a.jsonl.zst"), "{error}");
        assert_eq!(sizes(&conn), [(100, 20, 10)]);
        let tools = ctx_tools(&conn, &Filters::default()).unwrap();
        assert_eq!(tools.len(), 1, "what is known of its Context stays as well");

        std::fs::write(&packed, &whole).unwrap();
        assert_eq!(scan_codex(&mut conn, std::slice::from_ref(&root)).error, None);
        assert_eq!(sizes(&conn), [(100, 20, 10), (150, 70, 20)]);
    }

    // ---- pure parse_file core (no DB) ----

    #[test]
    fn parse_file_cumulative_deltas_across_two_token_counts() {
        let content = [
            r#"{"type":"event_msg","timestamp":"2026-04-23T12:23:28.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":20,"output_tokens":50,"total_tokens":150}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-04-23T12:23:35.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":200,"cached_input_tokens":60,"output_tokens":90,"total_tokens":290}}}}"#,
        ].join("\n") + "\n";
        let parsed = parse(&content);
        assert_eq!(parsed.events.len(), 2);
        // Line 1: Δinput 100 − Δcached 20 → input 80, cache_read 20, output 50.
        assert_eq!(
            (parsed.events[0].input_tokens, parsed.events[0].cache_read_tokens, parsed.events[0].output_tokens),
            (80, 20, 50)
        );
        // Line 2: Δinput 100 − Δcached 40 → input 60, cache_read 40, output 40.
        assert_eq!(
            (parsed.events[1].input_tokens, parsed.events[1].cache_read_tokens, parsed.events[1].output_tokens),
            (60, 40, 40)
        );
    }

    #[test]
    fn parse_file_zero_delta_line_skipped_reasoning_rides_along() {
        // Middle line's input/cached/output are unchanged (all-zero delta) but
        // reasoning advanced: it is skipped as an event, prev_reasoning stays,
        // and the next token-bearing event books the accumulated reasoning.
        let content = [
            r#"{"type":"event_msg","timestamp":"2026-04-25T09:00:00.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":50,"reasoning_output_tokens":10,"total_tokens":150}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-04-25T09:00:05.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":50,"reasoning_output_tokens":25,"total_tokens":150}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-04-25T09:00:10.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":150,"cached_input_tokens":0,"output_tokens":80,"reasoning_output_tokens":30,"total_tokens":230}}}}"#,
        ].join("\n") + "\n";
        let parsed = parse(&content);
        assert_eq!(parsed.events.len(), 2, "middle zero-delta line skipped");
        let total_reas: i64 = parsed.events.iter().filter_map(|e| e.reasoning_tokens).sum();
        assert_eq!(total_reas, 30, "reasoning-only advance rides along to the next event");
    }

    #[test]
    fn parse_file_partition_equivalence() {
        // Nonzero msg/tool/reas ests → the shared math partitions billed exactly
        // (messages + reasoning), toolcalls ⊆ messages, and the unobservable
        // categories stay NULL (not Some(0)).
        let content = [
            r#"{"type":"response_item","timestamp":"2026-05-01T09:00:00.000Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}}"#,
            r#"{"type":"response_item","timestamp":"2026-05-01T09:00:01.000Z","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}]}}"#,
            r#"{"type":"response_item","timestamp":"2026-05-01T09:00:02.000Z","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":[\"ls\"]}"}}"#,
            r#"{"type":"response_item","timestamp":"2026-05-01T09:00:03.000Z","payload":{"type":"function_call_output","output":"cccccccccccccccccccccccccccccccccccccccc"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-05-01T09:00:04.000Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":900,"cached_input_tokens":100,"output_tokens":50,"total_tokens":950}}}}"#,
        ].join("\n") + "\n";
        let parsed = parse(&content);
        assert_eq!(parsed.events.len(), 1);
        let ctx = parsed.events[0].ctx;
        let m = ctx.messages.unwrap();
        let r = ctx.reasoning.unwrap();
        assert_eq!(m + r, 900, "messages + reasoning == billed (system absorbed)");
        assert!(r > 0, "reasoning share attributed");
        assert!(ctx.toolcalls.unwrap() <= m, "toolcalls ⊆ messages");
        assert_eq!(ctx.system, None, "system unobservable in codex → NULL");
        assert_eq!(ctx.mcp, None);
        assert_eq!(ctx.skills, None);
    }
}
