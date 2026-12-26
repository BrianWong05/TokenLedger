//! Repairs the Codex Records that 0.4.6 and older left in the Ledger (ADR-0028).
//!
//! They were named after the position of their line in the log. Then Codex
//! rewrote its logs, every line moved, and every Request was booked a second
//! time. Many a subagent's log also opens with a copy of the Session it was
//! started from, and those Requests were booked again for each subagent.
//!
//! Emptying the Ledger and reading the logs again is no way out: Codex thins its
//! logs out too, and some Requests are left nowhere but in the Ledger. So each
//! old Record gets the name its Request goes by today, and two Records of one
//! Request meet under it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::error::Error;
use std::io::{BufRead, ErrorKind};
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use serde_json::Value;

use super::codex::{open_rollout, parse_file, request_key, session_of, tokens, Tokens};
use crate::db;
use crate::time::iso_to_epoch;

/// The Records that still go by the position of their line.
const OLD: &str = "dedup_key >= 'codex:' AND dedup_key < 'codex;'";

/// What a Session's log can say about the Session's old Records.
#[derive(Default)]
struct Log {
    /// The thread the Session was started from.
    parent: Option<String>,
    /// The line at (position, second) from which 0.4.6 booked so many tokens: its
    /// running total, and what its Request used by its own account.
    lines: HashMap<(i64, i64, Tokens), (Tokens, Tokens)>,
    /// Every running total the log proves, and what was used to get there: nothing
    /// where it has no line for that.
    totals: HashMap<Tokens, Tokens>,
}

struct Record {
    id: i64,
    position: i64,
    second: i64,
    used: Tokens,
}

/// Returns whether there were old Records; none is left afterwards. On an error
/// the Ledger is as it was, and Codex must not be scanned: the new names would
/// stand beside the old ones.
pub(super) fn repair(
    conn: &mut Connection,
    files: &HashSet<&Path>,
) -> Result<bool, Box<dyn Error>> {
    let any = format!("SELECT EXISTS(SELECT 1 FROM events WHERE {OLD})");
    if !conn.query_row(&any, [], |r| r.get(0))? {
        return Ok(false);
    }
    // The write lock comes first: a second copy of the app may be at the same work.
    // Then the copy of the Ledger: where there can be none, every scan tries again,
    // and need not read all the logs for that.
    back_up(&*conn.transaction_with_behavior(TransactionBehavior::Immediate)?)?;
    let logs = read_logs(files)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let sessions = old_records(&tx)?;

    let in_ledger = tx
        .prepare(
            "SELECT DISTINCT session_id FROM events \
             WHERE source = 'codex' AND session_id IS NOT NULL",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    let mut threads: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for session in in_ledger.iter().chain(logs.keys()) {
        if let Some(thread) = thread_of(session) {
            threads.entry(thread).or_default().insert(session);
        }
    }
    {
        let mut rename = tx.prepare("UPDATE OR IGNORE events SET dedup_key = ?2 WHERE rowid = ?1")?;
        let mut remove = tx.prepare("DELETE FROM events WHERE rowid = ?1")?;
        let mut inherited = Vec::new();
        let no_log = Log::default();
        for (session, records) in &sessions {
            let ancestors = ancestors(session, &logs, &threads);
            let log = logs.get(session).unwrap_or(&no_log);
            for (record, total) in records.iter().zip(totals(records, log)) {
                // Records come in the order they were booked, so where a name is
                // taken the Record that was there first keeps it.
                let named = match total {
                    Some(total) => {
                        rename.execute(params![record.id, request_key(session, total)])? == 1
                    }
                    None => false,
                };
                if !named {
                    remove.execute([record.id])?;
                }
                inherited.extend(
                    total.filter(|_| named).map(|total| (record.id, total, ancestors.clone())),
                );
            }
        }
        let mut booked = tx.prepare("SELECT 1 FROM events WHERE dedup_key = ?1")?;
        let mut coming: HashMap<&str, HashSet<String>> = HashMap::new();
        for (id, total, ancestors) in inherited {
            for ancestor in ancestors {
                let name = request_key(ancestor, total);
                // Asking the scan takes long, so only where the total is there at all.
                let in_log = logs.get(ancestor).is_some_and(|log| log.totals.contains_key(&total));
                if booked.exists([&name])?
                    || in_log
                        && coming
                            .entry(ancestor)
                            .or_insert_with(|| requests_in(files, ancestor))
                            .contains(&name)
                {
                    remove.execute([id])?;
                    break;
                }
            }
        }
    }
    // The same versions froze OpenAI's Flex rate for codex-auto-review, which is
    // half the List Price (ADR-0021).
    tx.execute(
        "UPDATE model_price_history SET input_per_tok = 2 * input_per_tok, \
         output_per_tok = 2 * output_per_tok, cache_read_per_tok = 2 * cache_read_per_tok, \
         cache_write_5m_per_tok = 2 * cache_write_5m_per_tok, \
         cache_write_1h_per_tok = 2 * cache_write_1h_per_tok \
         WHERE model = 'codex-auto-review' AND input_per_tok = 1e-7 AND output_per_tok = 6e-7",
        [],
    )?;
    // Every log is read again: what 0.4.6 missed or got wrong is in there.
    for path in files {
        db::clear_file_state(&tx, &path.to_string_lossy())?;
    }
    tx.commit()?;
    Ok(true)
}

/// The logs that old Records were read from, as they were and packed. This launch
/// may look nowhere near them, as CODEX_HOME is not always to be seen, and the
/// repair is done only once.
pub(super) fn logs_of_old_records(conn: &Connection) -> rusqlite::Result<Vec<PathBuf>> {
    let logs = conn
        .prepare(&format!("SELECT DISTINCT source_file FROM events WHERE {OLD}"))?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(logs.iter().flat_map(|log| [log.into(), format!("{log}.zst").into()]).collect())
}

/// The old Records of each Session, in the order they were booked.
fn old_records(conn: &Connection) -> rusqlite::Result<BTreeMap<String, Vec<Record>>> {
    let mut sessions: BTreeMap<String, Vec<Record>> = BTreeMap::new();
    let mut stmt = conn.prepare(&format!(
        "SELECT rowid, substr(dedup_key, 7), timestamp, \
                input_tokens + cache_read_tokens + cache_write_5m_tokens + cache_write_1h_tokens, \
                cache_read_tokens, output_tokens \
         FROM events WHERE {OLD} ORDER BY rowid"
    ))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        let (session, position) = name.rsplit_once(':').unwrap_or((&name, ""));
        sessions.entry(session.to_string()).or_default().push(Record {
            id: row.get(0)?,
            position: position.parse().unwrap_or(0),
            second: row.get(2)?,
            used: [row.get(3)?, row.get(4)?, row.get(5)?],
        });
    }
    Ok(sessions)
}

