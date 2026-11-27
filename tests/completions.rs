use std::path::Path;
use std::process::Command;

fn lbc(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lbc"));
    command
        .current_dir(home)
        .env("LBC_CONFIG", home.join("invalid.toml"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CACHE_HOME", home.join("cache"));
    command
}

#[test]
fn required_shells_generate_clean_scripts_without_loading_config_or_stores() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("invalid.toml"), "[invalid TOML").unwrap();

    for (shell, registration) in [
        ("bash", "-F _lbc"),
        ("zsh", "#compdef lbc"),
        ("fish", "complete -c lbc"),
        ("powershell", "Register-ArgumentCompleter"),
    ] {
        let output = lbc(home.path())
            .args(["completions", shell])
            .output()
            .unwrap();
        assert!(output.status.success(), "{shell}: {output:?}");
        assert!(output.stderr.is_empty(), "{shell}: {output:?}");
        let script = String::from_utf8(output.stdout).unwrap();
        assert!(script.contains(registration), "{shell}: {script}");
        for token in [
            "learn",
            "search",
            "completions",
            "knowledge",
            "validate",
            "restore",
            "project",
            "json",
            "no-color",
            "quiet",
        ] {
            assert!(script.contains(token), "{shell} script omitted {token}");
        }
        assert!(!script.contains('\u{1b}'), "{shell} contains ANSI escapes");
    }

    for directory in ["config", "data", "cache", ".lbc"] {
        assert!(!home.path().join(directory).exists());
    }
}

#[test]
fn completion_help_lists_supported_shells_and_global_flags() {
    let home = tempfile::tempdir().unwrap();
    let output = lbc(home.path())
        .args(["completions", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let help = String::from_utf8(output.stdout).unwrap();
    for token in ["bash", "zsh", "fish", "powershell", "--quiet", "--no-color"] {
        assert!(help.contains(token), "help omitted {token}: {help}");
    }
}

#[test]
fn missing_or_invalid_shell_keeps_usage_error_status() {
    let home = tempfile::tempdir().unwrap();
    for args in [
        vec!["completions"],
        vec!["completions", "private-invalid-shell"],
    ] {
        let output = lbc(home.path()).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains("lbc --help"), "{error}");
        assert!(!error.contains("private-invalid-shell"), "{error}");
    }
}
