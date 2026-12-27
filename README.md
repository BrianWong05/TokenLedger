# TokenLedger

A desktop app (Tauri v2) for macOS, Windows, and Linux that tracks token usage
and estimated cost across the AI coding agents and assistants on your machine —
**Claude Code**, **Codex CLI**, **GitHub Copilot**, **Gemini CLI**, **Hermes**,
**Grok Build**, **Google Antigravity**, **Goose**, **OpenCode**, **Cline**,
**Kilo**, **Zed**, **pi**, **Oh My Pi**, **WorkBuddy**, **CodeBuddy**, and
**Qoder** — by parsing each tool's local logs into a normalized SQLite ledger.

**Status: 0.4.8.** Driven daily on macOS. Windows and Linux build and pass the
full test suite in CI (run on demand), but have had no real-world use yet —
expect rough edges there, and please report them.

![TokenLedger's Overview](docs/screenshot.png)

## What it does

- **Zero-effort tracking** — reads local logs automatically, no manual entry
  and no API keys. Scans on launch and on a configurable timer (off / 10s /
  30s / 60s / 5m, default 30s, or any whole number of seconds from 5s to 24h).
  Off stops only this window's own re-reads — background capture carries on,
  and Rescan still works.
- **Per-request token detail** — input, output, cache write (5m / 1h TTL
  split), and cache read, normalized so the four categories are mutually
  exclusive across every source.
- **Where the context went** — not just how many tokens, but what they were:
  messages, system prompt, and reasoning, with tool calls, subagents, MCP
  servers, and skills broken out beneath them, down to which tools and which
  Bash commands. Reported for Claude Code, Codex, Grok Build, pi, Oh My Pi,
  and Qoder; the sub-figures are size estimates, labeled as such, while the
  headline splits are exact.
- **Estimated cost** from public API list prices (LiteLLM and OpenRouter),
  with a bundled offline snapshot and user-editable per-model
  price overrides for self-hosted models (entered as `$ / 1M tokens`).
- **Durable history** — the SQLite database is a permanent ledger. It
  outlives the source logs (Claude Code prunes transcripts after ~30 days by
  default), so once ingested, history is retained even after the originals
  are gone.
- **Always at hand** — a Menu Bar Extra carries today's tokens and cost beside
  its icon, with the detail one click away. Closing the window leaves
  TokenLedger running so it keeps capturing.

Cost is labeled *at API list prices — not billed*: every source here is
subscription, free-tier, or self-hosted, so the number is an estimate, not
an invoice.

## In the app

| Tab | What's on it |
|---|---|
| **Overview** | Everything above, over a date window and source selection you choose — plus **Export** (the whole selected window written to one sectioned CSV), **Trend** (enlarges into its own window, bucket size, and per-bucket CSV export), **Activity** (a 12-month heatmap that enlarges into a rotatable 3D landscape), and **Profile** (the window's models ranked across every source, top five with the rest one click away). Activity deliberately ignores the date window and source selection; Profile follows the window but never the source selection. |
| **Limits** | Vendor usage windows as percentages used or left, with reset times. Live checks for Claude, Codex, Copilot, Grok, and Antigravity are off until you enable them, reuse each tool's saved sign-in, and run when you open or refresh this tab or the Menu Bar Extra panel; a button under the cards turns them off again. Claude's card can also fill without one — see [Claude Limits without a live check](#claude-limits-without-a-live-check). |
| **Pricing** | Every model seen in the ledger with its resolved list price, the catalog it came from, and any override you've set |
| **Settings** | Theme (system / light / dark), language (English / 繁體中文), display currency at a fixed exchange rate, launch at login, window and Menu Bar Extra scan intervals, panel limit-card visibility/order and collapsed meters, daily update checks with in-app or OS notices plus download/restart controls, and **Custom range presets** — up to four of your own beside the four that ship, each a rolling *last N days* or a completed calendar period. Add one, reorder them by dragging (or with the arrows), retype a rolling one's day count, remove any; each row shows the dates it currently resolves to, and the picker lists them in the order you put them in. |

## Menu Bar Extra

Choose today, yesterday, or the trailing 30 days. The panel shows tokens, cost,
change from the previous period, source and model breakdowns, tokens or cost per
bucket as columns or a line, cache hit, and requests. Controls on the
peak-caption row switch the measure and the drawing; both choices are
remembered. Vendor limit cards show
remaining windows and reset times; Settings controls which cards and collapsed
meters appear, and the order they stack.

| ![TokenLedger's Menu Bar Extra with Cost per bucket as a line](docs/menu-bar-extra-line.png) | ![TokenLedger's Menu Bar Extra with Cost per bucket as columns](docs/menu-bar-extra.png) |
| --- | --- |

## Install

Grab the build for your platform from
[Releases](https://github.com/BrianWong05/TokenLedger/releases/latest). Whichever
one you take, it offers you each later version itself: press **Update** to install it.

| Platform | Download | Before it runs |
|---|---|---|
| macOS (Apple Silicon) | `.dmg` | Not notarized yet: macOS says "Apple could not verify…" → **Done**, then **System Settings → Privacy & Security → Open Anyway** (macOS 14 and earlier: right-click the app → **Open → Open**) |
| Windows | `-setup.exe` | Not code-signed yet: SmartScreen says "Windows protected your PC" → **More info → Run anyway** |
| Linux | `.AppImage` | `chmod +x`, and the system tray needs `libayatana-appindicator3-1` (plus the AppIndicator extension on stock GNOME) |

Two things worth knowing before you install:

- **WSL is not scanned.** The Windows build reads the logs under your Windows
  home. Coding tools run inside WSL write to the Linux home instead, so a
  WSL-only setup shows an empty ledger.
- **The Menu Bar Extra is how you get back to the app.** Closing the window
  leaves TokenLedger running so it keeps capturing (on macOS the Dock icon
  reopens it too); on a Linux desktop with no system tray at all, that resident
  presence has nowhere to live.

## Claude Limits without a live check

Claude's live check presents the sign-in the `claude` CLI stores, which the
Claude desktop app never writes. Two more channels fill the Claude card with no
opt-in, no credential, and no network request:

- **The Claude desktop app's own history (macOS).** The desktop app logs each
  usage poll to `~/Library/Application Support/Claude/plan-usage-history.json`,
  and the ordinary scan reads it. The file carries percentages but no reset
  times, so a figure TokenLedger can't place in a window it already knows shows
  its reset as unknown. These figures are drawn but don't feed the token
  estimate: the file can't prove which account it belongs to
  ([ADR-0027](docs/adr/0027-claude-limits-may-be-read-from-the-desktop-apps-usage-history.md)).
- **The statusline tap.** On every render, Claude Code hands your status line
  its own view of the rate limits. `claude-statusline-tap` ships inside the app;
  put it in front of your statusline command in `~/.claude/settings.json` and it
  saves that snapshot for TokenLedger, then passes the input through untouched:

  ```json
  "statusLine": {
    "type": "command",
    "command": "/Applications/TokenLedger.app/Contents/MacOS/claude-statusline-tap bunx -y ccstatusline@latest"
  }
  ```

  Everything after the tap's path is the statusline you already use (here,
  ccstatusline); with nothing after it, the status line stays blank. On Windows
  the tap sits beside `TokenLedger.exe` in its install folder. It fires only
  when a terminal `claude` session draws a status line, so desktop-app sessions
  never trigger it. Its first run keeps one copy of the full status document as
  `~/.claude/claude-statusline-tap-payload.json`, for diagnosing the vendor's
  window set; delete it any time.

## Privacy

TokenLedger reads your prompts, the models' responses, thinking, images, tool
arguments, and tool-result bodies — it has to, because sizing them is how the
context breakdown works. **Apart from what is listed below, none of that content
is written to the database.** It is measured and discarded.

What the database does hold:

- token counts, request counts, and byte-derived size estimates
- model names, session and request identifiers, and dates and times
- paths you already know: the working directory a request or session came from,
  the log files that were read, and the `MEMORY.md` memory files Claude Code read
- the *names* of tools, MCP servers, skills, and subagents invoked
- for Hermes, the provider's name and full web address, with a key if it holds one
- for a WorkBuddy session that has no log, its title, which can say what you
  worked on
- the history of your limits: percentages, reset times, your plan and, for Claude
  Code and Codex, the identifier of your account — not an email address, and never
  a sign-in
- your settings, the prices you set, and the public price lists
- for Claude Code's Bash drill-down only, a command signature of at most two
  words — the executable, plus its first non-flag argument if that is a plain
  name or path. `git commit`, `npm install`, and yes,
  `cat ~/clients/acme/prod.env`. Scripts, sentences, `https://` addresses and
  values assigned to variables are left out, and so is whatever `echo`, `grep`,
  `sed`, `curl` and a few others are given. That second word is a real exposure
  and it is deliberate — after a flag it can even be a password; see
  [ADR-0011](docs/adr/0011-the-ledger-persists-names-never-content.md) for the
  trade-off and its bounds.

Files beside the database repeat some of this: the folder `limits` holds your plan
and account identifier, `openrouter_publishers.json` the models you have used, and
`tokenledger.db.pre-codex-repair.bak`, if it is there, a whole earlier copy. The app's
web storage, also on your computer, keeps your view choices, whether live limit checks
are on and, for each tool, when the last one ran and what error it gave. **Decrypt** on
the Overview writes a file beside each of Antigravity's encrypted sessions, with its
identifiers, project folder, model names, times and token counts.

Your logs never leave the machine, and neither do your prompts, paths, token
counts, or costs. The names of the models you have used do: to price them, the app
asks OpenRouter about each one that is on OpenRouter's own list, about once a day,
and no setting turns that off. A name that is not on the list is never sent.
Otherwise the app itself only fetches public files that are the same for everybody:
LiteLLM's price list (`raw.githubusercontent.com`), OpenRouter's model list
(`openrouter.ai`), and the release manifest (`github.com`), plus the new version
once you press **Update**. None of these requests carries a sign-in or an ID, but
each server sees your IP address.

One optional feature reaches further and asks first: enabling **live
limit checks** on the Limits tab runs a separate companion process that presents
the sign-in each tool already stores to its own vendor — Claude Code's to
`api.anthropic.com`, Codex's to `chatgpt.com`, Copilot's (or the GitHub CLI's, or a
GitHub token in your environment) to `api.github.com`, Grok's to
`cli-chat-proxy.grok.com` (and, to renew an expired one, to `auth.x.ai`),
Antigravity's to Google — read-only, only when you open or refresh that tab or the
Menu Bar Extra panel, never on a timer, to ask how much of each rolling window you
have used. Once you turn them off again on the same tab, no new check starts; one
already running finishes. Until you enable them, no credential is read and no
authenticated request exists, and **no companion ever writes your sign-in files.**
Most present a
still-valid token untouched. Two may need a fresh one first: Antigravity's Google
sign-in works on hourly passes, so the companion mints one the way Antigravity
itself does — used once, never stored, your saved sign-in unaltered; and Grok's
short-lived token may be refreshed too, which — because xAI rotates refresh
tokens — can leave the Grok CLI needing `grok login` again, the one cost of
asking Grok live, accepted deliberately
([ADR-0019](docs/adr/0019-live-limits-are-fetched-by-a-companion-never-the-app.md),
[ADR-0020](docs/adr/0020-a-companion-may-exchange-a-google-refresh-token.md)).

## Data sources

| Tool | What it is | Logs read |
|---|---|---|
| [Claude Code](https://claude.com/claude-code) | Anthropic's CLI coding agent | `~/.claude/projects/**/*.jsonl`, plus on macOS the Claude desktop app's `~/Library/Application Support/Claude/plan-usage-history.json` for Limits |
| [Codex CLI](https://github.com/openai/codex) | OpenAI's CLI coding agent | `~/.codex/sessions/**/rollout-*.jsonl` and `.jsonl.zst`, the same in `~/.codex/archived_sessions`, and both under `$CODEX_HOME` when visible |
| GitHub Copilot | GitHub's AI coding assistant | `~/.copilot/session-store.db`, or `$COPILOT_HOME/session-store.db` when configured |
| [Gemini CLI](https://github.com/google-gemini/gemini-cli) | Google's CLI coding agent | `~/.gemini/tmp/*/chats/session-*.json` |
| [Hermes](https://github.com/NousResearch/hermes-agent) | Nous Research's self-improving agent | `~/.hermes/state.db` (opened read-only) |
| [Grok Build](https://github.com/xai-org/grok-build) | Coding agent harness and TUI | `$GROK_HOME/sessions/**/updates.jsonl` (fallback `~/.grok/sessions/**/updates.jsonl`), plus `$GROK_HOME/logs/unified.jsonl` for the credit-pool Limit |
| [Google Antigravity](https://antigravity.google) | Google's agentic development platform | `~/.gemini/antigravity{,-cli}/conversations/*.db` |
| [Goose](https://github.com/block/goose) | Block's local coding agent | `~/.local/share/goose/sessions/sessions.db` on macOS and Linux; `%APPDATA%\\Block\\goose\\data\\sessions\\sessions.db` on Windows; `$GOOSE_PATH_ROOT/data/sessions` when overridden (legacy `.jsonl` in the platform data directory) |
| [OpenCode](https://github.com/sst/opencode) | OpenCode CLI | `~/.local/share/opencode/opencode.db` (or `$OPENCODE_DB`), `opencode-<channel>.db`, and legacy `~/.local/share/opencode/storage` (or `$OPENCODE_DATA_DIR`) |
| [Cline](https://cline.bot) | IDE and CLI coding agent | VS Code and editor-server task folders; `~/.cline/data/sessions/*.json` or `$CLINE_DATA_DIR/sessions/*.json` |
| [Kilo](https://kilocode.ai) | Kilo Code CLI | `~/Library/Application Support/kilo/kilo.db` on macOS; `~/.local/share/kilo/kilo.db` on Linux; `%LOCALAPPDATA%\\kilo\\kilo.db` on Windows; `$KILO_DB` when overridden |
| [Zed](https://zed.dev) | Zed Editor's hosted agent | `~/Library/Application Support/Zed/threads/threads.db` on macOS; `~/.local/share/zed/threads/threads.db` on Linux; `%LOCALAPPDATA%\\Zed\\threads\\threads.db` on Windows; XDG and Flatpak data-home branches on Linux |
| [pi](https://github.com/earendil-works/pi) | Agent toolkit — unified LLM API, agent loop, TUI, coding agent CLI | `~/.pi/agent/sessions/**/*.jsonl` |
| Oh My Pi | Coding agent | `~/.omp/agent/sessions/**/*.jsonl`, plus `OMP_SESSION_DIR` or `<OMP_AGENT_DIR>/sessions` when configured |
| WorkBuddy | Desktop AI assistant | `~/.workbuddy/projects/**/*.jsonl` |
| CodeBuddy | CLI, IDE, and VS Code plugin coding agent | `~/.codebuddy/projects/**/*.jsonl` |
| Qoder | AI coding IDE and CLI | Qoder/QoderCN application databases, plus `~/.qoder{,-cli,-cn}/projects/**/*.jsonl` |

For the JSONL Sources discovered by the shared recursive walk — Claude Code,
Codex CLI, pi, Oh My Pi, WorkBuddy, CodeBuddy, Qoder — a configured root may
itself be a symlink and JSONL file symlinks inside it are read, but directory
symlinks inside it are not traversed; on Windows, this includes junctions.
Grok Build is walked differently: its own fixed two levels of workspace and
session directories take a symlinked root and symlinked `updates.jsonl` the
same way, but they do traverse directory symlinks inside the root.

On macOS, a `CODEX_HOME` exported only in a shell profile is not visible to an
app launched from Finder or the Dock. Run `launchctl setenv CODEX_HOME
/path/to/home` before starting TokenLedger, or configure the variable in a
LaunchAgent.

Most paths above are under your home directory and are read passively. `GROK_HOME`
and `GOOSE_PATH_ROOT` may point discovery at different roots. The
database lives at `<app data dir>/tokenledger.db` in WAL
mode — `~/Library/Application Support/com.brianwong.tokenledger/` on macOS,
`%APPDATA%\com.brianwong.tokenledger\` on Windows,
`~/.local/share/com.brianwong.tokenledger/` on Linux.

### Updating from 0.4.7 or earlier

0.4.7 and earlier stored more of a Bash command than the two words described under
[Privacy](#privacy): a whole script given to `python3 -c`, for example, what `grep`
searched for, or the key in `API_KEY=… npm test` or in a header for `curl`. The
first start of a later version takes that out of the database, and out of
`tokenledger.db.pre-codex-repair.bak` if that copy is there
([ADR-0011](docs/adr/0011-the-ledger-persists-names-never-content.md)). A plain word
or two can stay where the stored text does not show that it came from a script, a
search or a value. None of this changes a token count, but some commands are now listed
as `unknown`.

Both files are rewritten for this, so that the text does not stay behind in them.
That takes a few seconds and, while it runs, about twice the size of the database in
free space. If there is no room, the next start tries again.

Your own backups and copies, and CSV files you exported, keep what they hold. If you
gave one to somebody, replace the keys that may be in it.

The error text on a Limits card could also quote a sign-in, for example a GitHub token
from your environment with a line break in it, and the app kept that text in its web
storage on your computer. Opening the Limits tab takes it out, but traces can stay in
the storage's files until something else is written over them. If somebody saw such an
error, or got a copy of those files, replace the token.

If you had live limit checks on, they are off after this update until you enable them
again on the Limits tab, because the question you said yes to has changed.

### Updating from 0.4.6 or earlier

0.4.6 and earlier counted many Codex requests two or more times. The first scan
that finds such usage counts each of them once, so your Codex tokens can fall a
lot ([ADR-0028](docs/adr/0028-a-codex-request-is-known-by-its-running-total.md)).
They can also rise, because logs that Codex had archived or compressed are now
read. The cost can fall with the tokens, or rise because several OpenAI models had
been priced at half their list price
([ADR-0009](docs/adr/0009-price-a-model-at-its-publishers-rate.md)).

That scan first leaves a copy of the whole database in the folder named above,
`tokenledger.db.pre-codex-repair.bak`. If the disk has no room for the copy, no
count is corrected and no Codex usage is read until it has. You need the copy only
to go back, so delete it whenever you like.

To go back, quit TokenLedger and install 0.4.6, because every later version
corrects a restored copy at its next scan. Then move `tokenledger.db`,
`tokenledger.db-wal` and `tokenledger.db-shm` to another folder and rename the copy
to `tokenledger.db`. If `tokenledger.db.pre-codex-repair.bak-journal` is there, rename
it to `tokenledger.db-journal`. Keep the files you moved: usage recorded since the
update is only in them once its log is gone. If you ever enabled live limit checks in
0.4.7 or earlier, 0.4.6 runs them again, even if you have turned them off since, and it
has no button to turn them off.

## Where the numbers bend

Every source logs what it wants to, not what a ledger would like. Ten of them
distort something in a way worth knowing before you trust a figure.

- **Grok Build attributes a whole session to one model.** Its logs report each
  turn's billed usage in full — input, output, cache read and write — but name
  the model only once per session, as the model selected now. A session where
  you switched models books all of its turns, and all of their cost, to the
  last one. A turn the CLI finished without writing a usage rollup is invisible
  rather than estimated.
- **Hermes lands on the day of a Model's last call.** It stores usage per
  session, Model, and task rather than per call, stamped with the latest call —
  so a session worked Monday through Wednesday on one Model books all of those
  tokens on Wednesday. That bends Trend and Activity, not just the totals. Its
  auxiliary calls (compression, title generation, background review) count
  under their own task. A Hermes too old to keep per-Model usage (before its
  schema v20) falls back to the session rollup: the session's first Model, and
  the day the session started.
- **Google Antigravity counts as one source, and by itself sees only its SQLite
  Sessions.** Its IDE and CLI keep separate Session databases; both
  are read and reported under a single Antigravity source rather than split.
  Sessions Antigravity stores as encrypted `.pb` files — the IDE's
  current default — count only after you press **Decrypt** on the Overview
  while Antigravity is running; see `docs/source-evidence/antigravity.md`.
- **Claude Code rolls worktrees up.** A git worktree is attributed to its parent
  repository rather than appearing as a project of its own.
- **Codex leaves some of its own work out.** The running total that TokenLedger
  reads leaves out the requests that compact a session, so they are not counted:
  0.8% of the tokens on the machine this was checked on. Codex also cuts old logs
  down. What it cut before TokenLedger first read them is missing for good; what it
  cuts later stays counted. See `docs/source-evidence/codex.md`.
- **Goose has two supported storage shapes.** Modern `usage_ledger` rows are
  one Usage Record each, except those left to another agent's own log and the
  second of two equal ones. Sessions of Goose 1.39 to 1.41 have only totals,
  which stay at what the first Scan found until a newer Goose continues them.
  Legacy `.jsonl` files expose only a session aggregate,
  so they become one Usage Record at the session timestamp with a null Model.
  Goose's cache-write bucket has no TTL, so TokenLedger books it as 5-minute
  Cache write; Goose's logged Cost is ignored and repriced from TokenLedger's
  rates. What can be missing or count twice is listed in
  `docs/source-evidence/goose.md`.
- **Kilo and Zed book at Session granularity.** Their supported Artifacts
  prove Session totals but not a trustworthy timestamp for every Request, so
  each usage-bearing Session becomes one Usage Record at the Session's updated
  timestamp. Trend and Activity are honest about that coarse
  timing rather than inventing per-Request points; see the `docs/source-evidence/`
  records for the exact supported shapes.
- **WorkBuddy and CodeBuddy share one parser with two cache conventions.** Their
  transcripts' `inputTokens` include cache reads, so Input is derived by
  subtracting the cache-read figure — preferring the OpenAI-style
  `prompt_cache_hit_tokens`, falling back to the Anthropic-style
  `cache_read_input_tokens`. Subagent transcripts are scanned as extra Records
  in the parent Session, never double-counted. Their logged `credit` is
  ignored and repriced from TokenLedger's rates. See ADR-0016 and
  `docs/source-evidence/workbuddy.md`.

Everything else is exact, or says so when it isn't: a source that cannot
attribute a figure shows "—", never a zero standing in for an unknown.

## Goose

TokenLedger reads Goose's local `sessions.db` and legacy session `.jsonl` files
in the supported platform roots. It never starts Goose, opens a remote
service, authenticates, or reads Goose's raw request/response logs. The modern
database exposes `usage_ledger` rows with timestamps and per-row Model values;
legacy headers are read only from their first line and never retain conversation
content. Requests that Goose hands to Claude Code, Codex, Gemini CLI, Copilot CLI
or pi are left out, because those tools log the same Requests themselves. To tell
them apart, TokenLedger looks up which provider wrote a reply and with how many
tokens, never what it says. Missing Model, relative Project paths, and unsupported
Context categories remain unavailable rather than being inferred.

## Cline

Cline is one Source across its VS Code task folders, remote editor-server task
folders, and CLI session snapshots. The scanner reads request usage from
`ui_messages.json`, legacy `claude_messages.json`, and the CLI's JSON session
records; the CLI `sessions.db` index is not treated as usage data. Equivalent
task/session IDs and request IDs deduplicate across surfaces, so an editor task
that is also present in CLI storage is one Usage Record rather than two.

CLI roots follow the documented override order `CLINE_DATA_DIR`, then
`CLINE_SANDBOX_DATA_DIR`, then `~/.cline/data`.
Blank and whitespace-only values are ignored. Cline's cache-write counter has
no TTL, so it is normalized to the 5-minute Cache write category. If the records of
an editor task name no Model or Project, TokenLedger takes the text between `<model>`
tags and the working directory from its saved conversation; nothing else of a
conversation is stored. Missing Model or relative Project values remain unavailable,
and TokenLedger never starts, controls, or authenticates Cline.

## OpenCode

TokenLedger reads OpenCode's local SQLite database (`opencode.db` and
`opencode-<channel>.db` variants) and legacy JSON storage under the supported
platform roots, overridable with `OPENCODE_DB` and `OPENCODE_DATA_DIR`. Usage
is booked as one Usage Record per Request, at the timestamp the Artifact stamps
that Request with; a Request carrying none falls back to its Session's. Unknown
or unproven Models become Unattributed Usage rather than being guessed from the
last Model in a Session. TokenLedger never starts OpenCode, authenticates, or
performs any remote synchronization; no conversation content is stored.

## Kilo

TokenLedger reads Kilo CLI's current `kilo.db` session database from the
supported platform roots, overridable with `KILO_DB`. Usage is aggregated on
the Session row, so each usage-bearing Session becomes one Usage Record at the
Session's updated timestamp. Legacy editor migrations containing only zero-token
rows produce no Usage Records. Unknown or unproven Models become Unattributed
Usage; no conversation content is stored, and TokenLedger never starts,
authenticates, or synchronizes Kilo.

## Zed

TokenLedger reads Zed's native hosted-model thread database
(`threads/threads.db`) from the supported platform roots, including the XDG and
Flatpak data-home branches on Linux. Only thread rows whose serialized provider
is exactly `zed.dev` are persisted; external ACP sessions are excluded before
any Usage Record is written. Zed stores cumulative usage on a whole thread
without a trustworthy per-Request timestamp, so each usage-bearing Session
becomes one Usage Record at the Session's updated timestamp. Unknown Models
become Unattributed Usage; no conversation content is stored, and TokenLedger
never starts, authenticates, or synchronizes Zed. The evidence record in
`docs/source-evidence/zed.md` notes that the genuine private-Artifact gate was
still pending when the adapter landed.

## pi

pi sessions are read from `~/.pi/agent/sessions` and, when those environment
variables are visible to TokenLedger, from `PI_CODING_AGENT_SESSION_DIR` and
`<PI_CODING_AGENT_DIR>/sessions` as well (equivalent roots are de-duplicated).
A missing pi installation is simply an empty source, not an error.

A pi session is a **tree**, not a flat transcript, and TokenLedger honors its
shape:

- **Every branch counts.** Usage on abandoned branches is real usage and stays
  in the ledger; each request's context is attributed along its *own* ancestor
  path, so a sibling branch never leaks into it.
- **Compaction and summaries** are counted. A built-in compaction is one
  request that inherits the branch's active model; afterwards, descendants see
  the summary and retained tail in place of the superseded prefix.
  Pre-compaction history is kept permanently.
- **Forks and clones don't double-count.** Copied history is deduplicated and
  keeps its original project and session; only genuinely new work in the child
  is attributed to the child.
- **Unattributed usage.** pi reports usage on tool results and
  extension-provided summaries with no trustworthy model. Those tokens are
  counted but carry no model: they show as an "Unattributed usage" row, are
  excluded from Pricing, and make a mixed cost *partial* (or *unavailable* when
  a selection is entirely unattributed) — never `$0`. Each such block counts as
  one request, which is a **lower bound** when a block aggregates several hidden
  calls pi does not separate.
- **No system-prompt figure.** pi's logs never reveal it, so it is left unknown
  rather than estimated — the one context category TokenLedger declines to guess
  at for this source.

pi's own token totals should match TokenLedger's for the same discovered
sessions (see the parity check below), while **cost may intentionally differ**:
TokenLedger ignores pi's logged cost and reprices everything through its own
override and list-price rules.

## Development

### Requirements

- macOS (Apple Silicon), Windows, or Linux
- [Rust](https://rustup.rs/) (stable, 2021 edition)
- Node.js 18+ and npm
- Tauri v2 prerequisites — Xcode Command Line Tools on macOS, the MSVC build
  tools on Windows, and on Debian/Ubuntu:
  `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev patchelf`

### Build & run

```bash
# install frontend deps
npm install

# run in development (hot-reload frontend + Rust core)
npm run tauri dev

# build a release bundle for the current platform
npm run tauri build
```

### Tests

```bash
# Rust core: unit + adapter tests
cargo test --manifest-path src-tauri/Cargo.toml

# Frontend tests (components + date-range/formatting logic)
npm test

# Type-check + production frontend build
npm run build
```

### Verifying pi totals

An opt-in test independently sums the canonical token categories over your real
pi sessions — deduplicating copied fork/clone history exactly as the ledger
does — and asserts the ledger's pi totals match. It reads local session data,
so it is `#[ignore]`d and never runs by default (no session content is
committed):

```bash
cargo test --manifest-path src-tauri/Cargo.toml pi_real_log_parity -- --ignored --nocapture
```

Token totals should match; cost may differ, because TokenLedger reprices
everything through its own override and list-price rules rather than trusting
pi's logged cost.

### Validating a private Source Artifact

A trusted contributor can validate one genuine local Source Artifact without
copying it into the repository or installing the corresponding coding tool.
The ignored workflow reads the selected path in place, runs the production
scan and Ledger queries against a temporary Ledger, and prints one JSON line
containing only normalized aggregate counts, a non-content schema fingerprint,
the selected Source key, and pass/fail status. It never prints the Artifact
path, private identifiers, raw rows, or content.

Set the Source Catalog key and the Artifact or Artifact root, then run:

```bash
TOKENLEDGER_VALIDATION_SOURCE=pi \
TOKENLEDGER_VALIDATION_ARTIFACT=/path/to/private/artifact-root \
cargo test --manifest-path src-tauri/Cargo.toml \
  source_artifact_validation::private_source_artifact_validation -- \
  --ignored --nocapture
```

Any Source key in `src/source-catalog.json` works: `claude`, `codex`,
`copilot`, `gemini`, `hermes`, `grok`, `antigravity`, `goose`, `opencode`,
`kilo`, `zed`, `cline`, `pi`, `omp`, `workbuddy`, `codebuddy`, and `qoder`.
Real-Artifact validation is ignored by default and
is not required by CI; committed synthetic fixtures remain the deterministic
evidence for normal test runs. A production support claim still requires the
genuine Artifact to be corroborated by an upstream schema or writer, or by
several independent genuine samples; this local report does not replace that
gate.

### Reporting a window of the Ledger

In the app, the Overview's **Export** writes the selected window to one CSV —
the Month preset plus Export is a 30-day report. For the same figures without a
GUI (cron, CI, a script), an ignored workflow writes them to a folder of CSVs.
It runs the same queries the Overview does, so Cost, Partial Cost, Unpriced and
Unattributed Usage, and the Unreadable Artifact floor all carry their usual
meaning; the Ledger is opened read-only and never written.

```bash
cargo test --manifest-path src-tauri/Cargo.toml \
  report::tests::ledger_report -- --ignored --nocapture
```

It prints a summary and writes `tokenledger-report-<from>_<to>/` with
`summary.csv`, `by-day.csv`, `by-source.csv`, `by-model.csv`, and
`by-project.csv`. Because a figure must never be mistaken for a total,
`cost_usd` is blank rather than `0` where Cost is unavailable, and a
`cost_basis` column says `exact`, `partial`, or `unavailable` beside it —
with `tokens_basis` doing the same for the "≥" floor.

| Variable | Default |
|---|---|
| `TOKENLEDGER_REPORT_DAYS` | `30` — trailing local days, today included |
| `TOKENLEDGER_REPORT_DB` | the installed app's Ledger for this platform |
| `TOKENLEDGER_REPORT_OUT` | `tokenledger-report-<from>_<to>/` in the repository root |

## Contributing

The domain vocabulary lives in [CONTEXT.md](CONTEXT.md) and the decisions
behind the surprising parts live in [docs/adr/](docs/adr/). Both are worth a
read before changing behavior — several things that look like bugs are
load-bearing.

## License

[MIT](LICENSE)
