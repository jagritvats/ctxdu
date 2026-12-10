# ctxdu

`ncdu` for your coding agent's context window and Zombie MCP tax. A single local Rust binary that reads session logs and MCP configs from Claude Code, Codex CLI, OpenCode, and Gemini CLI, then shows where context tokens actually went. Nothing leaves your machine.

![ctxdu demo summary](assets/ctxdu_demo_summary.png)
*Output from `ctxdu demo --summary` showing context attribution, top offenders, and unused MCP servers.*

## Build and run

```sh
cargo build --release
./target/release/ctxdu                 # interactive TUI
./target/release/ctxdu --summary       # ANSI bar chart straight to stdout (same as `ctxdu scan`)
./target/release/ctxdu --json          # machine-readable JSON report
./target/release/ctxdu demo            # interactive TUI on built-in synthetic data
./target/release/ctxdu demo --summary  # non-interactive summary on synthetic data
```

Useful filters and actions:

```sh
ctxdu scan --days 7 --limit 100             # last 7 days, newest 100 sessions
ctxdu scan --agent claude --agent codex     # filter by agent (claude, codex, opencode, gemini)
ctxdu scan --probe-mcp                      # opt-in: query live stdio MCP tools/list (3s timeout)
ctxdu prune-mcp                             # dry-run preview of disabling unused MCP servers
ctxdu prune-mcp --apply                     # writes a .bak backup first, then disables them
ctxdu prune-mcp --server github --apply     # disable one specific Zombie MCP server
ctxdu export-handoff -o HANDOFF.md          # lean, sanitized summary for starting a fresh session
```

Tests: `cargo test`

## Sample output

Output from `ctxdu demo --summary --no-color`:

```text
ctxdu v0.1.0 [demo]  |  4 sessions  |  62 turns  |  1.31M tokens  |  88.0% bloat  |  est. $3.48
provider-reported usage: 1.70M total (433.8k in / 1.15M cache-read / 70.1k out)

Context Attribution
  ███████████████░░░░░░░░░░░  733.8k  56.1%    $2.08  Zombie MCP Schemas     (3 items)
  █████░░░░░░░░░░░░░░░░░░░░░  269.0k  20.6%    $0.64  Tool Output Dumps      (9 items)
  ███░░░░░░░░░░░░░░░░░░░░░░░  156.3k  12.0%    $0.38  Active Code & Prompts  (25 items)
  ███░░░░░░░░░░░░░░░░░░░░░░░  148.6k  11.4%    $0.37  Repeated File Reads    (5 items)

Top Offenders
  [mcp ] ████████████  348.0k    $1.04  github (0 calls)
  [mcp ] █████████░░░  268.8k    $0.81  playwright (0 calls)
  [mcp ] ████░░░░░░░░  117.0k    $0.23  sentry (0 calls)
  [read] ███░░░░░░░░░   74.0k    $0.22  Cargo.lock (6x)
  [read] ██░░░░░░░░░░   57.6k    $0.12  package-lock.json (4x)
  [tool] ██░░░░░░░░░░   54.8k    $0.07  run_shell_command: pytest -vv --durations=0 t...
  [tool] ██░░░░░░░░░░   48.6k    $0.15  Bash: cargo test --workspace -- --nocapture
  [tool] ██░░░░░░░░░░   44.2k    $0.13  Bash: cargo test --workspace -- --nocapture

Zombie MCP Tax (3 unused servers, 733.8k tokens / $2.08 est.)
  github               348.0k    $1.04  (14.5k/turn x 24 turns, catalog-est, .claude.json)
  playwright           268.8k    $0.81  (11.2k/turn x 24 turns, catalog-est, .mcp.json)
  sentry               117.0k    $0.23  (6.50k/turn x 18 turns, catalog-est, config.toml)
  hint: run `ctxdu prune-mcp` (dry-run) or `ctxdu --probe-mcp --summary` for live tool counts

Agents
  Claude Code     1 session     24 turns   891.0k tok   92.1% bloat    $2.67
  Codex CLI       1 session     18 turns   304.2k tok   83.4% bloat    $0.61
  Gemini CLI      1 session     12 turns    80.5k tok   75.0% bloat    $0.10
  OpenCode        1 session      8 turns    32.1k tok   50.5% bloat    $0.10
```

## What it reads

Session transcripts (read-only; missing directories and malformed lines are skipped):

