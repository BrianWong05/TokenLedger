# A Codex Request is known by its running total

A Codex log gives a Request no identity that every log has, so its Usage Record
was named after the byte position of its line. That holds for a log that only
ever grows, and Codex's do not. In September 2026 it rewrote them in place with
one more field on every line, cut the logs of subagents down to their end, and
began to compress a log left idle for a week. Every line that moved was a new
name, and every Request behind it was booked again. On the maintainer's machine
the Ledger showed almost three times the tokens Codex had used.

A Request is now named by its Session and the running total it brought that
Session to: `codex-total:<session>:<input>/<cached>/<output>`. Codex writes the
total on the line of the Request itself, moves it with nearly every Request (the
[evidence page](../source-evidence/codex.md#fidelity-limitations) names the
others), and copies it along unchanged whatever else it does to the log, which
makes it the stable Source-native identity ADR-0014 asks for. The `response_id`
in the `token_usage_record` lines of newer builds would be a plainer name, but the
older logs and the Records already booked have none, and one Request would go by
two names.

What a Request used is Codex's own figure for it, written beside the total. The
step between two totals is nearly always the same, but a counter can start over,
and the first total of a log can hold a past that is not in it: that of a log cut
down, or of the earlier log that a fork or a thread taken back goes on from since
September 2026. The step still has two uses:

- A response that breaks off moves the total alone since Codex 0.163. The figure
  beside it is that of the Request before, or zero, and the step says what was
  used.
- Where the total took more than the figure says, the rest has no line of its own:
  a turn taken back, which Codex leaves out when it rewrites the log, or a
  response it sampled again. The rest is booked under the total it brought the
  Session to, the name it already has if its line was read before.

At the head of a log neither holds, unless the log names no other and so begins
with nothing used. Elsewhere the step may be a past that was cut away or is the
parent's, and so may the rest directly behind a copy. Even the figure at the head
can be the parent's: a log that goes on from another takes over its total and its
figure, and Codex writes both down again if the first response does not finish.
Since 0.153 a `token_usage_record` of its size stands before the total of one that
does, and a first total without it is no Request.

**A copy is not a Request.** The log of a subagent or of an older fork may open
with the history it was started from. That copy brings its `turn_context` lines
along, so it ends not at the first one but at the first turn younger than the
log's own thread, which the UUIDv7 ids of both tell. Before Codex 0.100 a turn had
no id, and before 0.88 a fork named no parent. Copies that old stay counted, as
they always were.

**The first reading stands.** A later one can only know less: what was cut away
is gone, and the lines left over carry the time their log began. So a re-scan
never touches a Codex Record that is there, not even to backfill a column added
later.

## Repairing the Ledgers that exist

Emptying the Ledger and reading the logs again was rejected. On the maintainer's
machine 650 Requests are in none of the logs TokenLedger reads. Instead, a scan
that finds Records under the old names gives each the name its Request goes by
now. It happens only once, so it asks the archived logs too, and every log that
the old Records name, also where this launch would not look:

1. The total is read from the Record's own line where that is still in place, and
   otherwise added up from the Records before it. Where one of those is missing,
   the size of the Request finds it, as no two Requests of a log use the same.
2. Where two Records come to one name they are one Request, and the one that was
   booked first stays.
3. A Record goes when its own line says that the Request used something else.
   That is the whole past of a log cut down, or of the one a fork goes on from,
   booked as one Request. The scan then books what the line says; from a damaged
   log it books nothing until the log is whole again.
4. A Record goes as a copy only when the Session it was copied from has the
   Request: in the Ledger, or among those this same scan is about to book.

These Records go without finer ones in their place, which the Ledger otherwise
rules out. What decides is still what the Source says: the names come from Codex's
own totals, and a Record nothing can be said about stays.

The same scan corrects the days on which 0.4.6 and earlier froze the Flex rate for
`codex-auto-review` (ADR-0021): they get the List Price, which is twice that.

The repair is one transaction. Before its first change the whole Ledger is copied
to `tokenledger.db.pre-codex-repair.bak` beside it. Where that fails nothing is
changed and Codex is not scanned, because every Request would be booked a third
time under its new name. The app neither overwrites the copy nor deletes it; it only
takes out of it what the Ledger may not hold either (ADR-0011).
Records that an older version of the app books afterwards are repaired by the
next scan in the same way.
