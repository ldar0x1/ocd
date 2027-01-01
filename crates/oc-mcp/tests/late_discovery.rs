//! A stdio server whose discovery answer comes too late gets a fresh process (2.7.0, #70483), ported from upstream's
//! `fixture/late-discovery.ts` rows in `core/test/mcp/quirks.test.ts`. In a file of its own because it shortens the
//! process-wide probe timeout.

use std::io::{BufRead, Write};
use std::sync::atomic::Ordering;
use std::time::Duration;

use indexmap::IndexMap;
use oc_mcp::{ManagerOptions, McpManager, McpPool, ServerConfig, Status};
use serde_json::{Value, json};

/// The fixture: a server that answers `server/discover` only after the probe has given up, and logs each handshake it
/// receives. `private` and `shared` tell a connection that declares roots from a pooled one.
#[test]
fn late_discovery_entry() {
    let Ok(log) = std::env::var("OC_MCP_LATE_LOG") else { return };
    let mode = std::env::var("OC_MCP_LATE_MODE").unwrap();
    // Auto faces a slow startup on every spawn. Pinned discovery misses only the first reply.
    let silent = mode == "pinned" && !std::path::Path::new(&log).exists();
    if mode != "pinned" {
        std::thread::sleep(Duration::from_millis(400));
    }
    let supported = if mode == "dual" { json!(["2026-07-28", "2025-11-25"]) } else { json!(["2026-07-28"]) };
    let record = |line: &str| {
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&log).unwrap();
        writeln!(file, "{line}").unwrap();
    };
    let reply = |message: Value| {
        // libtest printed "test <name> ... " without a newline, so every message starts its own line.
        let mut stdout = std::io::stdout();
        stdout.write_all(format!("\n{message}\n").as_bytes()).unwrap();
        stdout.flush().unwrap();
    };
    let mut discovered = false;
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(request) = serde_json::from_str::<Value>(&line) else { continue };
        let id = request["id"].clone();
        match request["method"].as_str() {
            Some("server/discover") => {
                discovered = true;
                let capabilities = &request["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"];
                record(if capabilities.get("roots").is_some() { "private" } else { "shared" });
                if !silent {
                    reply(json!({"jsonrpc": "2.0", "id": id, "result": {
                        "resultType": "complete",
                        "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "late", "version": "1.0.0"}},
                        "supportedVersions": supported,
                        "capabilities": {},
                    }}));
                }
            }
            Some("initialize") => {
                record("initialize");
                let requested = request["params"]["protocolVersion"].clone();
                if mode == "dual" && !discovered {
                    reply(json!({"jsonrpc": "2.0", "id": id, "result": {
                        "protocolVersion": requested, "capabilities": {}, "serverInfo": {"name": "late", "version": "1.0.0"},
                    }}));
                    continue;
                }
                // The Go SDK counts discovery as the connection's initialize.
                let error = if mode == "dual" {
                    json!({"code": -32603, "message": "duplicate \"initialize\" received"})
                } else {
                    json!({"code": -32022, "message": "Unsupported protocol version", "data": {"supported": supported, "requested": requested}})
                };
                reply(json!({"jsonrpc": "2.0", "id": id, "error": error}));
            }
            _ => {}
        }
    }
    std::process::exit(0);
}

#[tokio::test]
async fn a_stdio_server_gets_a_fresh_process_after_missing_discovery() {
    if std::env::var("OC_MCP_LATE_LOG").is_ok() {
        return;
    }
    oc_mcp::connection::PROBE_TIMEOUT_MS.store(50, Ordering::Relaxed);
    let cases: [(&str, &str, bool, &[&str]); 5] = [
        ("modern", "auto", false, &["private", "initialize", "private"]),
        ("modern", "auto", true, &["shared", "initialize", "private", "initialize", "private"]),
        ("dual", "auto", false, &["private", "initialize", "initialize"]),
        ("dual", "auto", true, &["shared", "initialize", "private", "initialize", "initialize"]),
        ("pinned", "2026-07-28", false, &["private", "private"]),
    ];
    for (mode, protocol, pool, expected) in cases {
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("handshakes");
        let manager = McpManager::new(ManagerOptions {
            directory: root.path().to_path_buf(),
            pool: Some(McpPool::new()),
            ..Default::default()
        });
        let exe = std::env::current_exe().unwrap().display().to_string();
        let config: ServerConfig = serde_json::from_value(json!({
            "type": "local",
            "command": [exe, "late_discovery_entry", "--exact", "--nocapture", "--test-threads=1"],
            "environment": {"OC_MCP_LATE_LOG": log.display().to_string(), "OC_MCP_LATE_MODE": mode},
            "protocol": protocol,
            "pool": pool,
            // Pinned waits this out once for its missed reply. The rest never do, so they leave room for a slow start.
            "timeout": {"startup": if mode == "pinned" { 5_000 } else { 30_000 }},
        }))
        .unwrap();
        manager.set_servers(IndexMap::from([("fixture".to_string(), config)])).await;
        let _ = tokio::time::timeout(Duration::from_secs(90), manager.wait_ready("fixture")).await.expect("settled");
        assert_eq!(manager.status("fixture"), Some(Status::Connected), "{mode}, pool: {pool}");
        let seen = std::fs::read_to_string(&log).unwrap();
        assert_eq!(seen.lines().collect::<Vec<_>>(), expected, "{mode}, pool: {pool}");
        manager.shutdown().await;
    }
}