- Claude Code: `~/.claude/projects/**/*.jsonl` (exact `usage` fields, `tool_use`/`tool_result` matching, `mcp__*` calls, repeated file reads)
- Codex CLI: `~/.codex/sessions/**/*.jsonl` (`session_meta`, `turn_context`, `event_msg` `token_count`, `response_item` messages and tool calls)
- OpenCode: `~/.local/share/opencode/storage/` (`session/`, `message/`, `part/`) and flat JSON/JSONL session exports
- Gemini CLI: `~/.gemini/tmp/**/chats/*.json`

MCP server configs (read-only unless you run `prune-mcp --apply` or confirm `d` in the TUI):

- `.mcp.json` in the current workspace
- `~/.claude.json` (global `mcpServers` and per-project `projects.<path>.mcpServers`)
- `~/.claude/settings.json`
- `~/.codex/config.toml` (`[mcp_servers.<name>]`)
- `~/.gemini/settings.json`

## Context buckets

Every scanned session is split into four buckets:

1. **Tool Output Dumps**: oversized raw tool stdout/stderr (`>= 1,000` estimated tokens, e.g. full test runner logs or unpiped grep/build dumps), ranked by largest offenders. Concise tool outputs below `1,000` tokens stay in Active Code & Prompts.
2. **Zombie MCP Schemas**: configured MCP servers with zero observed tool calls across matching sessions (strictly scoped by agent and project directory, deduplicated per session), multiplied by turn count and per-turn schema size.
3. **Repeated File Reads**: the second and later reads of the same file path within a session (the first read stays in Active Code & Prompts).
4. **Active Code & Prompts**: user prompts, assistant text and reasoning, code edits, active MCP calls, concise tool outputs (`< 1,000` tokens), and first-time file reads.

## TUI controls

- `j` / `k` or `Up` / `Down`: move selection
- `Enter` / `l` / `Right`: drill down into a bucket, session, or offender
- `Backspace` / `h` / `Left`: go back up one level
- `Tab` / `Shift+Tab` or `1`..`4`: switch between Overview, Sessions, Zombie MCPs, and Top Offenders
- `s`: cycle sort (`tokens`, `cost`, `waste%`, `recent`)
- `d`: open confirmation dialog to disable the selected Zombie MCP (writes `.bak` backup first)
- `H`: export `HANDOFF.md` for the current view or selected session
- `?`: toggle help
- `q` / `Esc`: quit (or step out of a drill-down)

## How it is built

```text
src/
  main.rs, cli.rs     CLI parsing and dispatch (TUI, scan/--summary, --json, demo, prune-mcp, export-handoff)
  model.rs            shared types for sessions, 4-bucket summaries, and Zombie MCP reports
  tokens.rs           deterministic BPE-calibrated token estimator and model pricing table
  parsers/
    mod.rs            multi-agent log discovery, mtime pre-filtering, path and MCP name helpers
    claude.rs         Claude Code JSONL transcript parser
    codex.rs          Codex CLI JSONL session parser
    opencode.rs       OpenCode split-storage and flat JSON/JSONL parser
    gemini.rs         Gemini CLI chat JSON parser
  mcp.rs              MCP config discovery, schema catalog, opt-in --probe-mcp stdio probe, safe .bak pruner
  analyzer.rs         4-bucket attribution, repeated-file dedup, and Zombie MCP cross-referencing
  handoff.rs          lean HANDOFF.md generator with home-path and secret redaction
  summary.rs          ANSI terminal bar chart renderer
  tui.rs              ratatui interactive ncdu TUI
  demo.rs             synthetic multi-agent dataset for `ctxdu demo`
```

## Known limits

- Per-block token counts (individual tool dumps, file reads, prompts) are estimated with a fast deterministic BPE-calibrated heuristic because agent logs report token usage per turn rather than per content block. Exact provider-reported usage totals are printed alongside when present in logs.
- Zombie MCP schema sizes default to a built-in catalog for common servers and a 3,200-token fallback for unknown ones. Pass `--probe-mcp` to spawn configured stdio servers with a 3-second timeout and measure actual `tools/list` payloads. HTTP/SSE MCP servers are not probed over the network.
- USD figures use approximate public input list prices per model family. They do not model prompt cache hit rates per individual block, enterprise discounts, or flat-rate subscriptions.
- `prune-mcp --apply` validates the edit first, writes a `.bak` backup, and replaces the config atomically: it surgically sets `enabled = false` in `[mcp_servers.<name>]` of `~/.codex/config.toml` (preserving comments and formatting) and removes only the target server key from `mcpServers` in JSON configs (preserving all other keys).
- OpenCode SQLite databases are not read yet; only JSON storage files and JSON/JSONL exports are scanned.
- Scanning without `--days` or `--limit` parses every transcript file on disk. If you have thousands of old sessions, pass `--days 14` or `--limit 100` to keep scans under a second.

## License

MIT
