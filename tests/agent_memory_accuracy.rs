use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use librarycube::{
    answer,
    config::settings::{OutputConfig, ScannerConfig},
    diagnostics,
    knowledge::retrieval::{CachedRetrievalStore, RetrievalScope, retrieve_with_scope},
};
use serde_json::{Value, json};

fn write_note(root: &Path, id: &str, metadata: &str, body: &str) {
    let dir = root.join(".lbc/knowledge");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(format!("{id}.md")),
        format!("---\nid: {id}\n{metadata}---\n{body}\n"),
    )
    .unwrap();
}

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn spawn(root: &Path, project_dir: &str, project_only: bool, allow_write: bool) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lbc"));
        command
            .args(["mcp", "--project"])
            .arg(root.join(project_dir))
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
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut client = Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        let init = client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "agent-memory-accuracy", "version": "1"}
            }),
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
        client.notify("notifications/initialized");
        client
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        writeln!(self.stdin, "{payload}").unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        let bytes = self.stdout.read_line(&mut line).unwrap();
        assert!(bytes > 0, "MCP server closed stdout unexpectedly");
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], id);
        response
    }

    fn notify(&mut self, method: &str) {
        let payload = json!({"jsonrpc":"2.0","method":method});
        writeln!(self.stdin, "{payload}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }

    fn close(self) {
        drop(self.stdin);
        let output = self.child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "MCP server exited with error: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn camelcase_snake_case_and_dotted_symbol_recall() {
    let home = tempfile::tempdir().unwrap();
    write_note(
        home.path(),
        "token-refresh",
        "title: Handle TokenRefreshError in auth client\nkind: troubleshooting\n",
        "# Handle TokenRefreshError\n\n## Problem\n\nAuth middleware raised TokenRefreshError after clock skew.\n\n## Solution\n\nSync system clock and retry token refresh once with jitter.\n",
    );
    write_note(
        home.path(),
        "pool-exhausted",
        "title: Resolve connection_pool_exhausted stalls\nkind: troubleshooting\n",
        "# Resolve connection_pool_exhausted\n\n## Problem\n\nWorkers fail with connection_pool_exhausted under bursts.\n\n## Solution\n\nCap concurrent jobs and release pooled clients on drop.\n",
    );
    write_note(
        home.path(),
        "broken-pipe",
        "title: Ignore client disconnect BrokenPipe errors\nkind: troubleshooting\n",
        "# BrokenPipe handling\n\n## Problem\n\nStreaming handler logs std::io::ErrorKind::BrokenPipe when clients abort.\n\n## Solution\n\nMap BrokenPipe to a debug log instead of an alert.\n",
    );

    let mut store = CachedRetrievalStore::new(home.path(), RetrievalScope::Project).unwrap();
    for (query, expected) in [
        ("TokenRefreshError", "project:token-refresh"),
        ("token refresh", "project:token-refresh"),
        ("connection_pool_exhausted", "project:pool-exhausted"),
        ("connection pool", "project:pool-exhausted"),
        ("std::io::ErrorKind::BrokenPipe", "project:broken-pipe"),
        ("BrokenPipe", "project:broken-pipe"),
    ] {
        let single =
            retrieve_with_scope(home.path(), query, "en", RetrievalScope::Project).unwrap();
        assert_eq!(
            single.results.first().map(|r| r.source_id.as_str()),
            Some(expected),
            "single-shot mismatch for query {query:?}"
        );
        let cached = store.retrieve(query, "en").unwrap();
        assert_eq!(
            cached.results.first().map(|r| r.source_id.as_str()),
            Some(expected),
            "cached store mismatch for query {query:?}"
        );
    }
}

#[test]
fn thai_and_english_mixed_developer_queries_rank_relevant_note_top_one() {
    let home = tempfile::tempdir().unwrap();
    write_note(
        home.path(),
        "th-async-lock",
        "title: Fix async Mutex deadlock\ntitle_th: แก้ deadlock จาก Mutex ใน async\nkind: troubleshooting\ntags: [rust, tokio, mutex]\n",
        "# Fix async Mutex deadlock\n\n## Problem\n\nถือ std::sync::Mutex guard ข้ามจุด .await ใน tokio task ทำให้ deadlock\n\n## Solution\n\nปล่อย lock ก่อนเรียก .await หรือใช้ tokio::sync::Mutex\n",
    );
    write_note(
        home.path(),
        "th-docker-port",
        "title: Fix Docker port 5432 conflict\ntitle_th: Docker พอร์ต 5432 ถูกใช้งานแล้ว\nkind: troubleshooting\ntags: [docker, postgres]\n",
        "# Fix Docker port 5432 conflict\n\n## Problem\n\nเปิด container postgres ไม่ได้เพราะพอร์ต 5432 ซ้ำกับเครื่องโฮสต์\n\n## Solution\n\nเปลี่ยน host port เป็น 5433:5432 หรือหยุด postgres บนเครื่อง\n",
    );
    write_note(
        home.path(),
        "th-jwt-expired",
        "title: Handle expired JWT refresh flow\ntitle_th: แก้ JWT หมดอายุและ refresh token\nkind: troubleshooting\ntags: [auth, jwt]\n",
        "# Handle expired JWT refresh flow\n\n## Problem\n\nผู้ใช้งานหลุดออกจากระบบเมื่อ JWT access token หมดอายุ\n\n## Solution\n\nเรียก endpoint /auth/refresh ก่อนส่งคำขอซ้ำเพียงครั้งเดียว\n",
    );

    for (query, expected) in [
        (
            "tokio Mutex deadlock ข้าม await แก้ยังไง",
            "project:th-async-lock",
        ),
        (
            "Docker พอร์ต 5432 ซ้ำเปิด postgres ไม่ได้",
            "project:th-docker-port",
        ),
        (
            "JWT access token หมดอายุ refresh ยังไง",
            "project:th-jwt-expired",
        ),
    ] {
        let report =
            retrieve_with_scope(home.path(), query, "th", RetrievalScope::Project).unwrap();
        assert_eq!(
            report.results.first().map(|r| r.source_id.as_str()),
            Some(expected),
            "query {query:?} returned {:?}",
            report
                .results
                .iter()
                .map(|r| (&r.source_id, r.score))
                .collect::<Vec<_>>()
        );
    }

    // An unrelated Thai note query sharing only generic words must not return the notes above.
    let unrelated = answer::answer_with_scope(
        "CSS grid จัดหน้าไม่ตรง แก้ยังไง",
        home.path(),
        &OutputConfig::default(),
        &ScannerConfig::default(),
        RetrievalScope::Project,
    )
    .unwrap();
    assert_eq!(unrelated.answer_status, "no_adequate_match");
    assert!(unrelated.passages.is_empty());
}

#[test]
fn hard_negative_near_miss_queries_abstain_instead_of_hallucinating() {
    let home = tempfile::tempdir().unwrap();
    write_note(
        home.path(),
        "port-conflict",
        "title: Local server port conflict\nerror_code: EADDRINUSE\ntags: [port, error, connection]\n",
        "# Local server port conflict\n\nRestart the listener or pick another port when EADDRINUSE occurs.\n",
    );
    write_note(
        home.path(),
        "async-import-lock",
        "title: Async lock import timeout\ntags: [async, lock, import, timeout]\n",
        "# Async lock import timeout\n\nAvoid holding an import lock inside an async coroutine with a tight timeout.\n",
    );

    let mut client = McpClient::spawn(home.path(), ".", true, false);
    for query in [
        "error E0999 port connection timeout",
        "TS9999 async import type error",
        "ERR_CUSTOM_UNKNOWN lock timeout",
        "Kubernetes CrashLoopBackOff readiness probe timeout",
        "Java NullPointerException in Spring async bean import",
    ] {
        let answered = answer::answer_with_scope(
            query,
            home.path(),
            &OutputConfig::default(),
            &ScannerConfig::default(),
            RetrievalScope::Project,
        )
        .unwrap();
        assert_eq!(
            answered.answer_status, "no_adequate_match",
            "expected abstention for {query:?}, got {:?}",
            answered.passages
        );
        assert!(answered.passages.is_empty());

        let response = client.call_tool("search_knowledge", json!({"query": query}));
        assert_eq!(response["result"]["isError"], false);
        assert!(
            response["result"]["structuredContent"]["results"]
                .as_array()
                .unwrap()
                .is_empty(),
            "MCP should abstain for {query:?}, got {response}"
        );
    }
    client.close();
}

#[test]
fn verification_status_and_freshness_break_exact_relevance_ties() {
    let home = tempfile::tempdir().unwrap();
    write_note(
        home.path(),
        "a-unverified",
        "title: Queue retry tuning\nverification_status: unverified\nupdated_at_unix: 3000000\n",
        "# Queue retry tuning\n\nRetry queue deliveries with exponential backoff.\n",
    );
    write_note(
        home.path(),
        "m-user-reported",
        "title: Queue retry tuning\nverification_status: user-reported\nupdated_at_unix: 2000000\n",
        "# Queue retry tuning\n\nRetry queue deliveries with exponential backoff.\n",
    );
    write_note(
        home.path(),
        "z-recorded",
        "title: Queue retry tuning\nverification_status: recorded-check\nupdated_at_unix: 1000000\n",
        "# Queue retry tuning\n\nRetry queue deliveries with exponential backoff.\n",
    );
    let verification_report = retrieve_with_scope(
        home.path(),
        "queue retry tuning",
        "en",
        RetrievalScope::Project,
    )
    .unwrap();
    let ids: Vec<_> = verification_report
        .results
        .iter()
        .map(|r| r.source_id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "project:z-recorded",
            "project:m-user-reported",
            "project:a-unverified"
        ]
    );

    let freshness_home = tempfile::tempdir().unwrap();
    write_note(
        freshness_home.path(),
        "a-older",
        "title: Cache warm strategy\nverification_status: recorded-check\nupdated_at_unix: 1000000\n",
        "# Cache warm strategy\n\nWarm cache keys during startup.\n",
    );
    write_note(
        freshness_home.path(),
        "z-newer",
        "title: Cache warm strategy\nverification_status: recorded-check\nupdated_at_unix: 2000000\n",
        "# Cache warm strategy\n\nWarm cache keys during startup.\n",
    );
    let freshness_report = retrieve_with_scope(
        freshness_home.path(),
        "cache warm strategy",
        "en",
        RetrievalScope::Project,
    )
    .unwrap();
    let freshness_ids: Vec<_> = freshness_report
        .results
        .iter()
        .map(|r| r.source_id.as_str())
        .collect();
    assert_eq!(freshness_ids, ["project:z-newer", "project:a-older"]);
}

#[test]
fn knowledge_graph_references_resolve_to_related_ids_in_mcp() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    write_note(
        &project,
        "auth-root",
        "title: Auth session invalidation\nkind: troubleshooting\nreferences: [project:token-rotation, project:missing-note, project:auth-root, project:token-rotation, project:old-policy]\n",
        "# Auth session invalidation\n\n## Problem\n\nSessions remain active after password reset.\n\n## Solution\n\nRevoke refresh tokens using token-rotation.\n",
    );
    write_note(
        &project,
        "token-rotation",
        "title: Refresh token rotation flow\nkind: note\n",
        "# Refresh token rotation flow\n\nRotate refresh tokens on every exchange.\n",
    );
    write_note(
        &project,
        "old-policy",
        "title: Old session policy\nkind: note\n",
        "# Old session policy\n\nDeprecated policy.\n",
    );
    write_note(
        &project,
        "new-policy",
        "title: New session policy\nkind: note\noverrides: project:old-policy\n",
        "# New session policy\n\nCurrent policy.\n",
    );
    write_note(
        &project,
        "broken-only",
        "title: Isolated broken link memo\nkind: note\nreferences: [project:does-not-exist, project:broken-only]\n",
        "# Isolated broken link memo\n\nContains only invalid or self references.\n",
    );

    let mut client = McpClient::spawn(root.path(), "project", true, false);
    let search = client.call_tool(
        "search_knowledge",
        json!({"query": "auth session invalidation"}),
    );
    let top = &search["result"]["structuredContent"]["results"][0];
    assert_eq!(top["source_id"], "project:auth-root");
    assert_eq!(top["related_ids"], json!(["project:token-rotation"]));

    let inspected = client.call_tool(
        "inspect_knowledge",
        json!({"source_id": "project:auth-root"}),
    );
    assert_eq!(
        inspected["result"]["structuredContent"]["related_ids"],
        json!(["project:token-rotation"])
    );

    let broken = client.call_tool(
        "search_knowledge",
        json!({"query": "isolated broken link memo"}),
    );
    assert_eq!(
        broken["result"]["structuredContent"]["results"][0]["source_id"],
        "project:broken-only"
    );
    assert!(
        broken["result"]["structuredContent"]["results"][0]
            .get("related_ids")
            .is_none()
    );
    client.close();
}

