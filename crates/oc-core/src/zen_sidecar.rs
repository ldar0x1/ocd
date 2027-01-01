//! Bun sidecar for anonymous Zen free requests (`oc_ai::ZenProxyResolver`): Zen only serves
//! free models to a genuine OpenCode (Bun) transport, so ocd, whose inference transport is
//! rustls, sends `public`-key requests to `opencode.ai` through a tiny Bun process it spawns
//! lazily (the same pinned Bun the plugin host downloads; see `zen_sidecar.js`). Idle cost is
//! that one ~15 MB Bun process, started on the first free-model request and kept for the
//! server's lifetime; a failed start falls back to the direct connection.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;

use oc_util::Global;

/// The sidecar script (`zen_sidecar.js`, next to this module; written to `<bin>` at spawn).
const SCRIPT: &str = include_str!("zen_sidecar.js");
const READY_PREFIX: &str = "OCD_ZEN_PROXY_READY ";
const START_TIMEOUT: Duration = Duration::from_secs(15);

struct Running {
    child: tokio::process::Child,
    /// Kept open for the child's lifetime (its EOF is one of the child's exit signals; the
    /// child also polls for its parent disappearing because `process::exit` closures here
    /// never run destructors).
    _stdin: tokio::process::ChildStdin,
    url: String,
}

/// Lazily-started Bun sidecar holder. One per server process (held by the runner's client via
/// the resolver arc; the child is killed when this drops and exits with the parent regardless).
pub struct ZenSidecar {
    global: Arc<Global>,
    running: Mutex<Option<Running>>,
}

impl ZenSidecar {
    pub fn new(global: Arc<Global>) -> Arc<Self> {
        Arc::new(Self { global, running: Mutex::new(None) })
    }

    async fn ensure(&self) -> Option<String> {
        let mut running = self.running.lock().await;
        if let Some(current) = running.as_mut() {
            if matches!(current.child.try_wait(), Ok(None)) {
                return Some(current.url.clone());
            }
            // The sidecar died (crash or its parent-exit tripwire): forget it and respawn below.
            *running = None;
        }
        let spawned = self.spawn().await;
        if let Some((child, stdin, url)) = spawned {
            *running = Some(Running { child, _stdin: stdin, url: url.clone() });
            Some(url)
        } else {
            None
        }
    }

    async fn spawn(&self) -> Option<(tokio::process::Child, tokio::process::ChildStdin, String)> {
        let bun = match oc_plugin::bun::BunResolver::new(self.global.bin.clone()).resolve().await {
            Ok(path) => path,
            Err(error) => {
                tracing::warn!(%error, "zen sidecar: bun unavailable");
                return None;
            }
        };
        let script = self.global.bin.join("ocd-zen-proxy.js");
        if std::fs::read_to_string(&script).ok().as_deref() != Some(SCRIPT) {
            if let Some(dir) = script.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(error) = std::fs::write(&script, SCRIPT) {
                tracing::warn!(%error, "zen sidecar: cannot write script");
                return None;
            }
        }
        let mut command = Command::new(bun);
        command
            .arg(&script)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                tracing::warn!(%error, "zen sidecar: cannot spawn bun");
                return None;
            }
        };
        let stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if !line.is_empty() {
                        tracing::warn!(target: "ocd_zen_sidecar", "{line}");
                    }
                }
            });
        }
        let mut lines = BufReader::new(stdout).lines();
        let ready = match tokio::time::timeout(START_TIMEOUT, lines.next_line()).await {
            Ok(Ok(Some(line))) => line,
            _ => {
                tracing::warn!("zen sidecar: no readiness line from bun");
                let _ = child.kill().await;
                return None;
            }
        };
        let port: u16 = ready.strip_prefix(READY_PREFIX)?.trim().parse().ok()?;
        let url = format!("http://127.0.0.1:{port}");
        tracing::info!(%url, "zen sidecar started");
        Some((child, stdin, url))
    }
}

#[async_trait]
impl oc_ai::ZenProxyResolver for ZenSidecar {
    async fn zen_proxy_url(&self) -> Option<String> {
        self.ensure().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_carries_the_contract() {
        // The readiness line and the loopback target override are the Rust side's contract.
        assert!(SCRIPT.contains(READY_PREFIX.trim_end()));
        assert!(SCRIPT.contains("OCD_ZEN_PROXY_TARGET"));
        assert!(SCRIPT.contains("https://opencode.ai"));
        // Bun's default 10s idle timeout would sever a streamed response whose
        // generation pauses longer than that between chunks.
        assert!(SCRIPT.contains("idleTimeout: 0"));
    }
}
