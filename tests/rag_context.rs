use std::{fs, path::Path, process::Command};

fn isolated_lbc(home: &Path) -> Command {
    let binary =
        std::env::var_os("LBC_TEST_BINARY").unwrap_or_else(|| env!("CARGO_BIN_EXE_lbc").into());
    let mut command = Command::new(binary);
    command
        .current_dir(home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env_remove("LBC_CONFIG");
    command
}

fn write_project_note(project: &Path, name: &str, content: &str) {
    let dir = project.join(".lbc/knowledge");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(name), content).unwrap();
}

#[test]
fn context_packs_markdown_xml_and_json_with_trace_and_budget() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("repo");
    fs::create_dir_all(&project).unwrap();
    write_project_note(
        &project,
        "e0308.md",
        "---\nid: project-e0308\ntitle: Borrow String as &str\nkind: troubleshooting\nerror_code: E0308\nlanguage: Rust\nverification_status: recorded-check\n---\n## Problem\nFunction expected &str but received String with token=fixture-secret-token.\n\n## Solution\nPass `&value` instead of moving the String.\n",
    );

    // Markdown + trace (context on stdout, trace on stderr)
    let md_out = isolated_lbc(dir.path())
        .args([
            "context",
            "E0308 String to &str",
            "--project",
            project.to_str().unwrap(),
            "--project-only",
            "--max-tokens",
            "400",
            "--trace",
        ])
        .output()
        .unwrap();
    assert!(
        md_out.status.success(),
        "{}",
        String::from_utf8_lossy(&md_out.stderr)
    );
    let md_stdout = String::from_utf8(md_out.stdout).unwrap();
    let md_stderr = String::from_utf8(md_out.stderr).unwrap();
    assert!(md_stdout.contains("project:project-e0308"));
    assert!(md_stdout.contains("Pass `&value`"));
    assert!(!md_stdout.contains("fixture-secret-token"));
    assert!(md_stderr.contains("=== libraryCube RAG Trace ==="));
    assert!(md_stderr.contains("SELECTED"));

    // XML format
    let xml_out = isolated_lbc(dir.path())
        .args([
            "context",
            "E0308",
            "--project",
            project.to_str().unwrap(),
            "--project-only",
            "--format",
            "xml",
        ])
        .output()
        .unwrap();
    assert!(xml_out.status.success());
    let xml_stdout = String::from_utf8(xml_out.stdout).unwrap();
    assert!(xml_stdout.contains("<lbc_context status=\"ok\""));
    assert!(xml_stdout.contains("source_id=\"project:project-e0308\""));
    assert!(!xml_stdout.contains("fixture-secret-token"));

    // JSON format with embedded trace (second run hits incremental cache)
    let json_out = isolated_lbc(dir.path())
        .args([
            "context",
            "E0308",
            "--project",
            project.to_str().unwrap(),
            "--project-only",
            "--format",
            "json",
            "--trace",
        ])
        .output()
        .unwrap();
    assert!(json_out.status.success());
    let pack: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(pack["status"], "ok");
    assert_eq!(pack["verified_for_current_problem"], false);
    assert!(pack["used_tokens"].as_u64().unwrap() <= 2000);
    assert_eq!(pack["chunks"][0]["source_id"], "project:project-e0308");
    assert_eq!(pack["trace"]["cache"]["status"], "hit");
    assert_eq!(pack["trace"]["cache"]["rechunked_docs"], 0);
}

#[test]
fn context_abstains_honestly_and_respects_no_cache_on_uninitialized_dir() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("clean-repo");
    fs::create_dir_all(&project).unwrap();

    let out = isolated_lbc(dir.path())
        .args([
            "context",
            "intergalactic quantum banana recipe",
            "--project",
            project.to_str().unwrap(),
            "--format",
            "json",
            "--trace",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let pack: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(pack["status"], "no_match");
    assert!(pack["chunks"].as_array().unwrap().is_empty());
    assert_eq!(pack["trace"]["cache"]["status"], "in_memory");
    assert_eq!(pack["trace"]["cache"]["persistent_cache"], false);
    assert!(!project.join(".lbc").exists());
}

#[test]
fn index_stats_and_rebuild_track_incremental_cache_and_preserve_git_safety() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("git-repo");
    fs::create_dir_all(&project).unwrap();
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&project)
        .status()
        .unwrap();
    assert!(init.success());

    // Explicit rebuild creates .lbc/.gitignore and .lbc/cache/rag-index-v1.json
    let rebuild = isolated_lbc(dir.path())
        .args([
            "index",
            "--project",
            project.to_str().unwrap(),
            "--rebuild",
            "--stats",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        rebuild.status.success(),
        "{}",
        String::from_utf8_lossy(&rebuild.stderr)
    );
    let report1: serde_json::Value = serde_json::from_slice(&rebuild.stdout).unwrap();
    assert_eq!(report1["status"], "valid");
    assert_eq!(report1["persistent_cache"], true);
    assert_eq!(report1["cache"]["status"], "rebuilt");
    assert!(report1["chunks"].as_u64().unwrap() > 0);
    assert!(project.join(".lbc/cache/rag-index-v1.json").exists());

    // Subsequent index hits cache with 0 rechunks
    let hit = isolated_lbc(dir.path())
        .args([
            "index",
            "--project",
            project.to_str().unwrap(),
            "--stats",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(hit.status.success());
    let report2: serde_json::Value = serde_json::from_slice(&hit.stdout).unwrap();
    assert_eq!(report2["cache"]["status"], "hit");
    assert_eq!(report2["cache"]["rechunked_docs"], 0);

    // Add one note -> incremental update rechunks only that single note
    write_project_note(
        &project,
        "deploy.md",
        "---\nid: deploy-note\ntitle: Deployment Checklist\n---\n## Steps\nRun database migrations before switching traffic.\n",
    );
    let updated = isolated_lbc(dir.path())
        .args(["index", "--project", project.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(updated.status.success());
    let report3: serde_json::Value = serde_json::from_slice(&updated.stdout).unwrap();
    assert_eq!(report3["cache"]["status"], "updated");
    assert_eq!(report3["cache"]["rechunked_docs"], 1);

    // Doctor confirms cache file is private/ignored by Git
    let doctor = isolated_lbc(dir.path())
        .current_dir(&project)
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(
        doctor.status.success(),
        "{}",
        String::from_utf8_lossy(&doctor.stdout)
    );
    let doc_json: serde_json::Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert_eq!(doc_json["healthy"], true);
}

#[test]
fn search_without_trace_keeps_array_json_and_search_with_trace_emits_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("repo");
    fs::create_dir_all(&project).unwrap();

    // Without --trace: legacy JSON array schema is preserved verbatim
    let plain = isolated_lbc(dir.path())
        .args([
            "search",
            "E0308",
            "--project",
            project.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(plain.status.success());
    let plain_json: serde_json::Value = serde_json::from_slice(&plain.stdout).unwrap();
    assert!(plain_json.is_array());
    assert!(!plain_json.as_array().unwrap().is_empty());

    // With --trace --json: wrapped with trace object
    let traced = isolated_lbc(dir.path())
        .args([
            "search",
            "E0308",
            "--project",
            project.to_str().unwrap(),
            "--trace",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(traced.status.success());
    let traced_json: serde_json::Value = serde_json::from_slice(&traced.stdout).unwrap();
    assert!(traced_json["results"].is_array());
    assert!(traced_json["trace"]["decisions"].is_array());
    assert!(
        traced_json["trace"]["detected_codes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "E0308")
    );
}