#[test]
fn project_override_and_source_priority_shadow_lower_tiers_in_mcp() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    let user_notes = root.path().join("data/lbc/notes");
    fs::create_dir_all(&user_notes).unwrap();
    fs::write(
        user_notes.join("shared-eviction.md"),
        "---\nid: shared-eviction\ntitle: Cache eviction policy\n---\n# Cache eviction policy\n\nGlobal LRU cache eviction policy.\n",
    )
    .unwrap();
    write_note(
        &project,
        "local-eviction",
        "title: Cache eviction policy\n",
        "# Cache eviction policy\n\nProject LFU cache eviction policy.\n",
    );
    write_note(
        &project,
        "custom-e0308",
        "title: Custom project E0308 rule\nerror_code: E0308\noverrides: builtin:rust-e0308\n",
        "# Custom project E0308 rule\n\nConvert explicit DTO types at the boundary.\n",
    );

    let mut client = McpClient::spawn(root.path(), "project", false, true);
    let eviction = client.call_tool(
        "search_knowledge",
        json!({"query": "cache eviction policy"}),
    );
    let eviction_ids: Vec<_> = eviction["result"]["structuredContent"]["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["source_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        eviction_ids,
        ["project:local-eviction", "user:shared-eviction"]
    );

    let e0308 = client.call_tool("search_knowledge", json!({"query": "E0308"}));
    let e0308_ids: Vec<_> = e0308["result"]["structuredContent"]["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["source_id"].as_str().unwrap())
        .collect();
    assert_eq!(e0308_ids, ["project:custom-e0308"]);

    let listed = client.call_tool("list_knowledge", json!({"limit": 100}));
    let listed_ids: Vec<_> = listed["result"]["structuredContent"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["source_id"].as_str().unwrap())
        .collect();
    assert!(listed_ids.contains(&"project:custom-e0308"));
    assert!(!listed_ids.contains(&"builtin:rust-e0308"));

    let overridden = client.call_tool(
        "inspect_knowledge",
        json!({"source_id": "builtin:rust-e0308"}),
    );
    assert_eq!(overridden["result"]["isError"], true);
    client.close();
}

