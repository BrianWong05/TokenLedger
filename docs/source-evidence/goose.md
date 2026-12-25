# Goose Source evidence

Status as of 2026-12-24: the Goose adapter and synthetic validation are
implemented, and the adapter reads the stores that Goose's own macOS builds
write. The official 1.41.0 and 1.64.0 ran in a virtual machine against a local
stand-in model that reports known token counts: 1.41.0 wrote schema version 14,
1.64.0 upgraded the same file to version 18, and the validation below passed
with exactly the tokens the stand-in had reported (4 Records, 5,080 tokens).

The genuine private-Artifact gate remains pending because no Goose
`sessions.db` or legacy session `.jsonl` file from everyday use was available.
This file deliberately does not claim a private-artifact pass.

## Upstream corroboration

The supported shapes are the current and pre-1.10 storage of
[Goose](https://github.com/block/goose), Block's local coding agent (the
repository has since moved to `aaif-goose/goose`):

- The modern storage is a SQLite `sessions.db` (schema versions 15 to 18) whose
  `usage_ledger` rows carry per-request timestamps and per-row Model values.
  Goose writes inclusive input tokens, so the adapter removes its cache
  buckets from Input to store exclusive categories. Versions 16 to 18 only add
  an index on `messages`, three columns on `sessions` and a table of tags.
- Version 14 has no `usage_ledger`, only totals per Session. They are booked as
  the first Scan finds them, and what the Session uses after that is missing until
  a newer Goose continues it. That Goose first moves the totals into a
  `usage_ledger` row of their own, marked `cost_source = 'carried_forward'`, which
  supersedes the Session's aggregate Record, so they are not booked twice.
  TokenLedger 0.4.5 did book them twice (6,338 tokens for 4,228 with the official
  1.41.0 and 1.44.0). The next Scan puts such a Ledger right, unless the Session
  has since been deleted in Goose or one of the agents below took part in it.
  Versions before 14 lack the cache counters and are refused until Goose itself
  upgrades the file.
- Goose 1.42 to 1.47 write a Request through Ollama twice when the model puts its
  tool call in its text, as qwen3-coder does: two equal `usage_ledger` rows for one
  reply. The official 1.44.0 did so in the same virtual machine. Two equal rows
  within a second are therefore booked once. Longer runs are not a repeat: Goose asks
  again when an answer comes back empty and writes a row each time. What TokenLedger
  0.4.5 booked twice stays in the Ledger. The totals of version 14 already contain
  such a Request twice (10,053 tokens for 6,716 with the official 1.41.0), and nothing
  in the store shows it.
- Goose can hand Requests to another coding agent. Claude Code, Codex, Gemini CLI,
  Copilot CLI and pi keep their own log of the same Requests, which their own
  Sources read, so the adapter leaves those Requests out. In the same virtual
  machine one Request through `copilot-acp` was in both stores with the same
  tokens. Requests through Amp or Cursor are booked, because no Source reads those.
  What TokenLedger 0.4.5 booked for these agents under Goose stays in the Ledger,
  so that part can still count twice.
- A Session can change its provider, and a `usage_ledger` row does not say which
  one answered. From version 16 on (Goose 1.46.0) the reply in `messages` does: its
  `metadata_json` names the provider (`$.inference.provider`) and repeats the tokens
  of the Request (`$.usage`), so a row goes by the reply in its Session with the
  same input and output tokens. The adapter reads no text of a message. In the same
  virtual machine a Session with two Requests through `copilot-acp` and then two
  through another provider came to the 4,260 tokens the stand-in reported, two
  Requests from each Source.
- A row without such a reply is left out if an agent is the Session's latest
  provider (`sessions.provider_name`) or wrote any of its replies. So is a row with
  the Model `current` once the Session's provider is not an ACP agent: Goose calls an
  ACP agent's model that until the user picks one. Before version 16 the latest
  provider and that Model are all there is to go by, and for a Session with totals
  only the latest provider.
- The legacy storage is session `.jsonl` records written before 1.10; they
  expose only a session aggregate and are read from their first line only.
- Platform roots mirror Goose's data directory: `~/.local/share/goose/sessions`
  on macOS and Linux, `%APPDATA%\Block\goose\data\sessions` on Windows, with
  `$GOOSE_PATH_ROOT/data/sessions` as the documented override. The adapter also
  looks in `~/Library/Application Support/Block/goose/data/sessions` on macOS. It
  does not follow `$XDG_DATA_HOME`, which Goose does.

## Private validation

Run the ignored validation only against a locally selected genuine artifact:

```sh
TOKENLEDGER_VALIDATION_SOURCE=goose \
TOKENLEDGER_VALIDATION_ARTIFACT=/private/path/to/sessions.db \
cargo test --manifest-path src-tauri/Cargo.toml source_artifact_validation -- --ignored --nocapture
```

The report emits aggregate counts, a schema fingerprint, and pass/fail only.
It does not print the artifact path or content, and no real artifact belongs in
the repository.

## Synthetic coverage

The committed tests cover `usage_ledger` schema-version handling, inclusive
input normalization across cache buckets, per-row Model and timestamp parsing,
legacy session-aggregate records with a null Model, carried-forward totals,
Requests left to another agent, rows written twice, a store that Goose writes to
during the Scan, malformed and unsupported files, privacy-marker absence from the
Ledger, platform roots, first-scan backfill, unchanged rescans, disappearance,
source isolation, and cross-Source partition invariants.

## Fidelity limitations

Modern `usage_ledger` rows become one Usage Record each, except those left to an
agent's own log and the second of two equal ones. Legacy `.jsonl` session records
expose only a session aggregate, so they become one Usage Record at the session
timestamp with a null Model. A carried-forward row has no Model either, and its own
timestamp is the time of the move, so one that opens its Session is booked at the
start of the Session; a later one keeps its own time. Goose's cache-write bucket has
no TTL, so it is booked as the 5-minute Cache write category; Goose's logged Cost is
ignored and repriced from TokenLedger's rates.

Some Requests have no reply to go by: a compaction, an empty answer, one whose reply
was deleted (`/clear`, an edited prompt, a recipe's retry), and most from before
1.46.0. That matters in a Session that switched between an agent and another provider:

- The other provider's are missing here while the Session still shows the agent,
  unless they were booked before the agent came in or the reply went.
- The agent's are booked here too, and so count twice, once the Session is on another
  provider, no reply in it names the agent any more and their Model is not `current`.
  The user need not have picked a model for that: Goose's own names for `claude-code`,
  `codex` and `gemini-cli` are different ones, its guide sets `claude-acp` to
  `default`, and totals have no Model.
- Amp's with the Model `current` cannot be told from another ACP agent's. They are
  left out once the Session's provider is not an ACP agent, and after a switch to Amp
  the other agent's are booked once no reply names that agent.

Other known gaps:

- A Request left to an agent's log is counted only if that log was scanned before the
  agent deleted it, which Claude Code does after 30 days by default.
- A Session imported into Goose from Claude Code, pi or a Goose export brings its
  totals along. They are booked as Goose usage on the day of the import, a second time
  if this computer's logs already had them.
- Goose writes no usage row for the Requests it sends on the side, such as naming a
  Session, so they are missing here as in Goose's own totals.
- Two Requests in a row with equal tokens look like one written twice when Goose
  writes their rows within a second, so one of them is missing: two empty answers, or
  a recipe's retry with an answer of the same length.
