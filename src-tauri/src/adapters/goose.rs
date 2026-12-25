use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::{types::ValueRef, Connection, Row};
use serde_json::Value;

use crate::adapters::{
    absolute_project, file_state_of, normalize_epoch, remember_file_states, sqlite_file_states,
    unchanged,
};
use crate::db::{insert_events_superseding, source_session_ids, upsert_source_sessions};
use crate::time::iso_to_epoch;
use crate::types::{SourceScanResult, SourceSessionMeta, UsageEvent};

const SOURCE: &str = "goose";
const SESSIONS_DB: &str = "sessions.db";
// v14 brought the cache counters. v16 to v18 only add an index on messages, three
// text columns on sessions and the session_tags table.
const MIN_SCHEMA_VERSION: i64 = 14;
/// From Goose 1.46.0 on, every reply names the provider that wrote it.
const REPLY_PROVIDER_SCHEMA_VERSION: i64 = 16;
const MAX_SCHEMA_VERSION: i64 = 18;
const PARSER_VERSION: i64 = 2;
// Of the `.jsonl` files, which are not opened again just because the database is
// read differently: one whose Session has since left it would be booked twice.
const LEGACY_PARSER_VERSION: i64 = 1;

/// The providers that hand a Request to another coding agent. The agent writes
/// the same Request to its own log, where its own Source reads it.
/// Amp and Cursor are not here: no Source reads their logs.
const AGENT_PROVIDERS: [&str; 7] = [
    "claude-acp",
    "claude-code",
    "codex",
    "codex-acp",
    "copilot-acp",
    "gemini-cli",
    "pi-acp",
];

#[derive(Default)]
struct DatabaseScan {
    events: Vec<UsageEvent>,
    session_ids: HashSet<String>,
    source_sessions: Vec<SourceSessionMeta>,
    superseded: Vec<String>,
    lines_skipped: u64,
}

struct LegacyScan {
    event: Option<UsageEvent>,
    skipped: bool,
}

#[derive(Default, Clone, Copy)]
struct TokenSnapshot {
    input: Option<i64>,
    output: Option<i64>,
    cache_read: Option<i64>,
    cache_write: Option<i64>,
}

/// Scan Goose's local session database and pre-1.10 JSONL session records.
///
/// Goose writes inclusive input tokens: its cache buckets are subsets of the
/// input field. TokenLedger stores exclusive categories, so the adapter is the
/// one place where those cache subsets are removed from Input. The source's
/// logged Cost is deliberately ignored and repriced by the Ledger.
pub fn scan_goose(conn: &mut Connection, session_roots: &[PathBuf]) -> SourceScanResult {
    let (database_paths, legacy_paths, mut errors) = discover_artifacts(session_roots);
    let changed_legacy = legacy_paths
        .into_iter()
        .filter_map(|path| {
            let mut state = file_state_of(&path);
            state.byte_offset = LEGACY_PARSER_VERSION;
            (!unchanged(conn, &path, &state)).then_some((path, state))
        })
        .collect::<Vec<_>>();
    let mut modern_session_ids = HashSet::new();
    let mut events = Vec::new();
    let mut lines_skipped = 0;
    let mut event_keys = HashSet::new();
    let mut parsed_states = Vec::new();
    let mut parsed_legacy_states = Vec::new();
    let mut parsed_source_sessions = Vec::new();
    let mut superseded = Vec::new();
    let mut skipped_database = false;
    let mut scan_legacy = true;

    for path in database_paths {
        let states = sqlite_file_states(&path, PARSER_VERSION);
        if states.iter().all(|(path, state)| unchanged(conn, path, state)) {
            skipped_database = true;
            continue;
        }
        match scan_database(&path) {
            Ok(scan) => {
                parsed_states.push(states);
                modern_session_ids.extend(scan.session_ids);
                parsed_source_sessions.extend(scan.source_sessions);
                superseded.extend(scan.superseded);
                lines_skipped += scan.lines_skipped;
                for event in scan.events {
                    if event_keys.insert(event.dedup_key.clone()) {
                        events.push(event);
                    }
                }
            }
            Err(error) => errors.push(error),
        }
    }

    if skipped_database && !changed_legacy.is_empty() {
        match source_session_ids(conn, SOURCE) {
            Ok(session_ids) => modern_session_ids.extend(session_ids),
            Err(error) => {
                scan_legacy = false;
                errors.push(format!("{SOURCE}: Session metadata read failed: {error}"));
            }
        }
    }

    if scan_legacy {
        for (path, state) in changed_legacy {
            match scan_legacy_file(&path, &modern_session_ids) {
                Ok(scan) => {
                    parsed_legacy_states.push((path, state));
                    lines_skipped += u64::from(scan.skipped);
                    if let Some(event) = scan.event {
                        if event_keys.insert(event.dedup_key.clone()) {
                            events.push(event);
                        }
                    }
                }
                Err(error) => {
                    lines_skipped += 1;
                    errors.push(error);
                }
            }
        }
    }

    let events_inserted = match insert_events_superseding(conn, &superseded, &events) {
        Ok(inserted) => {
            match upsert_source_sessions(conn, SOURCE, &parsed_source_sessions) {
                Ok(()) => {
                    for states in parsed_states {
                        if let Err(error) = remember_file_states(conn, &states) {
                            errors.push(format!(
                                "{SOURCE}: Ledger file-state update failed: {error}"
                            ));
                        }
                    }
                }
                Err(error) => errors.push(format!(
                    "{SOURCE}: Session metadata update failed: {error}"
                )),
            }
            if let Err(error) = remember_file_states(conn, &parsed_legacy_states) {
                errors.push(format!(
                    "{SOURCE}: Ledger file-state update failed: {error}"
                ));
            }
            inserted
        }
        Err(error) => {
            errors.push(format!("goose: Ledger insert failed: {error}"));
            0
        }
    };

    SourceScanResult {
        events_inserted,
        lines_skipped,
        error: (!errors.is_empty()).then(|| errors.join("; ")),
        ..Default::default()
    }
}

fn discover_artifacts(roots: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>, Vec<String>) {
    let mut databases = Vec::new();
    let mut legacy = Vec::new();
    let mut errors = Vec::new();

    for root in roots {
        if root.is_file() {
            match root.file_name().and_then(|name| name.to_str()) {
                Some(SESSIONS_DB) => add_unique(&mut databases, root),
                _ if root.extension().and_then(|ext| ext.to_str()) == Some("jsonl") => {
                    add_unique(&mut legacy, root)
                }
                _ => errors.push("goose: unsupported Source Artifact file".to_string()),
            }
            continue;
        }
        if !root.is_dir() {
            continue;
        }

        let database = root.join(SESSIONS_DB);
        if database.is_file() {
            add_unique(&mut databases, &database);
        }

        let entries = match fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) => {
                errors.push(format!("goose: session directory read failed: {error}"));
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
                add_unique(&mut legacy, &path);
            }
        }
    }

    databases.sort();
    legacy.sort();
    (databases, legacy, errors)
}

fn add_unique(paths: &mut Vec<PathBuf>, path: &Path) {
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !paths.iter().any(|existing| existing == &path) {
        paths.push(path);
    }
}

