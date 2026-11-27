# Shell completion

`lbc completions <shell>` prints a completion script generated from the CLI's
command definitions. It completes commands, nested commands, and flags, including
`--json`, `--project`, `--quiet`, and `--no-color`. It works offline without reading
configuration or opening knowledge stores. No profile files are changed by LBC.

Choose your shell below. `lbc` must already be on `PATH`.

## Bash

Enable completion for the current session:

```bash
source <(lbc completions bash)
```

To persist it, generate a file:

```bash
mkdir -p ~/.local/share/bash-completion/completions
lbc completions bash > ~/.local/share/bash-completion/completions/lbc
```

If your system's bash-completion package is enabled, it loads this file on demand.
Otherwise add this line to `~/.bashrc`, then open a new terminal or source it now:

```bash
source ~/.local/share/bash-completion/completions/lbc
```

## Zsh

For the current session, initialize completion and load the generated script:

```zsh
autoload -Uz compinit
compinit
source <(lbc completions zsh)
```

For persistence, generate a completion file:

```zsh
mkdir -p ~/.zsh/completions
lbc completions zsh > ~/.zsh/completions/_lbc
```

Add these lines to `~/.zshrc`, before any existing `compinit` invocation, then start
a new shell. If your configuration already calls `compinit`, keep that invocation
instead of adding a second one:

```zsh
fpath=(~/.zsh/completions $fpath)
autoload -Uz compinit
compinit
```

## Fish

Enable completion for the current session:

```fish
lbc completions fish | source
```

For persistence, place the script in Fish's completion directory:

```fish
mkdir -p ~/.config/fish/completions
lbc completions fish > ~/.config/fish/completions/lbc.fish
```

Fish loads it automatically in new sessions. If you set `XDG_CONFIG_HOME`, use
`$XDG_CONFIG_HOME/fish/completions/lbc.fish` instead.

## PowerShell

Enable completion for the current session:

```powershell
lbc completions powershell | Out-String | Invoke-Expression
```

For persistence, save the generated script beside your profile:

```powershell
$completionDir = Split-Path -Parent $PROFILE
New-Item -ItemType Directory -Force $completionDir | Out-Null
lbc completions powershell | Out-File -Encoding utf8 (Join-Path $completionDir 'lbc-completions.ps1')
```

Add this line to `$PROFILE` (create the profile file if it does not exist), then
open a new session or run the line now:

```powershell
. (Join-Path (Split-Path -Parent $PROFILE) 'lbc-completions.ps1')
```

Your PowerShell execution policy must allow loading your local profile and script.

## Keeping completions current

Regenerate saved scripts after upgrading LBC so they match the installed commands
and options. Session-only commands generate a fresh script each time you run them.
Run `lbc completions --help` for the complete shell list (Elvish is also supported).

These scripts provide CLI completion; they do not suggest knowledge entry IDs or
read project contents. Existing command output and `--json` workflows are unchanged.
