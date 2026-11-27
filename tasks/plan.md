# Terminal experience implementation plan

## Scope assessed before implementation

Deliver shell completion and a minimum usable, read-only `lbc tui` browser.
The existing search/list/inspect commands, JSON schemas, limits, exit codes and
noninteractive behavior remain unchanged. No retrieval engine, AI flow, editor,
store format, installer or profile mutation is added.

- Generate completions from Clap using `clap_complete` for Bash, Zsh, Fish and
  PowerShell; document opt-in activation and regeneration after upgrades.
- TUI lists effective entries; `/` edits a query, Enter searches using the same
  retrieval/language/adequacy rules as `search`. Arrow keys select, Enter inspects,
  Escape returns, `l` lists and `q`/Ctrl-C quits. Inspect scrolls the full body.
- Display title, source, locator and a bounded preview. Render plain Markdown,
  remove terminal control characters and redact secrets. Respect `NO_COLOR` and
  `--no-color` with a plain, non-clearing display.
- Reuse `console`, already pulled in by `dialoguer`; no full TUI framework.
  Require interactive stdin and stdout before reading config or knowledge.
- Reuse `retrieve_with_language`, `load_all_documents` and `inspect_entry` without
  changing the retrieval engine or storage formats.

## Contracts and ownership

1. Completion agent: `src/cli/commands/completions.rs`, `tests/completions.rs`,
   `docs/shell-completion.md`. Expose `CompletionArgs` and `run`.
2. Root: dependencies/lock, CLI registration/dispatch, TUI module/tests and user
   documentation. Never edit agent-owned files concurrently.
3. Independent reviewer after integration: read-only review and findings.

## Ordered slices and verification

1. Integrate completion generator; test four shells, nested commands/flags,
   help, invalid shells and independence from config/stores.
2. Implement opt-in TUI; test navigation, empty/no-match states, validation,
   safe rendering and piped-input/output rejection.
3. Document controls and limits. Run PTY search/list/inspect/quit smoke tests,
   existing CLI JSON regressions, fmt, strict Clippy, locked tests and build.
   Review independently, fix confirmed findings, summarize and stop.

## Risks and limits

One new completion crate; `console` becomes direct without adding a terminal
stack. Search runs on Enter through the existing core, avoiding per-key retrieval.
Resize is picked up on the next key. Report native Windows/macOS behavior and
unavailable shells as unverified. No push, publication or release work.