/// The running total each Record of a Session stands for, or None where its own
/// line says its Request used something else: 0.4.6 booked the first total of a
/// cut-down log as one Request.
fn totals(records: &[Record], log: &Log) -> Vec<Option<Tokens>> {
    let mut running = [0; 3];
    let mut last = 0;
    let mut result = Vec::new();
    for record in records {
        let first = &records[0];
        if record.position <= last || (record.second, record.used) == (first.second, first.used) {
            // The log was read from its start again.
            running = [0; 3];
        }
        last = record.position;
        // In a cut-down log all lines have one second, so the position is not enough.
        let line = (record.position, record.second, record.used);
        if let Some((total, used)) = log.lines.get(&line) {
            running = *total;
            result.push((*used == record.used).then_some(running));
            continue;
        }
        // The line has moved or gone, but the Requests before it still add up.
        let sum = [0, 1, 2].map(|n| running[n] + record.used[n]);
        running = if log.totals.contains_key(&sum) {
            sum
        } else {
            // Something is missing before it. Its size finds it then: no two
            // Requests of a log use the same (ADR-0028).
            let same = log.totals.iter().find(|(_, used)| **used == record.used);
            same.map_or(sum, |(total, _)| *total)
        };
        result.push(Some(running));
    }
    result
}

/// `rollout-2026-08-12T12-00-00-<thread>`, with a suffix once the thread was
/// taken back to an earlier turn and goes on in another log.
fn thread_of(session: &str) -> Option<&str> {
    session.get(28..64)
}

/// The Sessions this one was started from, the nearest first.
fn ancestors<'a>(
    session: &str,
    logs: &'a HashMap<String, Log>,
    threads: &HashMap<&'a str, BTreeSet<&'a str>>,
) -> Vec<&'a str> {
    let parent_of = |session: &str| logs.get(session).and_then(|log| log.parent.as_deref());
    let mut found = Vec::new();
    let mut seen = HashSet::from([thread_of(session)]);
    let mut parent = parent_of(session);
    while let Some(thread) = parent.filter(|thread| seen.insert(Some(thread))) {
        let sessions = threads.get(thread);
        found.extend(sessions.into_iter().flatten());
        parent = sessions.into_iter().flatten().find_map(|session| parent_of(session));
    }
    found
}

/// The Requests the scan is about to book from a Session's log, by name. The scan
/// itself has to say: a total in the log may belong to a copy as well, and from a
/// damaged log nothing is booked at all.
fn requests_in(files: &HashSet<&Path>, session: &str) -> HashSet<String> {
    files
        .iter()
        .filter(|path| session_of(path) == session)
        .filter_map(|path| parse_file(open_rollout(path).ok()?, session, "").ok())
        .flat_map(|log| log.events)
        .map(|event| event.dedup_key)
        .collect()
}

fn read_logs(files: &HashSet<&Path>) -> std::io::Result<HashMap<String, Log>> {
    let mut logs = HashMap::new();
    for path in files {
        match read_log(path, logs.entry(session_of(path)).or_default()) {
            // Codex packed or unpacked it just now. The next scan finds it.
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(e),
            // A damaged log still says what stands before the damage.
            _ => {}
        }
    }
    Ok(logs)
}

fn read_log(path: &Path, log: &mut Log) -> std::io::Result<()> {
    let mut rollout = open_rollout(path)?;
    let (mut end, mut line) = (0, Vec::new());
    let mut opened = false;
    let mut before = [0; 3];
    loop {
        let position = end;
        line.clear();
        end += rollout.read_until(b'\n', &mut line)? as i64;
        if end == position {
            return Ok(());
        }
        // Nearly all of a log is conversation, which need not be parsed.
        let Some(v) = std::str::from_utf8(&line)
            .ok()
            .filter(|l| l.contains("\"token_count\"") || l.contains("\"session_meta\""))
            .and_then(|l| serde_json::from_str::<Value>(l).ok())
        else {
            continue;
        };
        if v.get("type").and_then(|t| t.as_str()) == Some("session_meta") {
            // The first is the log's own, the others came with a copy.
            if !std::mem::replace(&mut opened, true) {
                log.parent = [
                    "/payload/forked_from_id",
                    "/payload/parent_thread_id",
                    "/payload/source/subagent/thread_spawn/parent_thread_id",
                ]
                .iter()
                .find_map(|id| Some(v.pointer(id)?.as_str()?.to_string()));
            }
            continue;
        }
        let Some(total) = v.pointer("/payload/info/total_token_usage").map(tokens) else {
            continue;
        };
        let used = v.pointer("/payload/info/last_token_usage").map(tokens).unwrap_or_default();
        let second =
            v.get("timestamp").and_then(|t| t.as_str()).and_then(iso_to_epoch).unwrap_or(0);
        // 0.4.6 booked the step from the line before. One with more cached than
        // prompt it skipped, and the next was measured without that line.
        let step = [0, 1, 2].map(|n| (total[n] - before[n]).max(0));
        if step[1] <= step[0] {
            before = total;
        }
        log.lines.insert((position, second, step), (total, used));
        let known = log.totals.entry(total).or_default();
        *known = used.max(*known);
        log.totals.entry([0, 1, 2].map(|n| total[n] - used[n])).or_default();
    }
}

