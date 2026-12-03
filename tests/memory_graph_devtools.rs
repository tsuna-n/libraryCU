use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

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

fn run_add_stdin(home: &Path, args: &[&str], stdin_body: &str) -> serde_json::Value {
    let mut child = isolated_lbc(home)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin_body.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn structured_memory_graph_pinned_context_and_lifecycle_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("repo");
    fs::create_dir_all(&project).unwrap();
    let p = project.to_str().unwrap();

    // 1. Add pinned architecture rule
    let rule = run_add_stdin(
        dir.path(),
        &[
            "add",
            "--id",
            "core-rule",
            "--title",
            "Zero Daemon Architecture Rule",
            "--kind",
            "architecture",
            "--tier",
            "project",
            "--collection",
            "adr",
            "--pinned",
            "--project",
            p,
            "--stdin",
            "--json",
        ],
        "All indexes must stay embedded and rebuildable from canonical Markdown.\n",
    );
    assert_eq!(rule["source_id"], "project:core-rule");
    assert_eq!(rule["kind"], "architecture");
    assert_eq!(rule["metadata"]["pinned"], true);

    // 2. Add old decision and newer superseding decision + runbook
    run_add_stdin(
        dir.path(),
        &[
            "add",
            "--id",
            "db-v1",
            "--title",
            "Database Pooling v1",
            "--kind",
            "decision",
            "--collection",
            "adr",
            "--project",
            p,
            "--stdin",
            "--json",
        ],
        "Use direct PostgreSQL connections without a pooler.\n",
    );
    run_add_stdin(
        dir.path(),
        &[
            "add",
            "--id",
            "db-v2",
            "--title",
            "Database Pooling v2",
            "--kind",
            "decision",
            "--collection",
            "adr",
            "--supersedes",
            "project:db-v1",
            "--project",
            p,
            "--stdin",
            "--json",
        ],
        "Use transaction-mode PgBouncer pooling for all PostgreSQL workloads.\n",
    );
    run_add_stdin(
        dir.path(),
        &[
            "add",
            "--id",
            "pool-runbook",
            "--title",
            "PgBouncer Reload Procedure",
            "--kind",
            "pattern",
            "--collection",
            "runbooks",
            "--project",
            p,
            "--stdin",
            "--json",
        ],
        "Send SIGHUP to reload pgbouncer.ini without dropping active clients.\n",
    );

    // 3. Link db-v2 -> pool-runbook via `lbc graph --link-to`
    let linked = isolated_lbc(dir.path())
        .args([
            "graph",
            "project:db-v2",
            "--link-to",
            "project:pool-runbook",
            "--project",
            p,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        linked.status.success(),
        "{}",
        String::from_utf8_lossy(&linked.stderr)
    );

    // 4. Inspect graph neighborhood & summary
    let graph_out = isolated_lbc(dir.path())
        .args([
            "graph",
            "project:db-v1",
            "--hops",
            "2",
            "--project",
            p,
            "--project-only",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(graph_out.status.success());
    let hood: serde_json::Value = serde_json::from_slice(&graph_out.stdout).unwrap();
    assert_eq!(hood["superseded_by"][0], "project:db-v2");
    assert!(
        hood["reachable"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["source_id"] == "project:pool-runbook" && n["hop"] == 2)
    );

    // 5. Filtered `lbc list --collection adr --pinned`
    let list_out = isolated_lbc(dir.path())
        .args([
            "list",
            "--collection",
            "adr",
            "--pinned",
            "--project",
            p,
            "--project-only",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(list_out.status.success());
    let listed: serde_json::Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["source_id"], "project:core-rule");

    // 6. `lbc context --expand-graph --include-pinned` brings pinned + newer db-v2 + linked runbook
    let ctx_out = isolated_lbc(dir.path())
        .args([
            "context",
            "PostgreSQL pooling",
            "--expand-graph",
            "--include-pinned",
            "--project",
            p,
            "--project-only",
            "--format",
            "json",
            "--trace",
        ])
        .output()
        .unwrap();
    assert!(ctx_out.status.success());
    let pack: serde_json::Value = serde_json::from_slice(&ctx_out.stdout).unwrap();
    let chunk_ids: Vec<&str> = pack["chunks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["source_id"].as_str().unwrap())
        .collect();
    assert!(chunk_ids.contains(&"project:core-rule"));
    assert!(chunk_ids.contains(&"project:db-v2"));
    assert!(chunk_ids.contains(&"project:pool-runbook"));
    // Newer decision db-v2 must outrank superseded db-v1
    if let (Some(pos_v2), Some(pos_v1)) = (
        chunk_ids.iter().position(|id| *id == "project:db-v2"),
        chunk_ids.iter().position(|id| *id == "project:db-v1"),
    ) {
        assert!(pos_v2 < pos_v1);
    }
}

#[test]
fn ingest_and_eval_cli_workflow_with_ci_mrr_gate() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("repo");
    let docs = dir.path().join("docs");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&docs).unwrap();

    fs::write(
        docs.join("retries.md"),
        "# HTTP Retry Policy\n\nUse exponential backoff with full jitter for 503 responses.\n",
    )
    .unwrap();
    fs::write(
        docs.join("migrations.md"),
        "# Zero Downtime Migrations\n\nAdd nullable columns first, backfill in batches, then enforce NOT NULL.\n",
    )
    .unwrap();

    let p = project.to_str().unwrap();

    // 1. Ingest Markdown docs directory into `runbooks` collection
    let ingest_out = isolated_lbc(dir.path())
        .args([
            "ingest",
            docs.to_str().unwrap(),
            "--collection",
            "runbooks",
            "--kind",
            "pattern",
            "--project",
            p,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        ingest_out.status.success(),
        "{}",
        String::from_utf8_lossy(&ingest_out.stderr)
    );
    let ingest_json: serde_json::Value = serde_json::from_slice(&ingest_out.stdout).unwrap();
    assert_eq!(ingest_json["created"], 2);
    let items = ingest_json["items"].as_array().unwrap();
    let retries_id = items
        .iter()
        .find(|i| i["origin"].as_str().unwrap().contains("retries.md"))
        .unwrap()["source_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mig_id = items
        .iter()
        .find(|i| i["origin"].as_str().unwrap().contains("migrations.md"))
        .unwrap()["source_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. Write RAG eval dataset and run `lbc eval --min-mrr 0.9`
    let eval_file = dir.path().join("rag-eval.json");
    fs::write(
        &eval_file,
        serde_json::json!([
            {
                "id": "e1",
                "query": "exponential backoff 503 jitter",
                "expected_sources": [retries_id]
            },
            {
                "id": "e2",
                "query": "nullable columns backfill NOT NULL migration",
                "expected_sources": [mig_id]
            },
            {
                "id": "e3",
                "query": "intergalactic purple pineapple recipe",
                "expect_no_match": true
            }
        ])
        .to_string(),
    )
    .unwrap();

    let eval_out = isolated_lbc(dir.path())
        .args([
            "eval",
            eval_file.to_str().unwrap(),
            "--collection",
            "runbooks",
            "--min-mrr",
            "0.9",
            "--project",
            p,
            "--project-only",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        eval_out.status.success(),
        "{}",
        String::from_utf8_lossy(&eval_out.stderr)
    );
    let eval_json: serde_json::Value = serde_json::from_slice(&eval_out.stdout).unwrap();
    assert_eq!(eval_json["summary"]["passed_cases"], 3);
    assert_eq!(eval_json["summary"]["mrr"], 1.0);
    assert_eq!(eval_json["summary"]["no_match_accuracy"], 1.0);

    // 3. Verify CI gate fails cleanly when MRR does not meet threshold
    let impossible_eval = dir.path().join("fail-eval.json");
    fs::write(
        &impossible_eval,
        r#"[{"id": "f1", "query": "exponential backoff 503", "expected_sources": ["project:nonexistent"]}]"#,
    )
    .unwrap();
    let failed = isolated_lbc(dir.path())
        .args([
            "eval",
            impossible_eval.to_str().unwrap(),
            "--min-mrr",
            "0.5",
            "--project",
            p,
            "--project-only",
        ])
        .output()
        .unwrap();
    assert!(!failed.status.success());
}