fn scan_database(path: &Path) -> Result<DatabaseScan, String> {
    let conn = super::open_sqlite_artifact("goose", path)?;
    // Goose may write in the meantime, and a usage row goes by its Session and its
    // reply: every query below has to see the store as of the same moment.
    conn.execute_batch("BEGIN")
        .map_err(|error| format!("goose: Source Artifact read failed: {error}"))?;

    let version = schema_version(&conn)?;
    if let Some(version) = version {
        if !(MIN_SCHEMA_VERSION..=MAX_SCHEMA_VERSION).contains(&version) {
            return Err(format!(
                "goose: unsupported schema version {version} \
                 (supported {MIN_SCHEMA_VERSION}-{MAX_SCHEMA_VERSION})"
            ));
        }
    }
    if !table_exists(&conn, "sessions")
        .map_err(|error| format!("goose: schema inspection failed: {error}"))?
    {
        return Err("goose: unsupported sessions database schema".to_string());
    }

    let has_usage_ledger = table_exists(&conn, "usage_ledger")
        .map_err(|error| format!("goose: schema inspection failed: {error}"))?;
    let mut scan = DatabaseScan::default();
    let mut agent_sessions = HashSet::new();

    let mut session_statement = conn
        .prepare(
            "SELECT id, working_dir, created_at, updated_at, provider_name
             FROM sessions ORDER BY id",
        )
        .map_err(|error| format!("goose: Session metadata query failed: {error}"))?;
    let session_rows = session_statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                optional_text(row, 1),
                optional_timestamp(row, 2),
                optional_timestamp(row, 3),
                optional_text(row, 4),
            ))
        })
        .map_err(|error| format!("goose: Session metadata read failed: {error}"))?;
    for row in session_rows {
        let (session_id, project, created_at, updated_at, provider) =
            row.map_err(|error| format!("goose: Session metadata row failed: {error}"))?;
        if is_agent(provider.as_deref()) {
            agent_sessions.insert(session_id.clone());
        }
        let observed_at = updated_at.or(created_at).unwrap_or(0);
        scan.source_sessions.push(SourceSessionMeta {
            session_id,
            cwd: absolute_project(project.as_deref()),
            model: None,
            title: None,
            created_at: created_at.unwrap_or(observed_at),
            updated_at: updated_at.unwrap_or(observed_at),
        });
    }

    // The provider of a Session can change, and a usage row does not say who answered.
    // The reply does, and it repeats the tokens of its Request.
    let mut answered_by_agent = HashMap::new();
    if version >= Some(REPLY_PROVIDER_SCHEMA_VERSION) {
        let mut statement = conn
            .prepare(
                "SELECT session_id, json_extract(metadata_json, '$.inference.provider'),
                        json_extract(metadata_json, '$.usage.inputTokens'),
                        json_extract(metadata_json, '$.usage.outputTokens')
                 FROM messages WHERE role = 'assistant' AND json_valid(metadata_json)",
            )
            .map_err(|error| format!("goose: reply query failed: {error}"))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    optional_text(row, 1),
                    optional_i64(row, 2),
                    optional_i64(row, 3),
                ))
            })
            .map_err(|error| format!("goose: reply read failed: {error}"))?;
        for row in rows {
            let (session_id, provider, input, output) =
                row.map_err(|error| format!("goose: reply row failed: {error}"))?;
            let by_agent = is_agent(provider.as_deref());
            if by_agent {
                agent_sessions.insert(session_id.clone());
            }
            if provider.is_some() {
                *answered_by_agent
                    .entry((session_id, input, output))
                    .or_default() |= by_agent;
            }
        }
    }

    if has_usage_ledger {
        let mut statement = conn
            .prepare(
                "SELECT u.id, u.session_id, u.created_timestamp, u.model,
                        u.input_tokens, u.output_tokens, u.cache_read_tokens,
                        u.cache_write_tokens, s.working_dir,
                        u.cost_source = 'carried_forward', s.created_at,
                        u.model = 'current' AND s.provider_name NOT LIKE '%-acp'
                 FROM usage_ledger AS u
                 LEFT JOIN sessions AS s ON s.id = u.session_id
                 ORDER BY u.session_id, u.id",
            )
            .map_err(|error| format!("goose: usage ledger query failed: {error}"))?;
        let rows = statement
            .query_map([], |row| {
                Ok(ModernRow {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    timestamp: value_i64(row, 2),
                    model: optional_text(row, 3),
                    input: optional_i64(row, 4),
                    output: optional_i64(row, 5),
                    cache_read: optional_i64(row, 6),
                    cache_write: optional_i64(row, 7),
                    project: optional_text(row, 8),
                    carried_forward: optional_i64(row, 9) == Some(1),
                    session_created_at: optional_timestamp(row, 10),
                    former_agent: optional_i64(row, 11) == Some(1),
                })
            })
            .map_err(|error| format!("goose: usage ledger read failed: {error}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("goose: usage ledger row failed: {error}"))?;
        // Goose 1.42 to 1.47 write a Request through Ollama twice when the model puts a
        // tool call in its text. Longer runs are real: Goose asks again when an answer
        // comes back empty.
        let repeats: HashSet<i64> = rows
            .chunk_by(ModernRow::is_repeated_by)
            .filter(|run| run.len() == 2)
            .map(|run| run[1].id)
            .collect();

        for row in rows {
            let first_row = scan.session_ids.insert(row.session_id.clone());
            // Editing a prompt or `/clear` deletes replies in Goose but keeps their usage,
            // and a compaction never had one. Such a Request is left out while its Session
            // still shows an agent: better missing than counted twice.
            let by_agent = answered_by_agent
                .get(&(row.session_id.clone(), row.input, row.output))
                .copied()
                .unwrap_or_else(|| row.former_agent || agent_sessions.contains(&row.session_id));
            if by_agent || repeats.contains(&row.id) {
                continue;
            }
            let Some(mut timestamp) = row.timestamp else {
                scan.lines_skipped += 1;
                continue;
            };
            let Some((input, output, cache_read, cache_write)) =
                normalize_tokens(row.input, row.output, row.cache_read, row.cache_write)
            else {
                scan.lines_skipped += 1;
                continue;
            };
            if input + output + cache_read + cache_write == 0 {
                scan.lines_skipped += 1;
                continue;
            }
            // When a Session from before this table existed is continued, Goose
            // first moves its totals into a row of their own. That row stands in
            // for the Session's aggregate Record, and its usage is as old as the
            // Session, not as the move. A later such row only adds what an older
            // Goose used in between, so it keeps its own time.
            if row.carried_forward {
                let session = glob_literal(&row.session_id);
                scan.superseded.push(format!("{SOURCE}:session:{session}"));
                // Parser version 1 booked the row itself on the day of the move.
                scan.superseded
                    .push(format!("{SOURCE}:usage:{session}:{}", row.id));
                if first_row {
                    timestamp = row.session_created_at.unwrap_or(timestamp);
                }
            }
            scan.events.push(UsageEvent {
                dedup_key: format!("{SOURCE}:usage:{}:{}", row.session_id, row.id),
                source: SOURCE.to_string(),
                timestamp: normalize_epoch(timestamp),
                model: clean_model(row.model),
                project: absolute_project(row.project.as_deref()),
                api_calls: 1,
                input_tokens: input,
                output_tokens: output,
                cache_read_tokens: cache_read,
                cache_write_5m_tokens: cache_write,
                cache_write_1h_tokens: 0,
                source_file: path.to_string_lossy().into_owned(),
                session_id: Some(row.session_id),
                reasoning_tokens: None,
                ctx: Default::default(),
            });
        }
    }

    // Legacy-imported sessions may have aggregate counters but no usage_ledger
    // rows. They are one session-level Usage Record, not a guessed per-call
    // split. A modern row (including an all-zero observation) suppresses the
    // fallback so the modern representation wins when both artifacts overlap.
    let fallback_sql = if has_usage_ledger {
        "SELECT s.id, s.updated_at, s.created_at, s.working_dir,
                COALESCE(NULLIF(s.accumulated_input_tokens, 0), s.input_tokens, 0),
                COALESCE(NULLIF(s.accumulated_output_tokens, 0), s.output_tokens, 0),
                COALESCE(NULLIF(s.accumulated_cache_read_tokens, 0), s.cache_read_tokens, 0),
                COALESCE(NULLIF(s.accumulated_cache_write_tokens, 0), s.cache_write_tokens, 0)
         FROM sessions AS s
         WHERE NOT EXISTS (
             SELECT 1 FROM usage_ledger AS u WHERE u.session_id = s.id
         )
         ORDER BY s.id"
    } else {
        "SELECT s.id, s.updated_at, s.created_at, s.working_dir,
                COALESCE(NULLIF(s.accumulated_input_tokens, 0), s.input_tokens, 0),
                COALESCE(NULLIF(s.accumulated_output_tokens, 0), s.output_tokens, 0),
                COALESCE(NULLIF(s.accumulated_cache_read_tokens, 0), s.cache_read_tokens, 0),
                COALESCE(NULLIF(s.accumulated_cache_write_tokens, 0), s.cache_write_tokens, 0)
         FROM sessions AS s
         ORDER BY s.id"
    };
    let mut statement = conn
        .prepare(fallback_sql)
        .map_err(|error| format!("goose: session aggregate query failed: {error}"))?;
    let rows = statement
        .query_map([], |row| {
            Ok(SessionRow {
                id: row.get(0)?,
                updated_at: optional_timestamp(row, 1),
                created_at: optional_timestamp(row, 2),
                project: optional_text(row, 3),
                input: optional_i64(row, 4),
                output: optional_i64(row, 5),
                cache_read: optional_i64(row, 6),
                cache_write: optional_i64(row, 7),
            })
        })
        .map_err(|error| format!("goose: session aggregate read failed: {error}"))?;
    for row in rows {
        let row = row.map_err(|error| format!("goose: session aggregate row failed: {error}"))?;
        scan.session_ids.insert(row.id.clone());
        if agent_sessions.contains(&row.id) {
            continue;
        }
        let Some(timestamp) = row.updated_at.or(row.created_at) else {
            scan.lines_skipped += 1;
            continue;
        };
        let Some((input, output, cache_read, cache_write)) =
            normalize_tokens(row.input, row.output, row.cache_read, row.cache_write)
        else {
            scan.lines_skipped += 1;
            continue;
        };
        if input + output + cache_read + cache_write == 0 {
            scan.lines_skipped += 1;
            continue;
        }
        scan.events.push(UsageEvent {
            dedup_key: format!("{SOURCE}:session:{}", row.id),
            source: SOURCE.to_string(),
            timestamp: normalize_epoch(timestamp),
            model: None,
            project: absolute_project(row.project.as_deref()),
            api_calls: 1,
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache_read,
            cache_write_5m_tokens: cache_write,
            cache_write_1h_tokens: 0,
            source_file: path.to_string_lossy().into_owned(),
            session_id: Some(row.id),
            reasoning_tokens: None,
            ctx: Default::default(),
        });
    }

    Ok(scan)
}

struct ModernRow {
    id: i64,
    session_id: String,
    timestamp: Option<i64>,
    model: Option<String>,
    input: Option<i64>,
    output: Option<i64>,
    cache_read: Option<i64>,
    cache_write: Option<i64>,
    project: Option<String>,
    carried_forward: bool,
    session_created_at: Option<i64>,
    /// Goose calls the model of an ACP agent 'current' until the user picks one, and
    /// this Session no longer runs on such an agent.
    former_agent: bool,
}

impl ModernRow {
    fn is_repeated_by(&self, next: &Self) -> bool {
        self.session_id == next.session_id
            && self.model == next.model
            && [self.input, self.output, self.cache_read, self.cache_write]
                == [next.input, next.output, next.cache_read, next.cache_write]
            && self
                .timestamp
                .zip(next.timestamp)
                .is_some_and(|(first, second)| first.abs_diff(second) <= 1)
    }
}

fn is_agent(provider: Option<&str>) -> bool {
    provider.is_some_and(|name| AGENT_PROVIDERS.contains(&name))
}

struct SessionRow {
    id: String,
    updated_at: Option<i64>,
    created_at: Option<i64>,
    project: Option<String>,
    input: Option<i64>,
    output: Option<i64>,
    cache_read: Option<i64>,
    cache_write: Option<i64>,
}

fn scan_legacy_file(
    path: &Path,
    modern_session_ids: &HashSet<String>,
) -> Result<LegacyScan, String> {
    let file = File::open(path)
        .map_err(|error| format!("goose: legacy Source Artifact open failed: {error}"))?;
    let mut reader = BufReader::new(file);
    let mut header = String::new();
    reader
        .read_line(&mut header)
        .map_err(|error| format!("goose: legacy Source Artifact read failed: {error}"))?;
    if header.trim().is_empty() {
        return Err("goose: malformed legacy Source Artifact header".to_string());
    }
    let value: Value = serde_json::from_str(header.trim_end())
        .map_err(|_| "goose: malformed legacy Source Artifact header".to_string())?;
    let session_id = value
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            path.file_stem()
                .and_then(|name| name.to_str())
                .map(str::to_string)
        })
        .ok_or_else(|| "goose: legacy Source Artifact has no session identity".to_string())?;
    if modern_session_ids.contains(&session_id) {
        return Ok(LegacyScan {
            event: None,
            skipped: false,
        });
    }

    let timestamp = json_timestamp(value.get("updated_at"))
        .or_else(|| json_timestamp(value.get("updatedAt")))
        .or_else(|| json_timestamp(value.get("created_at")))
        .or_else(|| json_timestamp(value.get("createdAt")))
        .or_else(|| filename_timestamp(path))
        .or_else(|| file_mtime_timestamp(path))
        .ok_or_else(|| "goose: legacy Source Artifact has no usable timestamp".to_string())?;
    let accumulated = token_snapshot(&value, "accumulated_usage", true);
    let current = token_snapshot(&value, "usage", false);
    let selected = if accumulated.has_nonzero() {
        accumulated
    } else {
        current
    };
    let Some((input, output, cache_read, cache_write)) = normalize_tokens(
        selected.input,
        selected.output,
        selected.cache_read,
        selected.cache_write,
    ) else {
        return Ok(LegacyScan {
            event: None,
            skipped: true,
        });
    };
    if input + output + cache_read + cache_write == 0 {
        return Ok(LegacyScan {
            event: None,
            skipped: true,
        });
    }

    Ok(LegacyScan {
        event: Some(UsageEvent {
            dedup_key: format!("{SOURCE}:session:{session_id}"),
            source: SOURCE.to_string(),
            timestamp: normalize_epoch(timestamp),
            model: None,
            project: absolute_project(
                value.get("working_dir").and_then(Value::as_str),
            ),
            api_calls: 1,
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache_read,
            cache_write_5m_tokens: cache_write,
            cache_write_1h_tokens: 0,
            source_file: fs::canonicalize(path)
                .unwrap_or_else(|_| path.to_path_buf())
                .to_string_lossy()
                .into_owned(),
            session_id: Some(session_id),
            reasoning_tokens: None,
            ctx: Default::default(),
        }),
        skipped: false,
    })
}

