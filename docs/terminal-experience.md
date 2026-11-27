# Terminal knowledge browser

Run `lbc tui` to browse local knowledge with the keyboard. Select another project
with `lbc tui --project ./backend`. It works offline and opens List first.

The browser shows effective knowledge entries, the selected entry's title,
source, source-qualified ID, file locator, and a Markdown preview. Search follows
the existing `lbc search` ranking, language selection and adequacy filter.
Inspect loads the selected entry using the same source-qualified ID as
`lbc inspect`; its full body is scrollable, with long lines wrapped to the screen.

| Key | Action |
| --- | --- |
| Up / Down or `k` / `j` | Select an entry; scroll the body in Inspect |
| Page Up / Page Down | Move a page |
| Home / End | First / last entry or body page |
| `/` | Edit the current search query |
| Enter while editing | Run search; an empty query returns to List |
| Backspace while editing | Delete the last character |
| Escape while editing | Cancel and keep the current results |
| Enter while browsing | Open Inspect for the selected entry |
| Escape in Inspect | Return to results and preserve selection |
| `l` outside query editing | Reload List |
| `q` outside query editing, Ctrl-C or Ctrl-D | Quit |

Queries run only on Enter, are limited to 8 KB, and use the existing core's
validation. `q`, `j`, `k` and `l` are ordinary text while editing. Search errors
keep the previous results. Invalid documents produce a status message pointing
to `lbc index`; `--quiet` suppresses this optional warning.

Use a terminal at least 40 columns by 14 rows. A smaller window displays a resize
hint. Resize takes effect on the next key. Titles and locators are clipped to
the available width; the body wraps, including Thai text. Markdown is displayed
as plain text. Recognizable credentials are redacted and terminal control
characters are removed before display.

Normal mode redraws the screen. `--no-color`, `NO_COLOR`, or `TERM=dumb` uses
plain frames appended to the terminal, without generated terminal escapes.
Key reads restore terminal mode after each read; quitting leaves normal input
available. On Unix, SIGINT, SIGTERM and SIGHUP also restore the original terminal
settings before exiting with status 128 plus the signal number. No background
tasks or persistent raw mode are started.

## Scope and compatibility

This first version provides read-only Search, List and Inspect. It reuses
`load_all_documents`, `retrieve_with_language` and `inspect_entry`; it adds no
retrieval engine or storage format. The terminal implementation uses `console`,
which was already a transitive dependency of `dialoguer`, rather than a full
TUI framework. Completion adds `clap_complete` to generate scripts from Clap.

TUI does not call AI, capture history, edit notes, install packages or modify
profiles. There is no live per-keystroke search, mouse support, theme system or
background resize handler in this minimum version.

TUI is opt-in. Interactive stdin **and** stdout are required; otherwise it exits
1 with guidance on stderr and leaves stdout empty. It has no `--json` mode.
Existing commands retain their output, limits and exit codes, and continue to
work without a terminal:

```bash
lbc search E0308 --json > matches.json
lbc list --json > entries.json
lbc inspect builtin:rust-e0308 --json > entry.json
```

For Bash, Zsh, Fish and PowerShell completion, see the
[activation guide](shell-completion.md).

## Local validation (2026-11-12)

- `cargo fmt --all -- --check`, strict all-target Clippy, and
  `cargo build --locked --offline` passed.
- `cargo test --locked --offline --quiet`: 373 tests passed, including existing
  CLI/JSON regressions, six TUI unit tests, four TUI integration tests and three
  completion tests. The full suite ran outside the sandbox because its `/tmp`
  owner mapping causes the existing private-store checks to reject fixtures.
- Bash syntax, sourcing and actual completion candidates were checked for
  `search`, `search --limit`, and `knowledge validate`.
- Linux PTY smoke tests exercised List, Search, Inspect, End scrolling, returning
  to results, no matches, reload and quit in normal, `NO_COLOR`, and `--no-color`
  modes. Plain modes emitted no escape sequences; terminal settings were restored.
- Unix PTY regressions check both sides of a pipeline and terminal restoration
  after `q`, Ctrl-C, SIGINT, SIGTERM and SIGHUP. Independent review found and
  verified fixes for resize navigation and termination cleanup.

Native Windows/macOS and execution inside Zsh, Fish and PowerShell were not
available locally. Their generated completion scripts are covered by tests.