#[test]
fn mcp_end_to_end_agent_memory_lifecycle_with_allow_write() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    write_note(
        &project,
        "hmac-docs",
        "title: HMAC secret rotation guide\nkind: note\ntags: [webhook, security]\n",
        "# HMAC secret rotation guide\n\nKeep previous webhook signing key during overlap window.\n",
    );

    let mut client = McpClient::spawn(root.path(), "project", true, true);

    // 1. Search miss before memory exists.
    let miss = client.call_tool(
        "search_knowledge",
        json!({"query": "webhook signature mismatch"}),
    );
    assert!(
        miss["result"]["structuredContent"]["results"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // 2. Save solved incident with troubleshooting details, tags, and reference.
    let save = client.call_tool(
        "remember_knowledge",
        json!({
            "id": "webhook-sig-mismatch",
            "title": "Fix webhook signature mismatch",
            "problem": "Incoming Stripe webhook signature mismatch after body parser middleware",
            "cause": "JSON parser mutated raw whitespace before HMAC verification",
            "solution": "Compute HMAC-SHA256 over the raw request bytes before JSON decoding",
            "verification": "cargo test webhook_hmac_raw_body",
            "tags": ["webhook", "hmac"],
            "references": ["project:hmac-docs"]
        }),
    );
    assert_eq!(save["result"]["isError"], false, "{save}");
    assert_eq!(save["result"]["structuredContent"]["saved"], true);
    assert_eq!(
        save["result"]["structuredContent"]["entry"]["source_id"],
        "project:webhook-sig-mismatch"
    );

    // 3. Immediate recall in the same session returns full solution in 1 round-trip.
    let hit = client.call_tool(
        "search_knowledge",
        json!({"query": "webhook signature mismatch"}),
    );
    let top = &hit["result"]["structuredContent"]["results"][0];
    assert_eq!(top["source_id"], "project:webhook-sig-mismatch");
    assert_eq!(top["kind"], "troubleshooting");
    assert_eq!(top["verification_status"], "recorded-check");
    assert_eq!(top["related_ids"], json!(["project:hmac-docs"]));
    assert_eq!(top["references"], json!(["project:hmac-docs"]));
    assert!(top["updated_at_unix"].is_number());
    assert!(
        top["troubleshooting"]["solution"]
            .as_str()
            .unwrap()
            .contains("raw request bytes")
    );
    assert_eq!(
        top["troubleshooting"]["recorded_verification"],
        "cargo test webhook_hmac_raw_body"
    );

    // 4. Duplicate attempt is blocked with similar_knowledge_exists.
    let dup = client.call_tool(
        "remember_knowledge",
        json!({
            "title": "Fix webhook signature mismatch",
            "problem": "Incoming webhook signature mismatch after JSON middleware",
            "solution": "Verify raw payload bytes"
        }),
    );
    assert_eq!(dup["result"]["structuredContent"]["saved"], false);
    assert_eq!(
        dup["result"]["structuredContent"]["reason"],
        "similar_knowledge_exists"
    );
    assert_eq!(
        dup["result"]["structuredContent"]["similar_entries"][0]["source_id"],
        "project:webhook-sig-mismatch"
    );

    // 5. list_knowledge filters accurately by tag and kind.
    let listed = client.call_tool(
        "list_knowledge",
        json!({"tag": "hmac", "kind": "troubleshooting"}),
    );
    assert_eq!(listed["result"]["structuredContent"]["total"], 1);
    assert_eq!(
        listed["result"]["structuredContent"]["entries"][0]["source_id"],
        "project:webhook-sig-mismatch"
    );
    client.close();
}

#[test]
fn live_mcp_session_invalidates_cache_after_external_file_edit() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    write_note(
        &project,
        "live",
        "title: Live reload marker\nkind: troubleshooting\n",
        "# Live reload marker\n\n## Problem\n\nLive reload marker issue.\n\n## Solution\n\nversion-one-fix\n",
    );

    let mut client = McpClient::spawn(root.path(), "project", true, false);
    let first = client.call_tool("search_knowledge", json!({"query": "live reload marker"}));
    assert_eq!(
        first["result"]["structuredContent"]["results"][0]["troubleshooting"]["solution"],
        "version-one-fix"
    );

    // Externally rewrite the Markdown file while the MCP server stays alive.
    write_note(
        &project,
        "live",
        "title: Live reload marker\nkind: troubleshooting\n",
        "# Live reload marker\n\n## Problem\n\nLive reload marker issue.\n\n## Solution\n\nversion-two-updated-solution-after-edit\n",
    );
    let second = client.call_tool("search_knowledge", json!({"query": "live reload marker"}));
    assert_eq!(
        second["result"]["structuredContent"]["results"][0]["troubleshooting"]["solution"],
        "version-two-updated-solution-after-edit"
    );

    // Externally create a brand new memory file while the session is still open.
    write_note(
        &project,
        "live-added",
        "title: Newly dropped external memo\n",
        "# Newly dropped external memo\n\nzircon-external-token\n",
    );
    let added = client.call_tool(
        "search_knowledge",
        json!({"query": "zircon-external-token"}),
    );
    assert_eq!(
        added["result"]["structuredContent"]["results"][0]["source_id"],
        "project:live-added"
    );
    client.close();
}