fn glob_literal(text: &str) -> String {
    text.replace('[', "[[]")
        .replace('*', "[*]")
        .replace('?', "[?]")
}

fn table_exists(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [name],
        |row| row.get::<_, i64>(0),
    )
    .map(|value| value != 0)
}

fn schema_version(conn: &Connection) -> Result<Option<i64>, String> {
    if !table_exists(conn, "schema_version")
        .map_err(|error| format!("goose: schema inspection failed: {error}"))?
    {
        return Ok(None);
    }
    conn.query_row(
        "SELECT version FROM schema_version ORDER BY version DESC LIMIT 1",
        [],
        |row| row.get(0),
    )
    .map(Some)
    .map_err(|error| format!("goose: schema version read failed: {error}"))
}

fn value_i64(row: &Row<'_>, index: usize) -> Option<i64> {
    match row.get_ref(index).ok()? {
        ValueRef::Integer(value) => Some(normalize_epoch(value)),
        ValueRef::Real(value) => Some(value as i64),
        ValueRef::Text(value) => parse_number(std::str::from_utf8(value).ok()?),
        ValueRef::Null | ValueRef::Blob(_) => None,
    }
}

fn optional_i64(row: &Row<'_>, index: usize) -> Option<i64> {
    match row.get_ref(index).ok()? {
        ValueRef::Integer(value) => Some(value),
        ValueRef::Real(value) => Some(value as i64),
        ValueRef::Text(value) => parse_number(std::str::from_utf8(value).ok()?),
        ValueRef::Null | ValueRef::Blob(_) => None,
    }
}

