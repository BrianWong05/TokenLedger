# The Ledger persists names, paths, and bounded signatures — never content

TokenLedger reads logs that contain the user's prompts, the model's responses,
thinking, images, tool arguments, and tool-result bodies. It reads all of that
to do its job: context attribution sizes each category by its bytes. The
question this decision settles is what may survive the scan into the Ledger.

The rule: **content is read transiently and never persisted.** What may persist
is limited to counts (tokens, calls, byte-derived estimates), identifiers
(Session, Model, dedup keys), filesystem paths the user already knows
(`events.project`, `events.source_file`), the *names* of things invoked
(`ctx_tools.name`, `ctx_resources.name` — tool, MCP server, skill, subagent),
and **bounded signatures** as defined below. Message text, tool-result bodies,
image data, and thinking never reach a table in any form, whole or excerpted.

A **bounded signature** is a derived string whose length and shape are fixed by
the classifier, not by the input: it cannot grow with the content it describes.
The one instance today is the Bash drill-down's `ctx_exec.cmd`, which
`exec_class::exec_cmd` reduces to exactly two words — the executable's basename
plus the first non-flag, non-assignment argument (`git commit`, `npm install`,
`cat /Users/you/clients/acme/prod.env`).

## Considered options

**The full command.** Maximum drill-down value and the obvious implementation.
Rejected: a shell command is user content — it carries paths, URLs, hostnames,
inline heredocs, and occasionally a secret passed as an argument. Persisting it
is persisting content by another name.

**The executable alone.** Perfectly safe and nearly useless: "you ran `git` 400
times" answers no question a user has, and collapses the distinction between
`git status` and `git push` that makes the facet worth showing.

**Two words.** The midpoint, chosen deliberately. It preserves the
subcommand-level distinction that carries the analytical value while bounding
what can leak to a single argument.

## Consequences

The second word is the exposure, and it is a real one: a first argument is
frequently a path, and a path is frequently descriptive (`cat
~/clients/acme/prod.env`). This is accepted, disclosed in the README's privacy
section rather than buried, and bounded by the fact that `ctx_exec` is
scan-state-derived — clearing scan state and rescanning rebuilds it, so a user
who objects has a remedy that does not cost them their Ledger.

Any new facet or drill-down is bound by this rule. Persisting an MCP call's
arguments, a fetched URL, a file's contents, or a prompt excerpt re-litigates
this decision and needs its own ADR — the test is whether the stored string's
size is fixed by the classifier or by the user's data. Adding a Source needs no
new machinery: emit counts, identifiers, paths, and names.

## Amendment (2026-12-26)

0.4.7 and earlier did not bound the signature. A quoted script is one word to a
shell, so `python3 -c "…"` stored all of it. An assignment in front of the program was
kept as the first word, so `API_KEY=… npm test` stored the key. And the word splitter
knows quotes but nothing else of the shell, so that part of an assigned value or of a
`$(…)` could be taken for the program or its argument. Now the words themselves are
bounded:

- A word is kept only if it is plain: ASCII letters, digits and `._-/~@+` (and the
  colon of `C:/`), at most 32 characters, or 200 in a path.
- Reading stops at a word that has other shell syntax in it, because nobody can tell
  which words after it are still the command's own.
- An assignment is never a word of a signature.
- `echo`, `printf`, `grep`, `egrep`, `fgrep`, `rg`, `sed`, `awk`, `perl`, `jq`, `curl`
  and `wget` stand alone. What they are given first is text, a pattern, a script or a
  web address. So does `export`, after which the old signatures hold words of a value.
- Without a plain program the signature is `unknown`.

The exposure that stays is one plain word. It can be the value of a flag: `mysql
--password hunter2` is stored as `mysql hunter2`.

Every start puts the stored signatures under the same rule, because an older version
of the app may have run in between. They are rewritten in place: the remedy named
under Consequences does not hold, as the app offers no way to clear scan state, and a
rescan cannot rebuild the rows of a log that is gone. Where an old signature shows
that its program may be part of a value, it becomes `unknown`. Where nothing shows
that a word was content, that one plain word stays: `key=ab/cd && ls` left `cd`, and
`python3 -<<EOF` the first word of the script. SQLite leaves the text of a removed
row in the file, so after a change the file is rebuilt (`VACUUM`), and so is the copy
that 0.4.7 left beside it (ADR-0028).