#[test]
fn multi_error_noisy_log_retrieves_matching_error_not_path_keywords() {
    let home = tempfile::tempdir().unwrap();
    write_note(
        home.path(),
        "sqlite-locked",
        "title: Fix sqlite3 OperationalError database is locked\nkind: troubleshooting\nlanguage: python\nerror_code: OperationalError\ntags: [sqlite, python, database]\n",
        "# Fix sqlite3 OperationalError database is locked\n\n## Problem\n\nsqlite3.OperationalError: database is locked during concurrent writes.\n\n## Solution\n\nEnable WAL mode and set busy_timeout.\n",
    );
    write_note(
        home.path(),
        "billing-jwt",
        "title: Billing JWT token rotation\nkind: note\ntags: [billing, jwt, auth]\n",
        "# Billing JWT token rotation\n\nRotate billing auth JWT signing keys monthly.\n",
    );
    write_note(
        home.path(),
        "docker-compose-migration",
        "title: Docker compose migration ordering\nkind: note\ntags: [docker, compose, migration]\n",
        "# Docker compose migration ordering\n\nRun migration container before starting web worker.\n",
    );

    let noisy_log = "\
Traceback (most recent call last):
  File \"/app/services/billing/auth_jwt/docker_compose_migration_helper.py\", line 142, in sync_records
    docker_migration_cursor.execute(sql_stmt, params)
sqlite3.OperationalError: database is locked
";
    let report =
        retrieve_with_scope(home.path(), noisy_log, "en", RetrievalScope::Project).unwrap();
    assert_eq!(
        report.results.first().map(|r| r.source_id.as_str()),
        Some("project:sqlite-locked"),
        "expected sqlite-locked Top-1, got {:?}",
        report
            .results
            .iter()
            .map(|r| (&r.source_id, r.score))
            .collect::<Vec<_>>()
    );

    let explained = diagnostics::explain_with_scope(
        noisy_log,
        home.path(),
        &ScannerConfig::default(),
        RetrievalScope::Project,
    )
    .unwrap();
    assert_eq!(
        explained.knowledge.first().map(|r| r.source_id.as_str()),
        Some("project:sqlite-locked")
    );
}