/// Keeps a copy of the whole Ledger beside it, as it was before the first repair.
/// It takes a connection of its own: SQLite copies nothing inside a transaction.
fn back_up(conn: &Connection) -> Result<(), Box<dyn Error>> {
    let ledger = conn.path().ok_or("the Ledger is not a file")?;
    let copy = PathBuf::from(format!("{ledger}.pre-codex-repair.bak"));
    if copy.exists() {
        return Ok(());
    }
    let unfinished = PathBuf::from(format!("{ledger}.pre-codex-repair.tmp"));
    let _ = std::fs::remove_file(&unfinished);
    let copied = Connection::open_with_flags(ledger, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|reader| reader.execute("VACUUM INTO ?1", [unfinished.to_string_lossy()]));
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&unfinished);
        return Err(format!("no copy of the Ledger could be kept: {e}").into());
    }
    std::fs::rename(unfinished, copy)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::codex::scan_codex;
    use super::*;
    use crate::types::{CtxTokens, FileState, SourceScanResult, UsageEvent};
    use std::io::Write;

    /// The UUIDv7 of a thread or a turn that began `s` seconds after 12:00.
    fn id(s: u64) -> String {
        let at = 1_786_536_000_000 + s * 1000;
        format!("{:08x}-{:04x}-7000-8000-000000000000", at >> 16, at & 0xffff)
    }

    fn session(thread: u64) -> String {
        format!("rollout-2026-08-12T12-00-00-{}", id(thread))
    }

    fn stamp(s: u64) -> String {
        format!("2026-08-12T12:{:02}:{:02}.000Z", s / 60, s % 60)
    }

    fn meta(thread: u64, parent: Option<u64>) -> String {
        let parent = parent.map_or("null".to_string(), |p| format!(r#""{}""#, id(p)));
        format!(
            r#"{{"timestamp":"{}","type":"session_meta","payload":{{"id":"{}","parent_thread_id":{parent},"cwd":"/p"}}}}"#,
            stamp(thread),
            id(thread)
        )
    }

    fn turn(s: u64) -> String {
        format!(
            r#"{{"timestamp":"{}","type":"turn_context","payload":{{"turn_id":"{}","model":"gpt-5.6-sol"}}}}"#,
            stamp(s),
            id(s)
        )
    }

    /// The running total after a Request, and what the Request itself used.
    fn count(s: u64, total: Tokens, own: Tokens) -> String {
        let usage = |[input, cached, output]: Tokens| {
            format!(
                r#"{{"input_tokens":{input},"cached_input_tokens":{cached},"output_tokens":{output}}}"#
            )
        };
        format!(
            r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{},"last_token_usage":{}}}}}}}"#,
            stamp(s),
            usage(total),
            usage(own)
        )
    }

    /// What Codex did to its logs in September 2026: every line one field longer.
    fn rewritten(lines: &[String]) -> Vec<String> {
        lines.iter().map(|l| l.replacen('{', r#"{"ordinal":1,"#, 1)).collect()
    }

    struct Setup {
        dir: tempfile::TempDir,
        conn: Connection,
    }

    impl Setup {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let conn = db::open_db(&dir.path().join("t.db")).unwrap();
            Setup { dir, conn }
        }

        fn log(&self, thread: u64, lines: &[String]) -> PathBuf {
            let root = self.dir.path().join("sessions");
            std::fs::create_dir_all(&root).unwrap();
            let path = root.join(session(thread) + ".jsonl");
            std::fs::write(&path, lines.join("\n") + "\n").unwrap();
            path
        }

        /// Writes a log and books it the way 0.4.6 did: every step of the
        /// running total, named after the position of its line. A step with more
        /// cached than prompt was as good as not there.
        fn booked_before(&mut self, thread: u64, reading: i64, lines: &[String]) -> PathBuf {
            let path = self.log(thread, lines);
            let meta = std::fs::metadata(&path).unwrap();
            let mtime = meta.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap();
            let read =
                FileState { size: meta.len() as i64, mtime: mtime.as_secs() as i64, byte_offset: 1 };
            db::set_file_state(&self.conn, &path.to_string_lossy(), read).unwrap();
            let (mut position, mut before, mut events) = (0, [0; 3], Vec::new());
            for line in lines {
                let v: Value = serde_json::from_str(line).unwrap();
                if let Some(total) = v.pointer("/payload/info/total_token_usage").map(tokens) {
                    let used = [0, 1, 2].map(|n| (total[n] - before[n]).max(0));
                    let skipped = used[1] > used[0];
                    before = if skipped { before } else { total };
                    if used != [0; 3] && !skipped {
                        events.push(UsageEvent {
                            dedup_key: format!("codex:{}:{position}", session(thread)),
                            source: "codex".into(),
                            timestamp: iso_to_epoch(v["timestamp"].as_str().unwrap()).unwrap(),
                            model: Some("gpt-5.6-sol".into()),
                            project: None,
                            api_calls: 1,
                            // A cache write is a part of the prompt, too.
                            input_tokens: used[0] - used[1] - 1,
                            output_tokens: used[2],
                            cache_read_tokens: used[1],
                            cache_write_5m_tokens: 1,
                            cache_write_1h_tokens: 0,
                            source_file: path.to_string_lossy().into(),
                            session_id: Some(session(thread)),
                            reasoning_tokens: None,
                            // Tells the readings of one Request apart.
                            ctx: CtxTokens { messages: Some(reading), ..Default::default() },
                        });
                    }
                }
                position += line.len() + 1;
            }
            db::insert_events(&mut self.conn, &events).unwrap();
            path
        }

        fn scan(&mut self) -> SourceScanResult {
            let roots = ["sessions", "archived_sessions"].map(|root| self.dir.path().join(root));
            scan_codex(&mut self.conn, &roots)
        }

        fn archive(&self, log: PathBuf) -> PathBuf {
            let folder = self.dir.path().join("archived_sessions");
            std::fs::create_dir_all(&folder).unwrap();
            let archived = folder.join(log.file_name().unwrap());
            std::fs::rename(log, &archived).unwrap();
            archived
        }

        /// Every Record of a thread: what it used, and which reading booked it
        /// (none: the scan did).
        fn records(&self, thread: u64) -> Vec<(Tokens, Option<i64>)> {
            self.conn
                .prepare(
                    "SELECT input_tokens + cache_read_tokens + cache_write_5m_tokens, \
                            cache_read_tokens, output_tokens, ctx_messages \
                     FROM events WHERE session_id = ?1 ORDER BY timestamp, rowid",
                )
                .unwrap()
                .query_map([session(thread)], |r| {
                    Ok(([r.get(0)?, r.get(1)?, r.get(2)?], r.get(3)?))
                })
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        }

        fn backup(&self) -> PathBuf {
            self.dir.path().join("t.db.pre-codex-repair.bak")
        }
    }

    #[test]
    fn a_request_booked_from_both_layouts_of_its_log_is_booked_once() {
        let mut s = Setup::new();
        let mut lines = vec![
            meta(0, None),
            turn(1),
            count(2, [100, 20, 10], [100, 20, 10]),
            count(3, [250, 90, 30], [150, 70, 20]),
        ];
        s.booked_before(0, 1, &lines);
        lines.push(count(4, [400, 200, 45], [150, 110, 15]));
        s.booked_before(0, 2, &rewritten(&lines));
        assert_eq!(s.records(0).len(), 5);

        let scan = s.scan();

        assert_eq!(scan.error, None);
        assert_eq!(scan.events_inserted, 1, "the Overview asks again only when a scan has news");
        assert_eq!(
            s.records(0),
            [([100, 20, 10], Some(1)), ([150, 70, 20], Some(1)), ([150, 110, 15], Some(2))],
            "the Record that was there first stays",
        );
        assert_eq!(s.scan().events_inserted, 0);
        assert_eq!(s.records(0).len(), 3);
    }

    #[test]
    fn a_log_of_one_request_is_recognised_although_its_line_only_moved_on() {
        // With the log gone, nothing but the Request itself shows that it was
        // read from the start again: the second position is above the first.
        let mut s = Setup::new();
        let lines = [meta(0, None), turn(1), count(2, [100, 20, 10], [100, 20, 10])];
        s.booked_before(0, 1, &lines);
        let gone = s.booked_before(0, 2, &rewritten(&lines));
        std::fs::remove_file(gone).unwrap();
        s.scan();
        assert_eq!(s.records(0), [([100, 20, 10], Some(1))]);
    }

    #[test]
    fn a_request_only_the_ledger_still_holds_survives() {
        // Codex kept the end of this subagent's log. Its first total restates
        // what came before the cut, and 0.4.6 booked that whole past as one
        // Request more.
        let late = count(14, [18_000, 15_000, 150], [7_000, 6_000, 50]);
        for log_is_there in [true, false] {
            let mut s = Setup::new();
            s.booked_before(10, 1, &[
                meta(10, Some(0)),
                turn(11),
                count(12, [5_000, 4_000, 60], [5_000, 4_000, 60]),
                count(13, [11_000, 9_000, 100], [6_000, 5_000, 40]),
                late.clone(),
            ]);
            let log = s.booked_before(10, 2, &rewritten(&[
                meta(10, Some(0)),
                count(10, [11_000, 9_000, 100], [0, 0, 0]),
                turn(11),
                late.clone(),
            ]));
            assert_eq!(s.records(10).len(), 5);
            if !log_is_there {
                std::fs::remove_file(log).unwrap();
            }

            s.scan();

            assert_eq!(
                s.records(10),
                [
                    ([5_000, 4_000, 60], Some(1)),
                    ([6_000, 5_000, 40], Some(1)),
                    ([7_000, 6_000, 50], Some(1)),
                ],
                "log is there: {log_is_there}",
            );
        }
    }

    #[test]
    fn a_record_of_the_whole_past_gives_way_to_the_request_on_its_line() {
        let mut s = Setup::new();
        s.booked_before(10, 1, &[
            meta(10, Some(0)),
            turn(11),
            count(12, [900_000, 800_000, 5_000], [3_000, 2_000, 40]),
            count(13, [904_000, 803_000, 5_050], [4_000, 3_000, 50]),
        ]);
        s.scan();
        assert_eq!(s.records(10), [([3_000, 2_000, 40], None), ([4_000, 3_000, 50], Some(1))]);
    }

    #[test]
    fn what_broke_off_and_what_was_taken_back_keep_their_tokens() {
        // 0.4.6 booked each step of the total, so it had these right.
        for (own, after) in [
            ([100, 20, 10], vec![[100, 20, 10], [300, 180, 35]]),
            ([150, 110, 15], vec![[100, 20, 10], [150, 70, 20], [150, 110, 15]]),
        ] {
            let mut s = Setup::new();
            s.booked_before(0, 1, &[
                meta(0, None),
                turn(1),
                count(2, [100, 20, 10], [100, 20, 10]),
                count(3, [400, 200, 45], own),
            ]);
            s.scan();
            let sizes: Vec<Tokens> = s.records(0).iter().map(|r| r.0).collect();
            assert_eq!(sizes, after);
        }
    }

    #[test]
    fn a_sum_that_fits_goes_before_the_size_of_a_request() {
        // The second response broke off, and the line of the third gives the size
        // that the second had.
        let mut s = Setup::new();
        let size = [150, 70, 20];
        let lines = [
            meta(0, None),
            turn(1),
            count(2, [100, 20, 10], [100, 20, 10]),
            count(3, [250, 90, 30], [100, 20, 10]),
            count(4, [400, 160, 50], size),
        ];
        s.booked_before(0, 1, &lines);
        s.log(0, &rewritten(&lines));
        s.scan();
        assert_eq!(s.records(0), [([100, 20, 10], Some(1)), (size, Some(1)), (size, Some(1))]);
    }

    #[test]
    fn a_first_request_is_not_taken_for_the_whole_past() {
        // The log was cut right behind the first Request, so its first total is
        // that Request, and the line says that nothing was used.
        let mut s = Setup::new();
        let first = [5_000, 4_000, 60];
        s.booked_before(10, 1, &[meta(10, Some(0)), turn(11), count(12, first, first)]);
        s.log(10, &rewritten(&[meta(10, Some(0)), count(10, first, [0, 0, 0]), turn(11)]));
        s.scan();
        assert_eq!(s.records(10), [(first, Some(1))]);
    }

    /// A Session, a subagent started from it, and a fork of that. Each log
    /// opens with a copy of everything before.
    fn family() -> [Vec<String>; 3] {
        let main = vec![
            meta(0, None),
            turn(1),
            count(2, [100, 20, 10], [100, 20, 10]),
            count(3, [250, 90, 30], [150, 70, 20]),
        ];
        let mut child = vec![meta(60, Some(0))];
        child.extend(main.clone());
        child.extend([turn(61), count(62, [400, 200, 45], [150, 110, 15])]);
        let mut grandchild =
            vec![meta(120, Some(60)).replace("parent_thread_id", "forked_from_id")];
        grandchild.extend(child.clone());
        grandchild.extend([turn(121), count(122, [600, 380, 55], [200, 180, 10])]);
        [main, child, grandchild]
    }

    #[test]
    fn a_subagents_copies_go_and_its_own_requests_stay() {
        let mut s = Setup::new();
        for (thread, lines) in [120, 60, 0].into_iter().zip(family().iter().rev()) {
            s.booked_before(thread, 1, lines);
        }
        assert_eq!((s.records(60).len(), s.records(120).len()), (3, 4));

        s.scan();

        assert_eq!(s.records(0), [([100, 20, 10], Some(1)), ([150, 70, 20], Some(1))]);
        assert_eq!(s.records(60), [([150, 110, 15], Some(1))]);
        assert_eq!(s.records(120), [([200, 180, 10], Some(1))]);
    }

    #[test]
    fn an_archived_log_is_asked_like_any_other() {
        let mut s = Setup::new();
        let [main, child, _] = family();
        s.booked_before(0, 1, &main);
        let child = s.booked_before(60, 1, &child);
        // A fork that goes on from the total of the Session it was started from.
        let fork = s.booked_before(90, 1, &[
            meta(90, Some(0)).replace("parent_thread_id", "forked_from_id"),
            turn(91),
            count(92, [313, 111, 31], [63, 21, 1]),
        ]);
        s.archive(child);
        let fork = s.archive(fork);

        s.scan();

        assert_eq!(s.records(60), [([150, 110, 15], Some(1))]);
        assert_eq!(s.records(90), [([63, 21, 1], None)]);

        // Taken out of the archive again, it is still the same log.
        std::fs::rename(&fork, s.dir.path().join("sessions").join(fork.file_name().unwrap()))
            .unwrap();
        assert_eq!(s.scan().events_inserted, 0);
    }

    #[test]
    fn a_log_this_launch_does_not_look_for_is_asked_all_the_same() {
        // It lies in a Codex home that only some launches are told of.
        for packed in [false, true] {
            let mut s = Setup::new();
            let log = s.booked_before(10, 1, &[
                meta(10, Some(0)),
                turn(11),
                count(12, [900_000, 800_000, 5_000], [3_000, 2_000, 40]),
                count(13, [904_000, 803_000, 5_050], [4_000, 3_000, 50]),
            ]);
            if packed {
                let bytes = zstd::encode_all(&std::fs::read(&log).unwrap()[..], 0).unwrap();
                std::fs::write(log.with_extension("jsonl.zst"), bytes).unwrap();
                std::fs::remove_file(log).unwrap();
            }
            let elsewhere = [s.dir.path().join("another home")];
            assert_eq!(scan_codex(&mut s.conn, &elsewhere).error, None);
            assert_eq!(
                s.records(10),
                [([3_000, 2_000, 40], None), ([4_000, 3_000, 50], Some(1))],
                "packed: {packed}",
            );
        }
    }

    #[test]
    fn the_log_this_launch_looks_for_gives_the_tool_calls() {
        // The old Records name a log in a home that this launch does not look for.
        // Codex keeps the time when it rewrites a log, so both have the same.
        let mut s = Setup::new();
        let call = |at| {
            format!(
                r#"{{"timestamp":"{}","type":"response_item","payload":{{"type":"function_call","name":"shell"}}}}"#,
                stamp(at)
            )
        };
        let mut lines = vec![meta(0, None), turn(1), call(1), count(2, [100, 20, 10], [100, 20, 10])];
        let named = s.booked_before(0, 1, &lines);
        lines.extend([call(3), count(4, [250, 90, 30], [150, 70, 20])]);
        let home = s.dir.path().join("another home");
        std::fs::create_dir(&home).unwrap();
        let mut log = std::fs::File::create(home.join(session(0) + ".jsonl")).unwrap();
        log.write_all(lines.join("\n").as_bytes()).unwrap();
        log.set_modified(named.metadata().unwrap().modified().unwrap()).unwrap();

        assert_eq!(scan_codex(&mut s.conn, &[home]).error, None);

        let calls: i64 =
            s.conn.query_row("SELECT SUM(calls) FROM ctx_tools", [], |r| r.get(0)).unwrap();
        assert_eq!((calls, s.records(0).len()), (2, 2));
    }

    #[test]
    fn a_line_that_only_stands_where_a_copy_stood_is_not_taken_for_it() {
        // Every line of a cut-down log has the second the log began, and so had
        // every line of the copy at its head. The position can agree by chance.
        let requests = [
            ([100, 20, 10], [100, 20, 10]),
            ([250, 90, 30], [150, 70, 20]),
            ([400, 200, 45], [150, 110, 15]),
        ];
        let mut main = vec![meta(0, None), turn(1)];
        let mut whole = vec![meta(10, Some(0)), meta(0, None), turn(1)];
        for (at, (total, own)) in (2..).zip(requests) {
            main.push(count(at, total, own));
            whole.push(count(10, total, own));
        }
        whole.extend([turn(11), count(12, [600, 300, 60], [200, 100, 15])]);
        let cut = |answer: usize| {
            vec![
                meta(10, Some(0)),
                count(10, [400, 200, 45], [0, 0, 0]),
                turn(11),
                format!(r#"{{"type":"response_item","text":"{}"}}"#, "x".repeat(answer)),
                count(10, [600, 300, 60], [200, 100, 15]),
            ]
        };
        let bytes = |lines: &[String]| lines.iter().map(|line| line.len() + 1).sum::<usize>();
        let second_copy = bytes(&whole[..4]);
        let mut s = Setup::new();
        s.booked_before(0, 1, &main);
        s.booked_before(10, 1, &whole);
        s.log(10, &cut(second_copy - bytes(&cut(0)[..4])));

        s.scan();

        assert_eq!(s.records(0).len(), 3);
        assert_eq!(s.records(10), [([200, 100, 15], Some(1))]);
    }

    #[test]
    fn a_record_behind_steps_that_were_skipped_is_found_by_its_line() {
        // The counter started over, and 0.4.6 measured on from the first line.
        let mut s = Setup::new();
        let requests = [
            ([90_000, 3_000, 700], [90_000, 3_000, 700]),
            ([5_000, 4_000, 60], [5_000, 4_000, 60]),
            ([95_000, 44_000, 100], [90_000, 40_000, 40]),
            ([185_000, 84_000, 141], [90_000, 40_000, 41]),
        ];
        let mut lines = vec![meta(0, None), turn(1)];
        lines.extend((2..).zip(requests).map(|(at, (total, own))| count(at, total, own)));
        s.booked_before(0, 1, &lines);
        assert_eq!(s.records(0).len(), 2);
        s.scan();
        let sizes: Vec<Tokens> = s.records(0).iter().map(|r| r.0).collect();
        assert_eq!(sizes, requests.map(|(_, own)| own));
    }

    #[test]
    fn a_copy_of_a_turn_taken_back_in_the_parent_goes_too() {
        // The parent's log has no line for it any more, only the total after it.
        let mut s = Setup::new();
        let [main, mut child, _] = family();
        s.booked_before(0, 1, &[
            main[0].clone(),
            main[1].clone(),
            main[2].clone(),
            count(70, [400, 200, 45], [150, 110, 15]),
        ]);
        child.pop();
        child.push(count(62, [310, 111, 33], [60, 21, 3]));
        s.booked_before(60, 1, &child);
        s.scan();
        assert_eq!(
            s.records(0),
            [([100, 20, 10], Some(1)), ([150, 70, 20], None), ([150, 110, 15], None)],
        );
        assert_eq!(s.records(60), [([60, 21, 3], Some(1))]);
    }

    #[test]
    fn a_log_that_names_itself_as_its_parent_holds_no_copies() {
        let mut s = Setup::new();
        let first = [100, 20, 10];
        s.booked_before(60, 1, &[meta(60, Some(60)), turn(61), count(62, first, first)]);
        s.scan();
        assert_eq!(s.records(60), [(first, Some(1))]);
    }

    #[test]
    fn copies_are_known_by_the_parents_records_once_its_log_is_gone() {
        let mut s = Setup::new();
        let [main, mut child, _] = family();
        // Codex 0.119 to 0.128 could name the parent only here.
        let parent = format!(r#""parent_thread_id":"{}""#, id(0));
        let source = format!(r#""source":{{"subagent":{{"thread_spawn":{{{parent}}}}}}}"#);
        child[0] = child[0].replace(&parent, &source);
        let gone = s.booked_before(0, 1, &main);
        s.booked_before(60, 1, &child);
        std::fs::remove_file(gone).unwrap();
        s.scan();
        assert_eq!((s.records(0).len(), s.records(60).len()), (2, 1));
    }

    #[test]
    fn a_first_turn_that_was_taken_back_keeps_its_tokens() {
        // Codex had left it out of the log before 0.4.6 read it, which booked the
        // whole total. That is right here: the Session was started from no other.
        let mut s = Setup::new();
        s.booked_before(0, 1, &[meta(0, None), turn(1), count(2, [250, 90, 30], [150, 70, 20])]);
        s.scan();
        assert_eq!(s.records(0), [([100, 20, 10], None), ([150, 70, 20], None)]);
    }

    #[test]
    fn copies_are_known_by_the_parents_log_when_only_this_scan_reads_it() {
        // Codex had compressed the parent's log before 0.4.6 ever saw it.
        let mut s = Setup::new();
        let [main, child, _] = family();
        let plain = s.log(0, &main);
        let packed = zstd::encode_all(&std::fs::read(&plain).unwrap()[..], 0).unwrap();
        std::fs::write(plain.with_extension("jsonl.zst"), packed).unwrap();
        std::fs::remove_file(plain).unwrap();
        s.booked_before(60, 1, &child);
        s.scan();
        assert_eq!((s.records(0).len(), s.records(60).len()), (2, 1));
    }

    #[test]
    fn copies_stay_where_nothing_else_holds_the_request() {
        let mut s = Setup::new();
        let [_, child, _] = family();
        s.booked_before(60, 1, &child);
        s.scan();
        assert_eq!(s.records(60).len(), 3);
    }

    #[test]
    fn a_total_the_parents_log_only_restates_is_no_request_of_the_parent() {
        // The parent's log was cut down before any reading: its Request is gone
        // from there and was never booked. The copy is all there is.
        let mut s = Setup::new();
        let [_, child, grandchild] = family();
        s.booked_before(120, 1, &grandchild);
        s.log(60, &rewritten(&[
            child[0].clone(),
            count(60, [400, 200, 45], [0, 0, 0]),
            turn(61),
        ]));
        s.scan();
        assert_eq!((s.records(60).len(), s.records(120).len()), (0, 4));
    }

    #[test]
    fn a_copy_in_the_parents_log_is_no_request_of_the_parent_either() {
        // The first Session is gone and was never booked. The subagent's log has
        // a copy of it, which the scan does not book. The one started from there
        // holds the last Records of it.
        let mut s = Setup::new();
        let [_, child, grandchild] = family();
        s.booked_before(120, 1, &grandchild);
        s.log(60, &child);
        s.scan();
        assert_eq!(s.records(60), [([150, 110, 15], None)]);
        assert_eq!(
            s.records(120),
            [
                ([100, 20, 10], Some(1)),
                ([150, 70, 20], Some(1)),
                ([200, 180, 10], Some(1)),
            ],
        );
    }

    #[test]
    fn a_damaged_log_is_no_reason_to_drop_a_copy() {
        // Everything can be read, then comes a block that is no zstd. The scan
        // books nothing from such a log.
        let mut s = Setup::new();
        let [main, child, _] = family();
        let plain = s.log(0, &main);
        let mut packed = zstd::encode_all(&std::fs::read(&plain).unwrap()[..], 0).unwrap();
        packed.extend(b"damaged");
        std::fs::write(plain.with_extension("jsonl.zst"), packed).unwrap();
        std::fs::remove_file(plain).unwrap();
        s.booked_before(60, 1, &child);
        s.booked_before(60, 2, &rewritten(&child));
        assert!(s.scan().error.is_some());
        assert_eq!((s.records(0).len(), s.records(60).len()), (0, 3), "but booked once each");
    }

    #[test]
    fn copies_are_known_by_the_parents_repaired_records_too() {
        // An older copy of the app books the subagent once more, when its
        // parent's log is gone.
        let mut s = Setup::new();
        let [main, child, _] = family();
        let gone = s.booked_before(0, 1, &main);
        s.booked_before(60, 1, &child);
        s.scan();
        std::fs::remove_file(gone).unwrap();
        s.booked_before(60, 2, &child);
        s.scan();
        assert_eq!((s.records(0).len(), s.records(60).len()), (2, 1));
    }

    #[test]
    fn a_log_that_is_gone_when_its_turn_comes_puts_the_repair_off() {
        // Codex packs a log between the listing and the reading. Without it the
        // repair would know too little, and it is done only once.
        let mut s = Setup::new();
        let path = s.booked_before(0, 1, &[meta(0, None), count(2, [100, 20, 10], [100, 20, 10])]);
        std::fs::remove_file(&path).unwrap();
        assert!(repair(&mut s.conn, &HashSet::from([path.as_path()])).is_err());
        assert!(repair(&mut s.conn, &HashSet::new()).unwrap(), "still there to be repaired");
    }

    #[test]
    fn a_session_whose_log_is_gone_is_merged_by_adding_up() {
        let mut s = Setup::new();
        let lines = [
            meta(0, None),
            turn(1),
            count(2, [100, 20, 10], [100, 20, 10]),
            count(3, [250, 90, 30], [150, 70, 20]),
        ];
        s.booked_before(0, 1, &lines);
        let gone = s.booked_before(0, 2, &rewritten(&lines));
        std::fs::remove_file(gone).unwrap();
        s.scan();
        assert_eq!(s.records(0), [([100, 20, 10], Some(1)), ([150, 70, 20], Some(1))]);
    }

    #[test]
    fn a_sum_that_fits_no_total_is_put_right_by_the_size_of_a_request() {
        // A counter that started over: 0.4.6 took the smaller total for no
        // Request at all, and everything after it adds up too high.
        let mut s = Setup::new();
        let lines = [
            meta(0, None),
            turn(1),
            count(2, [90_000, 0, 700], [90_000, 0, 700]),
            count(3, [80_000, 0, 82], [80_000, 0, 82]),
            count(4, [170_000, 70_000, 100], [90_000, 70_000, 18]),
            count(4, [170_000, 70_000, 100], [0, 0, 0]),
            count(5, [265_000, 155_000, 130], [95_000, 85_000, 30]),
        ];
        s.booked_before(0, 1, &lines);
        s.log(0, &rewritten(&lines));
        s.scan();
        assert_eq!(
            s.records(0),
            [
                ([90_000, 0, 700], Some(1)),
                ([80_000, 0, 82], None),
                ([90_000, 70_000, 18], Some(1)),
                ([95_000, 85_000, 30], Some(1)),
            ],
        );
    }

    #[test]
    fn the_ledger_is_copied_before_the_first_change_and_only_then() {
        let mut s = Setup::new();
        let lines = [meta(0, None), turn(1), count(2, [100, 20, 10], [100, 20, 10])];
        s.booked_before(0, 1, &lines);
        s.booked_before(0, 2, &rewritten(&lines));
        // An attempt that was broken off half-way.
        std::fs::write(s.dir.path().join("t.db.pre-codex-repair.tmp"), "half").unwrap();
        s.scan();

        // The Records in the copy that still go by their position.
        let kept = |s: &Setup| -> i64 {
            Connection::open(s.backup())
                .unwrap()
                .query_row("SELECT COUNT(*) FROM events WHERE dedup_key LIKE 'codex:%'", [], |r| {
                    r.get(0)
                })
                .unwrap()
        };
        assert_eq!((kept(&s), s.records(0).len()), (2, 1));

        // An older copy of the app books by position once more.
        s.booked_before(0, 3, &rewritten(&lines));
        s.scan();
        assert_eq!((kept(&s), s.records(0)), (2, vec![([100, 20, 10], Some(1))]));
    }

    #[test]
    fn the_copy_loses_the_scripts_in_it_and_stays_a_way_back() {
        let mut s = Setup::new();
        let lines = [meta(0, None), turn(1), count(2, [100, 20, 10], [100, 20, 10])];
        s.booked_before(0, 1, &lines);
        s.booked_before(0, 2, &rewritten(&lines));
        let script = ("unknown".into(), "python3".into(), "python3 SECRET()".into(), 10, 1, 0);
        db::add_ctx_exec_rows(&mut s.conn, "claude", "f1", &[script]).unwrap();
        s.scan();
        let secret = |s: &Setup| {
            std::fs::read(s.backup()).unwrap().windows(6).any(|window| window == b"SECRET")
        };
        assert!(secret(&s));

        let mut copy =
            Connection::open_with_flags(s.backup(), OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
        db::forget_commands(&mut copy).unwrap();
        assert!(!secret(&s));
        let records: i64 =
            copy.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0)).unwrap();
        assert_eq!(records, 2, "both, as before the repair");
        // To go back, the reader renames this one file.
        assert!(!Path::new(&format!("{}-wal", s.backup().display())).exists());
    }

    #[test]
    fn without_a_copy_nothing_is_changed_and_nothing_is_booked() {
        let mut s = Setup::new();
        let mut lines = vec![meta(0, None), turn(1), count(2, [100, 20, 10], [100, 20, 10])];
        s.booked_before(0, 1, &lines);
        s.booked_before(0, 2, &rewritten(&lines));
        lines.push(count(3, [250, 90, 30], [150, 70, 20]));
        s.log(0, &rewritten(&lines));
        // Nothing can be written where a folder stands.
        let in_the_way = s.dir.path().join("t.db.pre-codex-repair.tmp");
        std::fs::create_dir(&in_the_way).unwrap();

        let refused = s.scan();
        assert!(refused.error.is_some());
        assert_eq!((refused.events_inserted, s.records(0).len()), (0, 2));
        // Every scan tries again, so it must not read all the logs for nothing.
        let not_there = HashSet::from([Path::new("not there.jsonl")]);
        let error = repair(&mut s.conn, &not_there).unwrap_err().to_string();
        assert!(error.contains("no copy of the Ledger"), "{error}");

        std::fs::remove_dir(in_the_way).unwrap();
        assert_eq!(s.scan().error, None);
        assert_eq!(s.records(0), [([100, 20, 10], Some(1)), ([150, 70, 20], None)]);
    }

    #[test]
    fn while_another_copy_of_the_app_writes_the_ledger_is_not_copied() {
        let mut s = Setup::new();
        s.booked_before(0, 1, &[meta(0, None), count(2, [100, 20, 10], [100, 20, 10])]);
        let other = Connection::open(s.dir.path().join("t.db")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        s.conn.busy_timeout(std::time::Duration::ZERO).unwrap();
        assert!(s.scan().error.is_some());
        assert!(!s.backup().exists());
    }

    #[test]
    fn a_day_frozen_at_the_flex_rate_gets_the_list_price() {
        let mut s = Setup::new();
        s.booked_before(0, 1, &[meta(0, None), count(2, [100, 20, 10], [100, 20, 10])]);
        let flex = [1e-7, 6e-7, 1e-8, 1.25e-7, 1.25e-7];
        let standard = flex.map(|rate: f64| 2.0 * rate);
        for (day, rates) in [("2026-08-17", flex), ("2026-08-18", standard)] {
            s.conn
                .execute(
                    "INSERT INTO model_price_history VALUES \
                     ('codex-auto-review', ?1, 1, ?2, ?3, ?4, ?5, ?6)",
                    params![day, rates[0], rates[1], rates[2], rates[3], rates[4]],
                )
                .unwrap();
        }
        let frozen = |s: &Setup| -> Vec<[f64; 5]> {
            s.conn
                .prepare(
                    "SELECT input_per_tok, output_per_tok, cache_read_per_tok, \
                            cache_write_5m_per_tok, cache_write_1h_per_tok \
                     FROM model_price_history ORDER BY day",
                )
                .unwrap()
                .query_map([], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?]))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        s.scan();
        assert_eq!(frozen(&s), [standard, standard]);
    }

    #[test]
    fn a_ledger_with_nothing_to_repair_is_left_alone() {
        let mut s = Setup::new();
        s.log(0, &[meta(0, None), turn(1), count(2, [100, 20, 10], [100, 20, 10])]);
        s.scan();
        s.scan();
        assert_eq!(s.records(0).len(), 1);
        assert!(!s.backup().exists());
        // Nor does it cost a look at the logs on every scan.
        let not_there = HashSet::from([Path::new("not there.jsonl")]);
        assert!(!repair(&mut s.conn, &not_there).unwrap());
    }
}
