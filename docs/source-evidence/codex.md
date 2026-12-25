# Codex Source evidence

Status as of 2026-12-25: a Request is named by its running total, compressed and
archived rollouts are read, and Records of earlier versions are repaired; see
[Logs that Codex changes afterwards](#logs-that-codex-changes-afterwards).

Status as of 2026-08-13: Codex rollout parsing was already supported. Issue
[#131](https://github.com/BrianWong05/TokenLedger/issues/131) verified a genuine
relocated Codex home and that change expanded discovery without changing the
parser, Ledger schema, or Source-native Usage Record identities.

## Upstream corroboration

The supported Artifact is produced by
[OpenAI Codex](https://github.com/openai/codex):

- Codex's [`find_codex_home`](https://github.com/openai/codex/blob/eb752e43d9b7bd7dc5965ea20642bcf7f1a492d8/codex-rs/utils/home-dir/src/lib.rs)
  resolves non-empty `$CODEX_HOME`, otherwise falling back to `~/.codex`.
- The production
  [`RolloutRecorder`](https://github.com/openai/codex/blob/eb752e43d9b7bd7dc5965ea20642bcf7f1a492d8/codex-rs/rollout/src/recorder.rs)
  constructs new rollout paths beneath
  `<codex_home>/sessions/YYYY/MM/DD/rollout-*.jsonl` and writes JSONL records.

TokenLedger applies an additive discovery policy: it scans
`~/.codex/sessions` first, then a visible nonblank `$CODEX_HOME/sessions`, then
the `archived_sessions` beside each, where Codex keeps the rollouts of archived
Sessions.
This preserves the established default-root `source_file` when both roots
refer to the same physical rollout.

## Private validation

The maintainer-side report in issue #131 compared two genuine Codex homes:
the relocated home contained 207 rollout files and the default home 177. Of
those, 175 were shared hard links with the same device, inode, and basename;
the relocated home contributed 32 unique rollouts and the default home two.
No private path or rollout content is committed.

Post-change validation against a genuine Codex Artifact passed on 2026-08-13:
25,375 Usage Records and Requests, 2,879,405,101 total tokens, an unchanged
second Scan, no Records from another Source, and schema fingerprint
`sha256:5b43ce9fd8884a840522603dcbc82543a8cde481bd0b5c3067acfa11e2107459`.
These counts still contain the copies described below.
The existing Ledger held 1,739 Codex Limit Readings across two windows (810
weekly and 929 five-hour); the synthetic two-root validation keeps the one
default-root Reading and accepts none from the relocated root.

## Logs that Codex changes afterwards

Checked on 2026-12-25 against 743 rollouts in the default home, 7 archived ones
and 430 older ones that another tool had kept as they were. A rollout is not
append-only:

- In September 2026 Codex rewrote existing rollouts in place and added an
  `ordinal` to every line, so every line moved.
- It cut the rollouts of subagents down to their end. The first
  `total_token_usage` left holds everything before the cut, and every line
  carries the time the rollout began.
- Since then a fork made by the user, or a thread taken back to an earlier turn,
  goes on from the other rollout (`history_base`) without a copy. Its first total
  holds that one's in all but two rollouts, both of 0.151.
- A rollout idle for seven days is compressed to `.jsonl.zst` and the plain file
  removed. Resuming the Session unpacks it again. While both exist, Codex uses the
  plain one, and so does TokenLedger. Files Codex has not finished yet have
  another ending and are not read.
- The rollout of a subagent or of an older fork may open with a copy of its
  parent's, `turn_context` lines included.

Of more than 69,000 `token_count` lines, each either brings the total forward by
exactly its `last_token_usage`, repeats the total of the line before it, opens a
rollout that was cut down or goes on from another, or (twice) starts the counter
over. No total occurs for two Requests of one Session, and no two Requests of a
rollout use the same. That is what
[ADR-0028](../adr/0028-a-codex-request-is-known-by-its-running-total.md) rests on.

More cases are known from Codex's public source (0.119.0 to 0.180.0) and not from
these rollouts:

- Since 0.163 a response that breaks off is added to the total only. Since 0.168
  so is a denial that an automatic approval review asks the model for once more.
- A rewrite leaves out the turns that were taken back while the total keeps them.
- A rollout that goes on from another takes over its last figure with the total,
  and writes both down again when the first response is interrupted or refused.
  Since 0.153 every finished response has a `token_usage_record` line before its
  total, in these rollouts too.
- From 0.119 to 0.128 a subagent could be given only the last turns of its parent.
  Its rollout then opens with a total that holds the parent's whole past, and
  nothing but `source.subagent.thread_spawn` names the parent.

Validation of the change, always on copies of the Ledger:

- The default home and its archive read into an empty Ledger give 28,052 Requests,
  the same as a separate reading of the rollouts outside TokenLedger, Request by
  Request.
- Repairing the Ledger turned 67,831 Records into 28,703. None of the 28,052 is
  missing or has another size. Of the other 651, one is a copy (see below) and 650
  are Requests that are in none of these rollouts any more. Records of other
  Sources are unchanged.
- Version 0.4.6 reading the older rollouts, today's, or first one and then the
  other, followed by this version, ends at exactly the Requests of those rollouts.

## Synthetic coverage

The committed tests cover default-first root resolution, blank and equivalent
overrides, a configured top-level symlink, overlapping hard-linked rollouts,
first-scan backfill, unchanged rescans, malformed-line isolation, disappearance
of the configured root, durable Usage and Context totals, and suppression of
Limit Readings from non-default roots. They also cover rollouts that were
rewritten, cut down, compressed, archived or damaged, copies of a parent's
Requests, and the repair of an earlier Ledger with the backup it makes.

## Fidelity limitations

Codex leaves the Requests that compact a Session out of its running total where
the provider does the compacting, as OpenAI does, so they are not booked: 0.8% of
the tokens since 20 September 2026. Since 0.153 its `token_usage_record` lines
hold them, but nothing is booked from those. An automatic approval review that
runs beside another one keeps no rollout of its own. Its usage stands only in an
event of the Session it reviews (`raw_response_completed` with `guardian`), moves
no running total and is not booked. Nor is what a subagent, a fork or a thread
taken back used before the first response it finished, where its rollout does not
tell that from the past it goes on from: a first turn that was taken back, a
denial that was asked for again or, with no copy before it, a response that broke
off.

What Codex cut away before TokenLedger first read the rollout is gone as well. A
Ledger that starts today on the maintainer's machine misses 572 Requests for that
reason, 2.4% of the tokens. Where several Requests were taken back together and
TokenLedger had read only some of them before the rewrite, or finds them in
another Codex home, those can count twice.

When an older Ledger is repaired, a subagent's copy of its parent's Requests stays
counted where neither the parent's rollout nor its Records hold them any more, or
where the subagent's own rollout is gone, which alone names the parent. The rare
copy of a sibling's Request instead of a parent's stays too (one line in 22,416).
A fork that goes on from another rollout keeps the whole past where 0.4.6 booked
it as one Request and the fork's rollout is gone.

Forks written before Codex 0.100 give their turns no id, and before 0.88 they name
no parent. The copies in them stay counted, as they were in 0.4.6.

Environment discovery only works when the TokenLedger process can see
`CODEX_HOME`; desktop launches often do not inherit shell-only variables. On
macOS, set it for GUI launches with `launchctl setenv CODEX_HOME /path/to/home`
before starting TokenLedger, or declare it in a LaunchAgent's
`EnvironmentVariables` dictionary.
Relocated roots contribute Usage and Context, but not Limit Readings, until a
separate account-to-limits policy is agreed.

On Windows, stable Rust does not yet expose volume/file-index metadata without
the nightly-only `windows_by_handle` feature. Equivalent and symlinked paths
are still collapsed by canonical path, but differently named hard links are a
documented platform limitation until that API stabilises.