#[test]
fn cross_project_isolation_prevents_memory_leakage() {
    let root = tempfile::tempdir().unwrap();
    let alpha = root.path().join("alpha");
    let beta = root.path().join("beta");
    let user_notes = root.path().join("data/lbc/notes");
    fs::create_dir_all(&user_notes).unwrap();
    write_note(
        &alpha,
        "deploy-token",
        "title: Deployment token rotation\n",
        "# Deployment token rotation\n\nalpha-only-marker-771\n",
    );
    write_note(
        &beta,
        "deploy-token",
        "title: Deployment token rotation\n",
        "# Deployment token rotation\n\nbeta-only-marker-992\n",
    );
    fs::write(
        user_notes.join("shared-deploy.md"),
        "---\nid: shared-deploy\ntitle: Deployment token rotation\n---\n# Deployment token rotation\n\nshared-user-marker-555\n",
    )
    .unwrap();

    for (project, own_marker, foreign_marker) in [
        ("alpha", "alpha-only-marker-771", "beta-only-marker-992"),
        ("beta", "beta-only-marker-992", "alpha-only-marker-771"),
    ] {
        // Project-only scope: strictly own project.
        let mut isolated = McpClient::spawn(root.path(), project, true, false);
        let resp = isolated.call_tool(
            "search_knowledge",
            json!({"query": "deployment token rotation"}),
        );
        let text = serde_json::to_string(&resp).unwrap();
        assert!(text.contains(own_marker), "{project}: {text}");
        assert!(!text.contains(foreign_marker), "{project}: {text}");
        assert!(
            !text.contains("shared-user-marker-555"),
            "{project}: {text}"
        );
        isolated.close();

        // Default scope: own project ranked above shared user store; still never sees sibling.
        let mut full = McpClient::spawn(root.path(), project, false, false);
        let resp = full.call_tool(
            "search_knowledge",
            json!({"query": "deployment token rotation"}),
        );
        let results = resp["result"]["structuredContent"]["results"]
            .as_array()
            .unwrap();
        assert_eq!(results[0]["source_id"], "project:deploy-token");
        let text = serde_json::to_string(&resp).unwrap();
        assert!(text.contains(own_marker), "{project}: {text}");
        assert!(text.contains("shared-user-marker-555"), "{project}: {text}");
        assert!(!text.contains(foreign_marker), "{project}: {text}");
        full.close();
    }
}