fn optional_text(row: &Row<'_>, index: usize) -> Option<String> {
    match row.get_ref(index).ok()? {
        ValueRef::Text(value) => Some(String::from_utf8_lossy(value).into_owned()),
        ValueRef::Integer(value) => Some(value.to_string()),
        ValueRef::Real(value) => Some(value.to_string()),
        ValueRef::Null | ValueRef::Blob(_) => None,
    }
}

fn optional_timestamp(row: &Row<'_>, index: usize) -> Option<i64> {
    match row.get_ref(index).ok()? {
        ValueRef::Integer(value) => Some(normalize_epoch(value)),
        ValueRef::Real(value) => Some(normalize_epoch(value as i64)),
        ValueRef::Text(value) => json_timestamp(Some(&Value::String(
            String::from_utf8_lossy(value).into_owned(),
        ))),
        ValueRef::Null | ValueRef::Blob(_) => None,
    }
}

fn parse_number(value: &str) -> Option<i64> {
    value
        .trim()
        .parse::<i64>()
        .ok()
        .or_else(|| value.trim().parse::<f64>().ok().map(|value| value as i64))
}

fn json_timestamp(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(number) = value.as_i64() {
        return Some(normalize_epoch(number));
    }
    if let Some(number) = value.as_f64() {
        return Some(normalize_epoch(number as i64));
    }
    let text = value.as_str()?.trim();
    parse_number(text)
        .map(normalize_epoch)
        .or_else(|| iso_to_epoch(text))
}

fn filename_timestamp(path: &Path) -> Option<i64> {
    let stem = path.file_stem()?.to_str()?;
    let (date, time) = stem.split_once('_')?;
    if date.len() != 8 || time.len() < 6 {
        return None;
    }
    let iso = format!(
        "{}-{}-{}T{}:{}:{}Z",
        &date[0..4],
        &date[4..6],
        &date[6..8],
        &time[0..2],
        &time[2..4],
        &time[4..6]
    );
    iso_to_epoch(&iso)
}

fn file_mtime_timestamp(path: &Path) -> Option<i64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
}

fn clean_model(model: Option<String>) -> Option<String> {
    model.and_then(|model| (!model.trim().is_empty()).then_some(model))
}

fn normalize_tokens(
    input: Option<i64>,
    output: Option<i64>,
    cache_read: Option<i64>,
    cache_write: Option<i64>,
) -> Option<(i64, i64, i64, i64)> {
    let input = input.unwrap_or(0);
    let output = output.unwrap_or(0);
    let cache_read = cache_read.unwrap_or(0);
    let cache_write = cache_write.unwrap_or(0);
    if input < 0 || output < 0 || cache_read < 0 || cache_write < 0 {
        return None;
    }
    Some((
        input.saturating_sub(cache_read).saturating_sub(cache_write),
        output,
        cache_read,
        cache_write,
    ))
}

fn token_snapshot(value: &Value, nested: &str, accumulated: bool) -> TokenSnapshot {
    let nested = value.get(nested);
    TokenSnapshot {
        input: token_value(
            nested,
            value,
            if accumulated {
                "accumulated_input_tokens"
            } else {
                "input_tokens"
            },
            "input_tokens",
        ),
        output: token_value(
            nested,
            value,
            if accumulated {
                "accumulated_output_tokens"
            } else {
                "output_tokens"
            },
            "output_tokens",
        ),
        cache_read: token_value(
            nested,
            value,
            if accumulated {
                "accumulated_cache_read_tokens"
            } else {
                "cache_read_tokens"
            },
            "cache_read_tokens",
        ),
        cache_write: token_value(
            nested,
            value,
            if accumulated {
                "accumulated_cache_write_tokens"
            } else {
                "cache_write_tokens"
            },
            "cache_write_tokens",
        ),
    }
}

fn token_value(
    nested: Option<&Value>,
    root: &Value,
    flat_key: &str,
    nested_key: &str,
) -> Option<i64> {
    nested
        .and_then(|value| value.get(nested_key))
        .and_then(Value::as_i64)
        .or_else(|| {
            nested.and_then(|value| {
                let upstream_key = match nested_key {
                    "cache_read_tokens" => Some("cache_read_input_tokens"),
                    "cache_write_tokens" => Some("cache_write_input_tokens"),
                    _ => None,
                }?;
                value.get(upstream_key).and_then(Value::as_i64)
            })
        })
        .or_else(|| root.get(flat_key).and_then(Value::as_i64))
        .or_else(|| root.get(nested_key).and_then(Value::as_i64))
        .or_else(|| {
            let upstream_key = match nested_key {
                "cache_read_tokens" => Some("cache_read_input_tokens"),
                "cache_write_tokens" => Some("cache_write_input_tokens"),
                _ => None,
            }?;
            root.get(upstream_key).and_then(Value::as_i64)
        })
}

