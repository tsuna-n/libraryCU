use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

fn session(root: &Path, messages: &[Value], project_only: bool) -> Vec<Value> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lbc"));
    command
        .args(["mcp", "--project"])
        .arg(root.join("project"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env_remove("LBC_CONFIG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if project_only {
        command.arg("--project-only");
    }
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for message in messages {
        writeln!(stdin, "{message}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn initialize() -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"integration-test","version":"1"}
    }})
}
fn ready() -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/initialized"})
}
fn call(id: u64, name: &str, arguments: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}})
}
fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("project/.lbc/knowledge")).unwrap();
    std::fs::write(root.path().join("project/.lbc/knowledge/note.md"),
        "---\nid: local-note\ntitle: Widget build\nkeywords: [widget]\nverification_status: recorded-check\n---\n# Widget build\nHistorical widget guidance; password=fixture-private-secret\n").unwrap();
    root
}

#[test]
fn stdio_exposes_only_read_only_tools_and_reuses_local_retrieval() {
    let root = fixture();
    let messages = session(
        root.path(),
        &[
            initialize(),
            ready(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            call(3, "search_knowledge", json!({"query":"widget"})),
            call(
                4,
                "inspect_knowledge",
                json!({"source_id":"project:local-note"}),
            ),
            call(
                5,
                "explain_error",
                json!({"text":"error[E0308]: mismatched types"}),
            ),
        ],
        false,
    );
    assert_eq!(messages.len(), 5);
    assert_eq!(messages[0]["result"]["protocolVersion"], "2025-11-25");
    let tools = messages[1]["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["search_knowledge", "inspect_knowledge", "explain_error"]
    );
    assert!(
        tools
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == true)
    );
    let search = &messages[2]["result"]["structuredContent"];
    assert_eq!(search["results"][0]["source_id"], "project:local-note");
    assert_eq!(search["verified_for_current_problem"], false);
    assert_eq!(
        messages[3]["result"]["structuredContent"]["document"]["verification_status"],
        "recorded-check"
    );
    assert_eq!(
        messages[4]["result"]["structuredContent"]["report"]["diagnostic"]["code"],
        "E0308"
    );
    assert!(
        !serde_json::to_string(&messages)
            .unwrap()
            .contains("fixture-private-secret")
    );
    assert!(!root.path().join("config").exists());
    assert!(!root.path().join("cache").exists());
}

#[test]
fn tool_arguments_cannot_widen_scope_read_paths_enable_ai_or_modify_source() {
    let root = fixture();
    let source = root.path().join("project/main.rs");
    std::fs::write(&source, "fn main() {}\n").unwrap();
    std::fs::write(root.path().join("private.log"), "outside-project-marker").unwrap();
    let messages = session(
        root.path(),
        &[
            initialize(),
            ready(),
            call(2, "fix", json!({"apply":true,"text":"replace main.rs"})),
            call(
                3,
                "search_knowledge",
                json!({"query":"widget","project":"../other"}),
            ),
            call(
                4,
                "inspect_knowledge",
                json!({"source_id":"../../private.log"}),
            ),
            call(
                5,
                "inspect_knowledge",
                json!({"source_id":"project:../../private.log"}),
            ),
            call(6, "explain_error", json!({"text":"widget","ai":true})),
            call(7, "explain_error", json!({"file":"../private.log"})),
            call(
                8,
                "explain_error",
                json!({"text":"../private.log:1:1: error: widget"}),
            ),
            call(9, "search_knowledge", json!({"query":"widget","limit":0})),
            call(10, "search_knowledge", json!({"query":"widget","limit":21})),
            call(11, "search_knowledge", json!({"query":" "})),
            call(12, "search_knowledge", json!({"query":"x".repeat(8193)})),
            call(
                13,
                "search_knowledge",
                json!({"query":"widget","limit":"5"}),
            ),
        ],
        true,
    );
    for response in messages.iter().skip(1).filter(|m| m["id"] != 8) {
        if response["id"] == 2 {
            assert_eq!(response["error"]["code"], -32602, "{response}");
        } else {
            assert_eq!(response["result"]["isError"], true, "{response}");
        }
    }
    assert!(
        !serde_json::to_string(&messages)
            .unwrap()
            .contains("outside-project-marker")
    );
    assert_eq!(std::fs::read_to_string(&source).unwrap(), "fn main() {}\n");
    assert!(!root.path().join("project/.lbc/proposals").exists());
    assert!(!root.path().join("data").exists());
}