#[test]
fn cached_retrieval_store_matches_single_shot_and_invalidates_on_delete() {
    let home = tempfile::tempdir().unwrap();
    write_note(
        home.path(),
        "ephemeral",
        "title: Ephemeral retry note\nkind: note\n",
        "# Ephemeral retry note\n\nephemeral-cobalt-token\n",
    );
    let mut store = CachedRetrievalStore::new(home.path(), RetrievalScope::Project).unwrap();
    let cached_before = store.retrieve("ephemeral-cobalt-token", "en").unwrap();
    let single_before = retrieve_with_scope(
        home.path(),
        "ephemeral-cobalt-token",
        "en",
        RetrievalScope::Project,
    )
    .unwrap();
    assert_eq!(
        cached_before
            .results
            .iter()
            .map(|r| (&r.source_id, r.score))
            .collect::<Vec<_>>(),
        single_before
            .results
            .iter()
            .map(|r| (&r.source_id, r.score))
            .collect::<Vec<_>>()
    );
    assert_eq!(cached_before.results[0].source_id, "project:ephemeral");

    fs::remove_file(home.path().join(".lbc/knowledge/ephemeral.md")).unwrap();
    let cached_after = store.retrieve("ephemeral-cobalt-token", "en").unwrap();
    assert!(cached_after.results.is_empty());
}