fn token_snapshot_has_nonzero(value: Option<i64>) -> bool {
    value.is_some_and(|value| value != 0)
}

impl TokenSnapshot {
    fn has_nonzero(self) -> bool {
        token_snapshot_has_nonzero(self.input)
            || token_snapshot_has_nonzero(self.output)
            || token_snapshot_has_nonzero(self.cache_read)
            || token_snapshot_has_nonzero(self.cache_write)
    }
}

#[cfg(test)]
mod tests {
    use super::scan_goose;
    use crate::adapters::file_state_of;
    use crate::db::{get_file_state, open_db, set_file_state};
    use crate::pricing::{self, OverrideRates};
    use crate::queries::{self, Filters};
    use rusqlite::Connection;
    use std::fs;

    const PRIVATE_PROMPT: &str = "GOOSE_PRIVATE_PROMPT_MARKER";
    const PRIVATE_RESPONSE: &str = "GOOSE_PRIVATE_RESPONSE_MARKER";

    fn build_fixture(root: &std::path::Path) {
        fs::create_dir_all(root).unwrap();
        let db = Connection::open(root.join("sessions.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE schema_version (version INTEGER NOT NULL);
             INSERT INTO schema_version VALUES (15);
             CREATE TABLE sessions (
                 id TEXT PRIMARY KEY,
                 provider_name TEXT,
                 working_dir TEXT,
                 created_at TEXT,
                 updated_at TEXT,
                 input_tokens INTEGER,
                 output_tokens INTEGER,
                 cache_read_tokens INTEGER,
                 cache_write_tokens INTEGER,
                 accumulated_input_tokens INTEGER,
                 accumulated_output_tokens INTEGER,
                 accumulated_cache_read_tokens INTEGER,
                 accumulated_cache_write_tokens INTEGER
             );
             CREATE TABLE usage_ledger (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 session_id TEXT NOT NULL,
                 created_timestamp INTEGER NOT NULL,
                 model TEXT,
                 input_tokens INTEGER,
                 output_tokens INTEGER,
                 total_tokens INTEGER,
                 cache_read_tokens INTEGER,
                 cache_write_tokens INTEGER,
                 cost REAL,
                 cost_source TEXT,
                 is_compaction INTEGER DEFAULT 0
             );",
        )
        .unwrap();
        db.execute(
            "INSERT INTO sessions
             (id, working_dir, created_at, updated_at,
              accumulated_input_tokens, accumulated_output_tokens,
              accumulated_cache_read_tokens, accumulated_cache_write_tokens)
             VALUES ('modern', '/Users/dev/goose-project', '2026-07-01T10:00:00Z',
                     '2026-07-01T10:01:00Z', 0, 0, 0, 0),
                    ('fallback', '/Users/dev/goose-fallback', '2026-07-01T10:02:00Z',
                     '2026-07-01T10:03:00Z', 50, 25, 10, 5),
                    ('legacy-wins', '/Users/dev/modern-wins', '2026-07-01T10:04:00Z',
                     '2026-07-01T10:05:00Z', 0, 0, 0, 0)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO usage_ledger
             (session_id, created_timestamp, model, input_tokens, output_tokens,
              total_tokens, cache_read_tokens, cache_write_tokens, cost)
             VALUES ('modern', 1780308000, 'goose-model', 120, 30, 180, 20, 10, 999.0),
                    ('modern', 1780308001, NULL, 0, 5, 5, 0, 0, 1.0),
                    ('legacy-wins', 1780308002, NULL, 0, 0, 0, 0, 0, 0.0)",
            [],
        )
        .unwrap();
        drop(db);

        fs::write(
            root.join("legacy-wins.jsonl"),
            format!(
                "{{\"id\":\"legacy-wins\",\"updated_at\":\"2026-07-01T10:06:00Z\",\"working_dir\":\"/Users/dev/legacy\",\"accumulated_usage\":{{\"input_tokens\":999,\"output_tokens\":999,\"cache_read_tokens\":999,\"cache_write_tokens\":999}},\"note\":\"{PRIVATE_PROMPT}\"}}\n{{\"role\":\"assistant\",\"content\":\"{PRIVATE_RESPONSE}\"}}\n"
            ),
        )
        .unwrap();
        fs::write(
            root.join("legacy-only.jsonl"),
            r#"{"id":"legacy-only","created_at":"2026-07-01T10:07:00Z","working_dir":"relative/project","usage":{"input_tokens":100,"output_tokens":20,"cache_read_input_tokens":30,"cache_write_input_tokens":10}}
{"role":"assistant","content":"not read"}
"#,
        )
        .unwrap();
        fs::write(root.join("malformed.jsonl"), "{ not json\n").unwrap();
    }

    #[test]
    fn goose_scan_normalizes_modern_and_legacy_usage_without_persisting_content() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("goose/sessions");
        build_fixture(&root);
        let ledger_path = tmp.path().join("ledger.db");
        let mut ledger = open_db(&ledger_path).unwrap();
        pricing::set_override(
            &ledger,
            "goose-model",
            OverrideRates {
                input: Some(1.0),
                output: Some(2.0),
                cache_read: Some(3.0),
                cache_write: Some(4.0),
            },
        )
        .unwrap();

        let first = scan_goose(&mut ledger, &[root.clone(), root.clone()]);
        assert_eq!(first.events_inserted, 4);
        assert_eq!(
            first.lines_skipped, 2,
            "one zero-token row and one malformed legacy header"
        );
        assert!(first
            .error
            .as_deref()
            .is_some_and(|error| error.contains("malformed")));

        let count: i64 = ledger
            .query_row(
                "SELECT COUNT(*) FROM events WHERE source = 'goose'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 4);
        let modern: (i64, i64, i64, i64, i64) = ledger
            .query_row(
                "SELECT input_tokens, output_tokens, cache_read_tokens, cache_write_5m_tokens, api_calls
                 FROM events WHERE dedup_key = 'goose:usage:modern:1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .unwrap();
        assert_eq!(modern, (90, 30, 20, 10, 1));

        let legacy_wins: i64 = ledger
            .query_row(
                "SELECT COUNT(*) FROM events WHERE session_id = 'legacy-wins'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            legacy_wins, 0,
            "modern zero usage suppresses legacy overlap"
        );

        let fallback: (i64, i64, i64, i64) = ledger
            .query_row(
                "SELECT input_tokens, output_tokens, cache_read_tokens, cache_write_5m_tokens
                 FROM events WHERE dedup_key = 'goose:session:fallback'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(fallback, (35, 25, 10, 5));

        let summary = queries::summary(&ledger, &Filters::default()).unwrap();
        assert_eq!(summary.total_tokens, 150 + 5 + 75 + 120);
        assert_eq!(summary.cost, Some(250.0));
        assert!(!summary.has_unpriced);
        assert_eq!(summary.unattributed_tokens, 5 + 75 + 120);
        let source_rows = queries::breakdown(&ledger, "tool", &Filters::default()).unwrap();
        assert_eq!(
            source_rows
                .iter()
                .find(|row| row.key.as_deref() == Some("goose"))
                .unwrap()
                .requests,
            4
        );

        fs::write(
            root.join("legacy-wins.jsonl"),
            r#"{"id":"legacy-wins","updated_at":"2026-07-01T10:06:00Z","accumulated_usage":{"input_tokens":1000,"output_tokens":1000}}
"#,
        )
        .unwrap();
        let database_path = fs::canonicalize(root.join("sessions.db")).unwrap();
        fs::write(&database_path, "not sqlite").unwrap();
        let mut database_state = file_state_of(&database_path);
        database_state.byte_offset = super::PARSER_VERSION;
        set_file_state(
            &ledger,
            &database_path.to_string_lossy(),
            database_state,
        )
        .unwrap();
        let second = scan_goose(&mut ledger, &[root.clone(), root.clone()]);
        assert!(
            !second
                .error
                .as_deref()
                .is_some_and(|error| error.contains("database")),
            "an unchanged modern database was reopened: {:?}",
            second.error
        );
        assert_eq!(second.events_inserted, 0);
        assert_eq!(
            ledger
                .query_row(
                    "SELECT COUNT(*) FROM events WHERE source = 'goose'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            4
        );

        ledger.execute_batch("DROP TABLE source_sessions;").unwrap();
        fs::write(
            root.join("legacy-wins.jsonl"),
            r#"{"id":"legacy-wins","updated_at":"2026-07-01T10:07:00Z","accumulated_usage":{"input_tokens":2000,"output_tokens":2000}}
"#,
        )
        .unwrap();
        let third = scan_goose(&mut ledger, &[root.clone(), root]);
        assert!(third
            .error
            .as_deref()
            .is_some_and(|error| error.contains("Session metadata read failed")));
        assert_eq!(third.events_inserted, 0);
        assert_eq!(
            ledger
                .query_row(
                    "SELECT COUNT(*) FROM events WHERE source = 'goose'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            4
        );

        drop(ledger);
        let mut durable = Vec::new();
        for suffix in ["", "-wal", "-shm"] {
            if let Ok(bytes) = fs::read(format!("{}{}", ledger_path.display(), suffix)) {
                durable.extend(bytes);
            }
        }
        assert!(!durable
            .windows(PRIVATE_PROMPT.len())
            .any(|window| window == PRIVATE_PROMPT.as_bytes()));
        assert!(!durable
            .windows(PRIVATE_RESPONSE.len())
            .any(|window| window == PRIVATE_RESPONSE.as_bytes()));
    }

    #[test]
    fn goose_scan_rejects_unsupported_schema_and_keeps_the_ledger_usable() {
        for version in [13, 19] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("goose/sessions");
            fs::create_dir_all(&root).unwrap();
            let db = Connection::open(root.join("sessions.db")).unwrap();
            db.execute_batch(&format!(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version VALUES ({version});
                 CREATE TABLE sessions (id TEXT PRIMARY KEY);"
            ))
            .unwrap();
            drop(db);

            let mut ledger = open_db(&tmp.path().join("ledger.db")).unwrap();
            let result = scan_goose(&mut ledger, &[root]);
            assert_eq!(result.events_inserted, 0);
            assert!(result
                .error
                .as_deref()
                .is_some_and(|error| error.contains("unsupported schema version")));
            assert_eq!(
                ledger
                    .query_row("SELECT COUNT(*) FROM events", [], |row| row
                        .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
    }

    #[test]
    fn schema_v18_with_its_added_columns_is_read() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("goose/sessions");
        build_fixture(&root);
        fs::remove_file(root.join("malformed.jsonl")).unwrap();
        // Goose 1.64's own migrations 16 to 18, which also leave one version row
        // each, and its messages table, which the fixture has no use for before v16.
        Connection::open(root.join("sessions.db"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE messages (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     session_id TEXT NOT NULL REFERENCES sessions(id),
                     role TEXT NOT NULL,
                     created_timestamp INTEGER NOT NULL,
                     metadata_json TEXT
                 );
                 INSERT INTO schema_version VALUES (16);
                 ALTER TABLE sessions ADD COLUMN system_prompt_override TEXT;
                 ALTER TABLE sessions ADD COLUMN system_prompt_extras_json TEXT;
                 ALTER TABLE sessions ADD COLUMN container_id TEXT;
                 INSERT INTO schema_version VALUES (17);
                 CREATE TABLE session_tags (
                     session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                     key TEXT NOT NULL,
                     value TEXT NOT NULL,
                     PRIMARY KEY (session_id, key)
                 );
                 INSERT INTO schema_version VALUES (18);",
            )
            .unwrap();

        let mut ledger = open_db(&tmp.path().join("ledger.db")).unwrap();
        let scan = scan_goose(&mut ledger, &[root]);
        assert!(scan.error.is_none(), "{:?}", scan.error);
        assert_eq!(scan.events_inserted, 4);
        assert_eq!(
            ledger
                .query_row(
                    "SELECT model, timestamp, input_tokens, output_tokens, cache_read_tokens,
                            cache_write_5m_tokens
                     FROM events WHERE dedup_key = 'goose:usage:modern:1'",
                    [],
                    |row| Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?
                    )),
                )
                .unwrap(),
            ("goose-model".to_string(), 1_780_308_000, 90, 30, 20, 10),
        );
    }

    #[test]
    fn a_session_continued_after_its_totals_were_booked_is_not_counted_twice() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("goose/sessions");
        build_fixture(&root);
        fs::remove_file(root.join("malformed.jsonl")).unwrap();
        let store = Connection::open(root.join("sessions.db")).unwrap();
        // Before 1.10 the user could name a Session, so an id may hold GLOB characters.
        store
            .execute_batch(
                "INSERT INTO sessions
                 (id, created_at, updated_at, accumulated_input_tokens, accumulated_output_tokens)
                 VALUES ('fall*', '2026-05-01T10:00:00Z', '2026-05-02T10:00:00Z', 40, 20);",
            )
            .unwrap();
        let mut ledger = open_db(&tmp.path().join("ledger.db")).unwrap();
        scan_goose(&mut ledger, std::slice::from_ref(&root));

        // The next request in 'fall*': Goose first moves the totals from before it
        // had this table into a row of their own. 'fallback' is deleted meanwhile,
        // so only the Ledger still has it.
        store
            .execute_batch(
                "INSERT INTO usage_ledger
                 (session_id, created_timestamp, model, input_tokens, output_tokens,
                  total_tokens, cost_source)
                 VALUES ('fall*', 1780308100, NULL, 40, 20, 60, 'carried_forward'),
                        ('fall*', 1780308100, 'goose-model', 8, 2, 10, 'estimated'),
                        -- what an older Goose, which has no such table, used since
                        ('fall*', 1780308200, NULL, 3, 1, 4, 'carried_forward');
                 DELETE FROM sessions WHERE id = 'fallback';",
            )
            .unwrap();
        let scan = scan_goose(&mut ledger, std::slice::from_ref(&root));
        assert!(scan.error.is_none(), "{:?}", scan.error);

        let booked = |ledger: &Connection| -> Vec<(String, String, i64)> {
            ledger
                .prepare(
                    "SELECT dedup_key, date(timestamp, 'unixepoch'),
                            input_tokens + output_tokens + cache_read_tokens
                                + cache_write_5m_tokens
                     FROM events WHERE session_id LIKE 'fall%' ORDER BY dedup_key",
                )
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let expected = [
            ("goose:session:fallback", "2026-07-01", 75),
            // on the day the Session started, not the day it was continued
            ("goose:usage:fall*:4", "2026-05-01", 60),
            ("goose:usage:fall*:5", "2026-06-01", 10),
            ("goose:usage:fall*:6", "2026-06-01", 4),
        ]
        .map(|(key, day, tokens)| (key.to_string(), day.to_string(), tokens));
        assert_eq!(booked(&ledger), expected);

        // The Ledger as parser version 1 left it: the totals twice, the second
        // time on the day of the move, and the store noted as read.
        ledger
            .execute_batch(
                "UPDATE events SET timestamp = 1780308100 WHERE dedup_key = 'goose:usage:fall*:4';
                 CREATE TEMP TABLE twice AS
                     SELECT * FROM events WHERE dedup_key = 'goose:usage:fall*:4';
                 UPDATE twice SET dedup_key = 'goose:session:fall*';
                 INSERT INTO events SELECT * FROM twice;
                 UPDATE scanned_files SET byte_offset = 1;",
            )
            .unwrap();
        assert_ne!(booked(&ledger), expected);
        scan_goose(&mut ledger, &[root]);
        assert_eq!(booked(&ledger), expected);
    }

    /// From Goose 1.46.0 on a reply says who wrote it and repeats the tokens of its
    /// Request, so the Requests of a Session that changed hands can be told apart.
    #[test]
    fn a_session_that_changed_hands_is_judged_reply_by_reply() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("goose/sessions");
        build_fixture(&root);
        Connection::open(root.join("sessions.db"))
            .unwrap()
            .execute_batch(
                r#"INSERT INTO schema_version VALUES (16);
                   CREATE TABLE messages (
                       id INTEGER PRIMARY KEY AUTOINCREMENT,
                       session_id TEXT NOT NULL REFERENCES sessions(id),
                       role TEXT NOT NULL,
                       created_timestamp INTEGER NOT NULL DEFAULT 1780308000,
                       metadata_json TEXT
                   );
                   INSERT INTO sessions (id, provider_name, created_at)
                   VALUES ('to-agent', 'claude-acp', '2026-06-01T10:00:00Z'),
                          ('to-vendor', 'openai', '2026-06-01T10:00:00Z'),
                          ('cleared', 'openai', '2026-06-01T10:00:00Z');
                   INSERT INTO messages (session_id, role, metadata_json)
                   VALUES ('to-agent', 'assistant',
                           '{"inference":{"provider":"openai"},"usage":{"inputTokens":1,"outputTokens":9}}'),
                          ('to-agent', 'assistant',
                           '{"inference":{"provider":"claude-acp"},"usage":{"inputTokens":2,"outputTokens":9}}'),
                          ('to-agent', 'assistant', 'not json'),
                          ('to-vendor', 'assistant',
                           '{"inference":{"provider":"codex-acp"},"usage":{"inputTokens":3,"outputTokens":8}}'),
                          ('to-vendor', 'assistant',
                           '{"inference":{"provider":"openai"},"usage":{"inputTokens":3,"outputTokens":9}}'),
                          -- of two replies with the same tokens the agent's decides
                          ('to-vendor', 'assistant',
                           '{"inference":{"provider":"codex-acp"},"usage":{"inputTokens":4,"outputTokens":9}}'),
                          ('to-vendor', 'assistant',
                           '{"inference":{"provider":"openai"},"usage":{"inputTokens":4,"outputTokens":9}}'),
                          ('to-vendor', 'assistant', '{"usage":{"inputTokens":5,"outputTokens":9}}');
                   INSERT INTO usage_ledger
                       (session_id, created_timestamp, model, input_tokens, output_tokens)
                   VALUES ('to-agent', 1780308000, 'gpt', 1, 9),
                          ('to-agent', 1780308000, 'opus', 2, 9),
                          ('to-vendor', 1780308000, 'gpt', 3, 8),
                          ('to-vendor', 1780308000, 'gpt', 3, 9),
                          ('to-vendor', 1780308000, 'gpt', 4, 9),
                          ('to-vendor', 1780308000, 'gpt', 5, 9),
                          -- An edited prompt or /clear deletes the reply and leaves these.
                          ('to-agent', 1780308000, 'opus', 6, 9),
                          ('to-vendor', 1780308000, 'opus', 7, 9),
                          ('cleared', 1780308000, 'current', 8, 9),
                          ('cleared', 1780308000, 'gpt', 2, 9);"#,
            )
            .unwrap();

        let mut ledger = open_db(&tmp.path().join("ledger.db")).unwrap();
        scan_goose(&mut ledger, &[root]);

        let booked: Vec<(String, i64, i64)> = ledger
            .prepare(
                "SELECT session_id, input_tokens, output_tokens FROM events
                 WHERE session_id LIKE 'to-%' OR session_id = 'cleared' ORDER BY session_id",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let expected = [("cleared", 2, 9), ("to-agent", 1, 9), ("to-vendor", 3, 9)]
            .map(|(id, input, output)| (id.to_string(), input, output));
        assert_eq!(booked, expected);
    }

    #[test]
    fn a_session_another_agent_ran_is_left_to_that_agents_own_log() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("goose/sessions");
        build_fixture(&root);
        let store = Connection::open(root.join("sessions.db")).unwrap();
        let read_from_their_own_log = [
            "claude-acp",
            "claude-code",
            "codex",
            "codex-acp",
            "copilot-acp",
            "gemini-cli",
            "pi-acp",
        ];
        // Vendors Goose calls itself, and agents no Source of this app reads.
        let only_goose_knows = [
            "openai",
            "chatgpt_codex",
            "gemini_oauth",
            "github_copilot",
            "amp-acp",
            "cursor-agent",
        ];
        for provider in read_from_their_own_log.iter().chain(&only_goose_knows) {
            store
                .execute(
                    "INSERT INTO sessions
                     (id, provider_name, created_at, updated_at, accumulated_input_tokens)
                     VALUES ('rows:' || ?1, ?1, '2026-07-01T10:00:00Z', '2026-07-01T10:00:00Z', 7),
                            ('totals:' || ?1, ?1, '2026-07-01T10:00:00Z', '2026-07-01T10:00:00Z', 7)",
                    [provider],
                )
                .unwrap();
            store
                .execute(
                    "INSERT INTO usage_ledger (session_id, created_timestamp, model, input_tokens)
                     VALUES ('rows:' || ?1, 1780308000,
                             iif(?1 LIKE '%-acp', 'current', 'a-model'), 7)",
                    [provider],
                )
                .unwrap();
        }

        let mut ledger = open_db(&tmp.path().join("ledger.db")).unwrap();
        scan_goose(&mut ledger, &[root]);

        let booked: Vec<String> = ledger
            .prepare("SELECT session_id FROM events WHERE session_id LIKE '%:%' ORDER BY 1")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let mut expected: Vec<String> = only_goose_knows
            .iter()
            .flat_map(|provider| [format!("rows:{provider}"), format!("totals:{provider}")])
            .collect();
        expected.sort_unstable();
        assert_eq!(booked, expected);
    }

    // Goose keeps writing while it is read. A row goes by its Session and its reply,
    // so a Scan has to see all of them as of one moment.
    #[test]
    fn a_session_an_agent_starts_during_a_scan_is_not_booked() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("goose/sessions");
        build_fixture(&root);
        let store = Connection::open(root.join("sessions.db")).unwrap();
        store
            .execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = OFF;")
            .unwrap();
        let mut ledger = open_db(&tmp.path().join("ledger.db")).unwrap();

        let goose = std::thread::spawn(move || {
            for number in 0..1_000 {
                for provider in ["codex", "openai"] {
                    let session = format!("{provider}:{number}");
                    store
                        .execute(
                            "INSERT INTO sessions (id, provider_name) VALUES (?1, ?2)",
                            [&session, provider],
                        )
                        .unwrap();
                    store
                        .execute(
                            "INSERT INTO usage_ledger (session_id, created_timestamp, input_tokens)
                             VALUES (?1, 1780308000, 7)",
                            [&session],
                        )
                        .unwrap();
                }
            }
        });
        while !goose.is_finished() {
            scan_goose(&mut ledger, std::slice::from_ref(&root));
        }
        goose.join().unwrap();
        scan_goose(&mut ledger, &[root]);

        let booked: (i64, i64) = ledger
            .query_row(
                "SELECT COUNT(*) FILTER (WHERE session_id LIKE 'codex:%'),
                        COUNT(*) FILTER (WHERE session_id LIKE 'openai:%')
                 FROM events",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(booked, (0, 1_000));
    }

    // The rows the official Goose 1.44.0 wrote for a Request whose tool call came as text,
    // and for one that got four empty answers. Of a pair the first row is the one to book:
    // a Scan can come between the two.
    #[test]
    fn a_request_goose_wrote_twice_is_booked_once() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("goose/sessions");
        build_fixture(&root);
        Connection::open(root.join("sessions.db"))
            .unwrap()
            .execute_batch(
                "INSERT INTO usage_ledger
                 (session_id, created_timestamp, model, input_tokens, output_tokens, cache_read_tokens)
                 VALUES ('twice', 1798131181, 'qwen3-coder:30b', 3314, 24, NULL),
                        ('alone', 1798131181, 'qwen3-coder:30b', 3314, 24, NULL),
                        ('alone too', 1798131181, 'qwen3-coder:30b', 3314, 24, NULL),
                        ('twice', 1798131182, 'qwen3-coder:30b', 3314, 24, NULL),
                        ('twice', 1798131182, 'qwen3-coder:30b', 3375, 6, NULL),
                        ('asked again', 1798131181, 'qwen3-coder:30b', 3317, 1, NULL),
                        ('asked again', 1798131181, 'qwen3-coder:30b', 3317, 1, NULL),
                        ('asked again', 1798131181, 'qwen3-coder:30b', 3317, 1, NULL),
                        ('asked again', 1798131181, 'qwen3-coder:30b', 3317, 1, NULL),
                        ('asked twice again', 1798131181, 'qwen3-coder:30b', 3317, 1, NULL),
                        ('asked twice again', 1798131181, 'qwen3-coder:30b', 3317, 1, NULL),
                        ('asked twice again', 1798131181, 'qwen3-coder:30b', 3317, 1, NULL),
                        ('same length', 1798131181, 'qwen3-coder:30b', 3314, 24, NULL),
                        ('same length', 1798131181, 'qwen3-coder:30b', 3375, 24, NULL),
                        ('later', 1798131181, 'qwen3-coder:30b', 3314, 24, NULL),
                        ('later', 1798131183, 'qwen3-coder:30b', 3314, 24, NULL),
                        ('cached', 1798131181, 'qwen3-coder:30b', 3314, 24, 0),
                        ('cached', 1798131181, 'qwen3-coder:30b', 3314, 24, 3000),
                        ('two models', 1798131181, 'qwen3-coder:30b', 3314, 24, NULL),
                        ('two models', 1798131181, 'qwen3', 3314, 24, NULL);",
            )
            .unwrap();
        let mut ledger = open_db(&tmp.path().join("ledger.db")).unwrap();
        scan_goose(&mut ledger, &[root]);

        let booked: Vec<(String, i64, i64)> = ledger
            .prepare(
                "SELECT session_id, COUNT(*), MIN(timestamp) FROM events
                 WHERE timestamp >= 1798131181 GROUP BY 1 ORDER BY 1",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let expected = [
            ("alone", 1),
            ("alone too", 1),
            ("asked again", 4),
            ("asked twice again", 3),
            ("cached", 2),
            ("later", 2),
            ("same length", 2),
            ("twice", 2),
            ("two models", 2),
        ]
        .map(|(session, records)| (session.to_string(), records, 1798131181));
        assert_eq!(booked, expected);
    }

    #[test]
    fn unchanged_database_is_not_reopened() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("goose/sessions");
        build_fixture(&root);
        for name in ["legacy-wins.jsonl", "legacy-only.jsonl", "malformed.jsonl"] {
            fs::remove_file(root.join(name)).unwrap();
        }
        let database_path = fs::canonicalize(root.join("sessions.db")).unwrap();
        let mut ledger = open_db(&tmp.path().join("ledger.db")).unwrap();

        scan_goose(&mut ledger, &[root.clone()]);
        assert!(get_file_state(&ledger, &database_path.to_string_lossy())
            .unwrap()
            .is_some());

        fs::write(&database_path, "not sqlite").unwrap();
        let mut state = file_state_of(&database_path);
        state.byte_offset = super::PARSER_VERSION;
        set_file_state(&ledger, &database_path.to_string_lossy(), state).unwrap();

        let second = scan_goose(&mut ledger, &[root]);
        assert!(second.error.is_none());
        assert_eq!(second.events_inserted, 0);
    }

    #[test]
    fn unchanged_legacy_file_is_not_reopened() {
        let tmp = tempfile::tempdir().unwrap();
        let session_path = tmp.path().join("legacy.jsonl");
        fs::write(
            &session_path,
            r#"{"id":"legacy","created_at":"2026-07-01T10:07:00Z","usage":{"input_tokens":10,"output_tokens":2}}
"#,
        )
        .unwrap();
        let session_path = fs::canonicalize(session_path).unwrap();
        let mut ledger = open_db(&tmp.path().join("ledger.db")).unwrap();

        scan_goose(&mut ledger, std::slice::from_ref(&session_path));
        assert!(get_file_state(&ledger, &session_path.to_string_lossy())
            .unwrap()
            .is_some());

        fs::write(&session_path, "not json\n").unwrap();
        let mut state = file_state_of(&session_path);
        state.byte_offset = 1;
        set_file_state(&ledger, &session_path.to_string_lossy(), state).unwrap();

        let second = scan_goose(&mut ledger, std::slice::from_ref(&session_path));
        assert!(second.error.is_none());
        assert_eq!(second.events_inserted, 0);
    }

    #[test]
    fn file_state_failure_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("goose/sessions");
        build_fixture(&root);
        let mut ledger = open_db(&tmp.path().join("ledger.db")).unwrap();
        ledger.execute("DROP TABLE scanned_files", []).unwrap();

        let result = scan_goose(&mut ledger, &[root]);

        assert_eq!(result.events_inserted, 4);
        assert!(result
            .error
            .as_deref()
            .is_some_and(|error| error.contains("file-state update failed")));
    }
}