#[test]
fn mcp_works_without_loading_ai_configuration_or_contacting_a_provider() {
    let root = fixture();
    let config = root.path().join("config/lbc");
    std::fs::create_dir_all(&config).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let settings = format!(
        "[ai]\nprovider = 'openai-compat'\nbase_url = 'http://{}'\nmodel = 'fixture'\n",
        listener.local_addr().unwrap()
    );
    let path = config.join("config.toml");
    for content in [settings.as_str(), "invalid TOML [ secret-never-read"] {
        std::fs::write(&path, content).unwrap();
        let messages = session(
            root.path(),
            &[
                initialize(),
                ready(),
                call(
                    2,
                    "explain_error",
                    json!({"text":"error[E0308]: mismatched types"}),
                ),
            ],
            false,
        );
        assert_eq!(messages[1]["result"]["isError"], false);
        assert!(
            messages[1]["result"]["structuredContent"]["report"]
                .get("ai")
                .is_none()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
        );
    }
}

#[test]
fn project_only_does_not_expose_shared_stores_or_other_project_knowledge() {
    let root = fixture();
    let user = root.path().join("data/lbc/notes");
    std::fs::create_dir_all(&user).unwrap();
    std::fs::write(
        user.join("private.md"),
        "---\nid: global-secret\ntitle: Widget build\n---\nwidget global-store-marker",
    )
    .unwrap();
    let sibling = root.path().join("other/.lbc/knowledge");
    std::fs::create_dir_all(&sibling).unwrap();
    std::fs::write(
        sibling.join("note.md"),
        "---\nid: local-note\n---\nwidget other-project-marker",
    )
    .unwrap();
    let shared = session(
        root.path(),
        &[
            initialize(),
            ready(),
            call(2, "search_knowledge", json!({"query":"widget"})),
        ],
        false,
    );
    assert!(
        serde_json::to_string(&shared)
            .unwrap()
            .contains("global-store-marker")
    );
    let messages = session(
        root.path(),
        &[
            initialize(),
            ready(),
            call(2, "search_knowledge", json!({"query":"widget"})),
            call(
                3,
                "inspect_knowledge",
                json!({"source_id":"user:global-secret"}),
            ),
            call(
                4,
                "inspect_knowledge",
                json!({"source_id":"builtin:rust-e0308"}),
            ),
            call(
                5,
                "inspect_knowledge",
                json!({"source_id":"project:local-note"}),
            ),
        ],
        true,
    );
    assert_eq!(
        messages[1]["result"]["structuredContent"]["results"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(messages[2]["result"]["isError"], true);
    assert_eq!(messages[3]["result"]["isError"], true);
    assert_eq!(messages[4]["result"]["isError"], false);
    let text = serde_json::to_string(&messages).unwrap();
    assert!(!text.contains("global-store-marker"));
    assert!(!text.contains("other-project-marker"));
}

#[test]
fn protocol_lifecycle_ids_notifications_and_errors_are_consistent() {
    let root = fixture();
    let mut init = initialize();
    init["params"]["protocolVersion"] = json!("2099-01-01");
    let messages = session(
        root.path(),
        &[
            json!({"jsonrpc":"2.0","id":0,"method":"tools/list"}),
            init,
            ready(),
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":42}}),
            json!({"jsonrpc":"2.0","id":"ping-id","method":"ping"}),
            json!({"jsonrpc":"2.0","id":3,"method":"not/a/method"}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"search_knowledge","arguments":[]}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"search_knowledge","arguments":{"query":"widget"},"_meta":{}}}),
            json!([]),
        ],
        false,
    );
    assert_eq!(messages.len(), 7);
    assert_eq!(messages[0]["error"]["code"], -32600);
    assert_eq!(messages[1]["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(messages[2]["id"], "ping-id");
    assert_eq!(messages[2]["result"], json!({}));
    assert_eq!(messages[3]["error"]["code"], -32601);
    assert_eq!(messages[4]["error"]["code"], -32602);
    assert_eq!(messages[5]["result"]["isError"], false);
    assert_eq!(messages[6]["error"]["code"], -32600);
}

#[test]
fn omitted_tool_arguments_are_reported_as_correctable_tool_input_errors() {
    let root = fixture();
    let messages = session(
        root.path(),
        &[
            initialize(),
            ready(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search_knowledge"}}),
        ],
        false,
    );
    assert_eq!(messages[1]["result"]["isError"], true);
}

#[cfg(unix)]
#[test]
fn symlinked_knowledge_and_project_roots_are_refused() {
    let root = fixture();
    let private = root.path().join("private.md");
    std::fs::write(
        &private,
        "---\nid: symlink-note\n---\nwidget outside-project-marker",
    )
    .unwrap();
    std::os::unix::fs::symlink(private, root.path().join("project/.lbc/knowledge/link.md"))
        .unwrap();
    let messages = session(
        root.path(),
        &[
            initialize(),
            ready(),
            call(2, "search_knowledge", json!({"query":"widget"})),
            call(
                3,
                "inspect_knowledge",
                json!({"source_id":"project:symlink-note"}),
            ),
        ],
        true,
    );
    assert!(
        !serde_json::to_string(&messages)
            .unwrap()
            .contains("outside-project-marker")
    );
    assert_eq!(messages[2]["result"]["isError"], true);
    let link = root.path().join("linked-project");
    std::os::unix::fs::symlink(root.path().join("project"), &link).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_lbc"))
        .args(["mcp", "--project"])
        .arg(link)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}

fn session_with_flags(
    root: &Path,
    messages: &[Value],
    project_only: bool,
    allow_write: bool,
) -> Vec<Value> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lbc"));
    command
        .args(["mcp", "--project"])
        .arg(root.join("project"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env_remove("LBC_CONFIG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if project_only {
        command.arg("--project-only");
    }
    if allow_write {
        command.arg("--allow-write");
    }
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for message in messages {
        writeln!(stdin, "{message}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn search_knowledge_returns_enriched_troubleshooting_and_omits_absent_optionals() {
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("project/.lbc/knowledge");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(
        store.join("ts-entry.md"),
        "---\nid: retry-timeout\ntitle: Fix retry timeout\nkind: troubleshooting\ntags: [network, retry]\nreferences: [builtin:rust-e0308]\nverification_status: recorded-check\nupdated_at_unix: 1700000000\n---\n# Fix retry timeout\n\n## Problem\n\nGateway retries timed out under load.\n\n## Solution\n\nUse exponential backoff with token=enriched-secret-value.\n\n## Verification\n\ncargo test retry_backoff\n",
    )
    .unwrap();
    std::fs::write(
        store.join("plain-note.md"),
        "---\nid: plain-alpha\ntitle: Plain alpha note\nkind: note\n---\n# Plain alpha note\n\nReference memo for alpha service.\n",
    )
    .unwrap();

    let messages = session(
        root.path(),
        &[
            initialize(),
            ready(),
            call(2, "search_knowledge", json!({"query":"retry timeout"})),
            call(3, "search_knowledge", json!({"query":"alpha service"})),
        ],
        true,
    );

    let ts = &messages[1]["result"]["structuredContent"]["results"][0];
    assert_eq!(ts["source_id"], "project:retry-timeout");
    assert_eq!(ts["source"], "project");
    assert_eq!(ts["title"], "Fix retry timeout");
    assert!(ts["excerpt"].is_string());
    assert!(ts["score"].is_number());
    assert!(ts["match_reason"].is_string());
    assert!(ts["ranking_reasons"].is_array());
    assert_eq!(ts["verification_status"], "recorded-check");
    assert_eq!(ts["kind"], "troubleshooting");
    assert_eq!(ts["tags"], json!(["network", "retry"]));
    assert_eq!(ts["references"], json!(["builtin:rust-e0308"]));
    assert_eq!(ts["updated_at_unix"], 1_700_000_000);
    assert_eq!(
        ts["troubleshooting"]["problem"],
        "Gateway retries timed out under load."
    );
    assert!(
        ts["troubleshooting"]["solution"]
            .as_str()
            .unwrap()
            .contains("exponential backoff")
    );
    assert!(
        !serde_json::to_string(ts)
            .unwrap()
            .contains("enriched-secret-value")
    );
    assert_eq!(
        ts["troubleshooting"]["recorded_verification"],
        "cargo test retry_backoff"
    );

    let plain = &messages[2]["result"]["structuredContent"]["results"][0];
    assert_eq!(plain["source_id"], "project:plain-alpha");
    assert_eq!(plain["kind"], "note");
    assert_eq!(plain["tags"], json!([]));
    assert_eq!(plain["references"], json!([]));
    assert!(plain.get("updated_at_unix").is_none());
    assert!(plain.get("troubleshooting").is_none());
}

#[test]
fn default_read_only_mode_rejects_write_and_list_tools() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("project")).unwrap();
    let messages = session(
        root.path(),
        &[
            initialize(),
            ready(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            call(
                3,
                "remember_knowledge",
                json!({"problem":"Socket hung","solution":"Restart socket"}),
            ),
            call(4, "list_knowledge", json!({})),
        ],
        true,
    );
    let tools = messages[1]["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["search_knowledge", "inspect_knowledge", "explain_error"]
    );
    assert_eq!(messages[2]["error"]["code"], -32602);
    assert_eq!(messages[3]["error"]["code"], -32602);
    assert!(!root.path().join("project/.lbc/knowledge").exists());
    assert!(!root.path().join("config").exists());
    assert!(!root.path().join("cache").exists());
}

#[test]
fn allow_write_remember_deduplicates_redacts_recalls_and_blocks_traversal() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("project")).unwrap();
    let count_md = || {
        std::fs::read_dir(root.path().join("project/.lbc/knowledge"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().and_then(|s| s.to_str()) == Some("md"))
            .count()
    };
    let messages = session_with_flags(
        root.path(),
        &[
            initialize(),
            ready(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            call(
                3,
                "remember_knowledge",
                json!({
                    "id": "pool-exhaustion",
                    "title": "Database pool exhaustion",
                    "problem": "Postgres connections hit max_connections with password=write-secret-123",
                    "cause": "Idle worker leaked connections",
                    "solution": "Set idle_timeout=30s and close pool cleanly",
                    "verification": "cargo test pool_cleanup",
                    "error_code": "ECONNREFUSED",
                    "tags": ["postgres", "pool"],
                    "references": ["builtin:rust-e0308", "https://example.invalid/runbook"]
                }),
            ),
            call(
                4,
                "search_knowledge",
                json!({"query":"pool exhaustion max_connections"}),
            ),
            call(
                5,
                "remember_knowledge",
                json!({
                    "title": "Database pool exhaustion",
                    "problem": "Postgres connections hit max_connections",
                    "solution": "Increase pool cap carefully"
                }),
            ),
        ],
        true,
        true,
    );

    let tools = messages[1]["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "search_knowledge",
            "inspect_knowledge",
            "explain_error",
            "remember_knowledge",
            "list_knowledge"
        ]
    );
    let remember_tool = tools
        .iter()
        .find(|t| t["name"] == "remember_knowledge")
        .unwrap();
    assert_eq!(remember_tool["annotations"]["readOnlyHint"], false);
    assert_eq!(remember_tool["annotations"]["destructiveHint"], false);
    assert_eq!(remember_tool["annotations"]["idempotentHint"], false);
    assert_eq!(remember_tool["annotations"]["openWorldHint"], false);
    let list_tool = tools
        .iter()
        .find(|t| t["name"] == "list_knowledge")
        .unwrap();
    assert_eq!(list_tool["annotations"]["readOnlyHint"], true);

    // 1. Initial save succeeds with metadata and secret redaction.
    let saved = &messages[2]["result"]["structuredContent"];
    assert_eq!(messages[2]["result"]["isError"], false, "{saved}");
    assert_eq!(saved["saved"], true);
    assert_eq!(saved["entry"]["source_id"], "project:pool-exhaustion");
    assert_eq!(saved["entry"]["verification_status"], "recorded-check");
    assert_eq!(saved["entry"]["error_code"], "ECONNREFUSED");
    assert_eq!(saved["entry"]["language"], "rust");
    assert_eq!(saved["entry"]["tool"], "cargo");
    assert_eq!(saved["entry"]["tags"], json!(["pool", "postgres", "rust"]));
    assert_eq!(saved["entry"]["references"], json!(["builtin:rust-e0308"]));
    let saved_file = std::fs::read_to_string(
        root.path()
            .join("project/.lbc/knowledge/pool-exhaustion.md"),
    )
    .unwrap();
    assert!(!saved_file.contains("write-secret-123"));
    assert!(saved_file.contains("https://example.invalid/runbook"));

    // 2. Immediate recall in the same session includes enriched troubleshooting fields.
    let recalled = &messages[3]["result"]["structuredContent"]["results"][0];
    assert_eq!(recalled["source_id"], "project:pool-exhaustion");
    assert_eq!(recalled["kind"], "troubleshooting");
    assert_eq!(recalled["verification_status"], "recorded-check");
    assert!(recalled["updated_at_unix"].is_number());
    assert!(
        recalled["troubleshooting"]["solution"]
            .as_str()
            .unwrap()
            .contains("idle_timeout=30s")
    );
    assert_eq!(
        recalled["troubleshooting"]["recorded_verification"],
        "cargo test pool_cleanup"
    );

    // 3. Duplicate guard blocks silent duplication when force_new is false.
    let dup = &messages[4]["result"]["structuredContent"];
    assert_eq!(messages[4]["result"]["isError"], false);
    assert_eq!(dup["saved"], false);
    assert_eq!(dup["reason"], "similar_knowledge_exists");
    assert_eq!(
        dup["similar_entries"][0]["source_id"],
        "project:pool-exhaustion"
    );
    assert_eq!(count_md(), 1);

    // 4. force_new=true saves a distinct second entry; collisions and traversal are rejected.
    let second = session_with_flags(
        root.path(),
        &[
            initialize(),
            ready(),
            call(
                2,
                "remember_knowledge",
                json!({
                    "title": "Database pool exhaustion follow-up",
                    "problem": "Postgres connections hit max_connections",
                    "solution": "Tune pool cap after profiling",
                    "force_new": true
                }),
            ),
            call(
                3,
                "remember_knowledge",
                json!({
                    "id": "pool-exhaustion",
                    "problem": "Different collision attempt",
                    "solution": "Should refuse overwrite",
                    "force_new": true
                }),
            ),
            call(
                4,
                "remember_knowledge",
                json!({"id":"../escape","problem":"p","solution":"s"}),
            ),
            call(
                5,
                "remember_knowledge",
                json!({"id":"a/b","problem":"p","solution":"s"}),
            ),
            call(
                6,
                "remember_knowledge",
                json!({"id":".hidden","problem":"p","solution":"s"}),
            ),
            call(
                7,
                "remember_knowledge",
                json!({"id":"a..b","problem":"p","solution":"s"}),
            ),
            call(
                8,
                "remember_knowledge",
                json!({"problem":"p","solution":"s","project":"../other"}),
            ),
        ],
        true,
        true,
    );

    let forced = &second[1]["result"]["structuredContent"];
    assert_eq!(second[1]["result"]["isError"], false);
    assert_eq!(forced["saved"], true);
    assert_ne!(forced["entry"]["source_id"], "project:pool-exhaustion");
    assert_eq!(count_md(), 2);

    // 5. Explicit existing ID collision and traversal/extra fields are rejected.
    for msg in &second[2..] {
        assert_eq!(msg["result"]["isError"], true, "{msg}");
    }
    assert!(
        std::fs::read_to_string(
            root.path()
                .join("project/.lbc/knowledge/pool-exhaustion.md")
        )
        .unwrap()
        .contains("idle_timeout=30s")
    );
    assert!(!root.path().join("escape.md").exists());
    assert!(!root.path().join("other").exists());
}

#[test]
fn allow_write_list_knowledge_filters_and_respects_project_only_scope() {
    let root = tempfile::tempdir().unwrap();
    let project_store = root.path().join("project/.lbc/knowledge");
    let user_store = root.path().join("data/lbc/notes");
    std::fs::create_dir_all(&project_store).unwrap();
    std::fs::create_dir_all(&user_store).unwrap();
    std::fs::write(
        project_store.join("a.md"),
        "---\nid: entry-a\ntitle: Entry A\nkind: troubleshooting\ntags: [Rust, IO]\nupdated_at_unix: 100\n---\n# Entry A\nbody a\n",
    )
    .unwrap();
    std::fs::write(
        project_store.join("b.md"),
        "---\nid: entry-b\ntitle: Entry B\nkind: note\ntags: [ops]\n---\n# Entry B\nbody b\n",
    )
    .unwrap();
    std::fs::write(
        user_store.join("u.md"),
        "---\nid: user-secret\ntitle: User Secret Note\nkind: note\ntags: [ops]\n---\n# User Secret\nuser-scope-marker\n",
    )
    .unwrap();

    let all_scope = session_with_flags(
        root.path(),
        &[
            initialize(),
            ready(),
            call(
                2,
                "list_knowledge",
                json!({"source":"project","kind":"troubleshooting","tag":"rust"}),
            ),
            call(3, "list_knowledge", json!({"tag":"ops","limit":1})),
            call(4, "list_knowledge", json!({"source":"builtin","limit":5})),
            call(5, "list_knowledge", json!({"limit":0})),
            call(6, "list_knowledge", json!({"limit":101})),
            call(7, "list_knowledge", json!({"kind":"invalid"})),
        ],
        false,
        true,
    );
    let filtered = &all_scope[1]["result"]["structuredContent"];
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["returned"], 1);
    assert_eq!(filtered["truncated"], false);
    assert_eq!(filtered["entries"][0]["source_id"], "project:entry-a");
    assert_eq!(filtered["entries"][0]["updated_at_unix"], 100);

    let limited = &all_scope[2]["result"]["structuredContent"];
    assert_eq!(limited["total"], 2);
    assert_eq!(limited["returned"], 1);
    assert_eq!(limited["truncated"], true);

    let builtins = &all_scope[3]["result"]["structuredContent"];
    assert!(builtins["entries"].as_array().unwrap().len() <= 5);
    assert!(
        builtins["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["source"] == "builtin")
    );
    assert_eq!(all_scope[4]["result"]["isError"], true);
    assert_eq!(all_scope[5]["result"]["isError"], true);
    assert_eq!(all_scope[6]["result"]["isError"], true);

    // Project-only mode hides user and builtin notes from list_knowledge and duplicate checks.
    let project_only = session_with_flags(
        root.path(),
        &[
            initialize(),
            ready(),
            call(2, "list_knowledge", json!({})),
            call(
                3,
                "remember_knowledge",
                json!({
                    "title": "User Secret Note",
                    "problem": "Local test problem",
                    "solution": "Local test solution"
                }),
            ),
        ],
        true,
        true,
    );
    let listed = &project_only[1]["result"]["structuredContent"];
    assert_eq!(listed["total"], 2);
    assert!(
        !serde_json::to_string(listed)
            .unwrap()
            .contains("user-secret")
    );
    assert_eq!(
        project_only[2]["result"]["structuredContent"]["saved"],
        true
    );
}
