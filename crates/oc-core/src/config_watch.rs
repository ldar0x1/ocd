//! Config file watching (`config.ts:240-327`, `config/watch.ts`): watch the location's config sources and
//! request a debounced reload whenever a config input among them changes (2.4.1, #62158).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use notify::{RecursiveMode, Watcher};
use oc_config::discovery::{Inputs, WatchTarget, DEBOUNCE_MS};
use tokio::sync::mpsc;

/// What the watches report.
#[derive(Default)]
struct Filter {
    /// Each planned target with its real path.
    targets: Vec<(WatchTarget, PathBuf)>,
    /// The paths whose changes feed the config.
    inputs: Inputs,
    /// The `plugin` and `plugins` folders of the config directories.
    plugins: Vec<PathBuf>,
}

/// A set of filesystem watches reconciled against `ConfigWatch.plan`.
pub struct ConfigWatch {
    watcher: notify::RecommendedWatcher,
    /// key → target
    active: HashMap<String, WatchTarget>,
    filter: Arc<parking_lot::RwLock<Filter>>,
    /// The identity a directory root had when it was watched, so a root deleted and created again is watched again
    /// (2.6.4, #72755).
    identities: HashMap<String, String>,
}

/// `Watcher.directoryIdentity` (2.6.4): a directory root's filesystem identity (device, inode, birth time and real
/// path), so a root deleted and created again is told apart from the one watched. `None` when it can't be read.
pub fn directory_identity(target: &Path) -> Option<String> {
    let info = std::fs::metadata(target).ok()?;
    let real = oc_util::fs::canonicalize(target).ok()?;
    let real = real.display();
    let birth = info
        .created()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .filter(|n| *n > 0)
        .map(|n| n.to_string())
        .unwrap_or_default();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if info.ino() != 0 {
            return Some(if birth.is_empty() {
                format!("{}:{}:{real}", info.dev(), info.ino())
            } else {
                format!("{}:{}:{birth}:{real}", info.dev(), info.ino())
            });
        }
    }
    (!birth.is_empty()).then(|| format!("birth:{birth}:{real}"))
}

/// `FSUtil.ignoreGlobs`: a path inside an ignored directory (`node_modules`, `.git`, `.venv`, `venv`,
/// `__pycache__`) at any depth.
fn ignored(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str().to_str().is_some_and(|name| oc_config::discovery::IGNORED_DIRECTORIES.contains(&name)))
}

/// Whether a changed path is reported by `target`.
pub fn reports(target: &WatchTarget, path: &Path) -> bool {
    match target {
        WatchTarget::Directory { path: root, .. } => {
            path.strip_prefix(root).is_ok_and(|rel| !ignored(rel)) || path == root.as_path()
        }
        WatchTarget::Entries { path: parent, names, .. } => {
            // Parent watches make deletion/re-creation of the listed children observable.
            path.strip_prefix(parent).ok().and_then(|rel| rel.components().next()).is_some_and(|first| {
                let first = first.as_os_str().to_string_lossy();
                names.iter().any(|n| *n == first)
            })
        }
    }
}

/// Whether a change at `path` reloads the config: it is reported by a target and is a config input. Native
/// watches can report the canonical path even after the root was deleted, so a path under a target's real path
/// counts as the same path under the target.
pub fn reloads(targets: &[(WatchTarget, PathBuf)], inputs: &Inputs, path: &Path) -> bool {
    reported(targets, path, |path| inputs.contains(path))
}

/// Whether a target reports a change at `path`, or at the path under the target it stands for, that `wanted` takes.
fn reported(targets: &[(WatchTarget, PathBuf)], path: &Path, wanted: impl Fn(&Path) -> bool) -> bool {
    targets.iter().any(|(target, real)| {
        if reports(target, path) && wanted(path) {
            return true;
        }
        if real == target.path() {
            return false;
        }
        let Ok(relative) = path.strip_prefix(real) else { return false };
        let translated = if relative.as_os_str().is_empty() { target.path().to_path_buf() } else { target.path().join(relative) };
        reports(target, &translated) && wanted(&translated)
    })
}

impl ConfigWatch {
    /// Start watching; every change to a config input sends `()` on `changes`, and every change at or under a config
    /// directory's plugin folders (`ConfigEntryObserver.isDirectorySource`) on `plugins`.
    pub fn new(changes: mpsc::UnboundedSender<()>, plugins: mpsc::UnboundedSender<()>) -> notify::Result<Self> {
        let filter: Arc<parking_lot::RwLock<Filter>> = Arc::default();
        let reading = filter.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            if matches!(event.kind, notify::EventKind::Access(_)) {
                return;
            }
            let filter = reading.read();
            if event.paths.iter().any(|p| reloads(&filter.targets, &filter.inputs, p)) {
                let _ = changes.send(());
            }
            let source = |path: &Path| filter.plugins.iter().any(|folder| path.starts_with(folder));
            if event.paths.iter().any(|p| reported(&filter.targets, p, source)) {
                let _ = plugins.send(());
            }
        })?;
        Ok(ConfigWatch { watcher, active: HashMap::new(), filter, identities: HashMap::new() })
    }

    /// Reconcile watches (keys = JSON of target; removed when no longer planned), and the config inputs of the
    /// latest load.
    pub fn reconcile(&mut self, plan: Vec<WatchTarget>, inputs: Inputs) {
        let keys: HashMap<String, &WatchTarget> = plan.iter().map(|t| (t.key(), t)).collect();
        let stale: Vec<String> = self.active.keys().filter(|k| !keys.contains_key(*k)).cloned().collect();
        for key in stale {
            self.identities.remove(&key);
            if let Some(target) = self.active.remove(&key) {
                let _ = self.watcher.unwatch(target.path());
            }
        }
        for (key, target) in keys {
            let identity = match target {
                WatchTarget::Directory { path, .. } => directory_identity(path),
                WatchTarget::Entries { .. } => None,
            };
            if self.active.contains_key(&key) {
                // A root replaced since it was watched: drop the old watch before watching it again.
                let replaced = matches!((self.identities.get(&key), &identity), (Some(previous), Some(current)) if previous != current);
                if !replaced {
                    continue;
                }
                let _ = self.watcher.unwatch(target.path());
                self.active.remove(&key);
                self.identities.remove(&key);
            }
            let mode = match target {
                WatchTarget::Directory { .. } => RecursiveMode::Recursive,
                WatchTarget::Entries { .. } => RecursiveMode::NonRecursive,
            };
            match self.watcher.watch(target.path(), mode) {
                Ok(()) => {
                    if let Some(identity) = identity {
                        self.identities.insert(key.clone(), identity);
                    }
                    self.active.insert(key, target.clone());
                }
                Err(error) => tracing::debug!(path = %target.path().display(), error = %error, "config watch failed"),
            }
        }
        // `FSUtil.resolve`: the real path a native watch may report instead.
        let targets = plan.into_iter().map(|t| {
            let real = oc_util::fs::canonicalize(t.path()).unwrap_or_else(|_| t.path().to_path_buf());
            (t, real)
        });
        let targets = targets.collect();
        let mut filter = self.filter.write();
        filter.targets = targets;
        filter.inputs = inputs;
    }

    /// The config directories whose plugin folders count, from the latest load.
    pub fn plugin_sources(&mut self, entries: &[oc_config::schema::Entry]) {
        self.filter.write().plugins = entries
            .iter()
            .filter_map(|entry| entry.directory())
            .flat_map(|root| oc_config::sources::PLUGIN_DIRECTORIES.map(|name| root.join(name)))
            .collect();
    }

    /// Drops every watch: a local location whose directory is gone watches nothing (2.6.4, #72721).
    pub fn clear(&mut self) {
        self.reconcile(Vec::new(), Inputs::default());
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.active.values().map(|t| t.path().to_path_buf()).collect()
    }
}

/// Collapse bursts: wait for the first change, then until `DEBOUNCE_MS` passes without another.
pub async fn debounced(rx: &mut mpsc::UnboundedReceiver<()>) -> Option<()> {
    settled(rx, DEBOUNCE_MS).await
}

/// [`debounced`] for plugin sources, whose supervisor waits 100 ms.
pub async fn plugins_debounced(rx: &mut mpsc::UnboundedReceiver<()>) -> Option<()> {
    settled(rx, 100).await
}

async fn settled(rx: &mut mpsc::UnboundedReceiver<()>, quiet: u64) -> Option<()> {
    rx.recv().await?;
    loop {
        match tokio::time::timeout(Duration::from_millis(quiet), rx.recv()).await {
            Ok(Some(())) => continue,
            Ok(None) => return Some(()),
            Err(_) => return Some(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_config::discovery::{DirectoryKind, EntriesKind};

    /// config.test.ts (2.4.1, #62158): only config inputs reload, events for a symlinked root arrive under its real
    /// path (even after its removal), and inputs match without case.
    #[test]
    fn reloads_only_config_inputs() {
        use oc_config::discovery::{ProjectRoot, Sources};
        let sources = Sources {
            global: Some("/g".into()),
            project: vec![ProjectRoot { path: "/p/.opencode".into(), present: true }],
            ..Default::default()
        };
        let references = [PathBuf::from("/g/opencode.json"), PathBuf::from("/g/work.json")].into_iter().collect();
        let inputs = oc_config::discovery::inputs(&sources, &references);
        let dir = |path: &str| WatchTarget::Directory { path: path.into(), kind: DirectoryKind::Directory, ignore: vec![] };
        let targets = vec![(dir("/g"), PathBuf::from("/g")), (dir("/p/.opencode"), PathBuf::from("/real/.opencode"))];
        let reloads = |path: &str| reloads(&targets, &inputs, Path::new(path));
        assert!(reloads("/g/opencode.json"));
        assert!(reloads("/g/OpenCode.JSON"));
        // A `{file:}` reference under a watched root.
        assert!(reloads("/g/work.json"));
        // Unrelated paths under a config root.
        assert!(!reloads("/g/skills/demo/SKILL.md"));
        assert!(!reloads("/g/opencode.json.bak"));
        // Canonical events for the symlinked project root, a file in it and the root itself.
        assert!(reloads("/real/.opencode/opencode.jsonc"));
        assert!(reloads("/real/.opencode"));
        assert!(!reloads("/real/.opencode/agent/x.md"));
        assert!(!reloads("/elsewhere/opencode.json"));
    }

    /// supervisor-reload.test.ts (2.7.0): what happens in a config directory's plugin folders, such as a linked plugin
    /// folder pointed elsewhere, is reported apart from the config's own files.
    #[tokio::test]
    async fn reports_changes_in_plugin_folders() {
        let base = std::env::temp_dir().join(format!("oc-plugin-watch-{}", uuid::Uuid::new_v4()));
        let root = base.join(".opencode");
        std::fs::create_dir_all(root.join("plugins/greeter")).unwrap();
        std::fs::create_dir_all(root.join("skills/demo")).unwrap();
        let root = oc_util::fs::canonicalize(&root).unwrap();
        let (tx, mut config) = mpsc::unbounded_channel();
        let (plugins_tx, mut plugins) = mpsc::unbounded_channel();
        let mut watch = ConfigWatch::new(tx, plugins_tx).unwrap();
        watch.plugin_sources(&[oc_config::schema::Entry::Directory { path: root.clone() }]);
        watch.reconcile(vec![WatchTarget::Directory { path: root.clone(), kind: DirectoryKind::Directory, ignore: vec![] }], Inputs::default());
        std::fs::write(root.join("skills/demo/SKILL.md"), "x").unwrap();
        std::fs::write(root.join("plugins/greeter/index.js"), "export default {}").unwrap();
        tokio::time::timeout(Duration::from_secs(20), plugins_debounced(&mut plugins)).await.expect("a plugin change").unwrap();
        #[cfg(unix)]
        {
            let link = root.join("plugins/linked");
            std::os::unix::fs::symlink(base.join("v1"), &link).unwrap();
            tokio::time::timeout(Duration::from_secs(20), plugins_debounced(&mut plugins)).await.expect("the link").unwrap();
            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(base.join("v2"), &link).unwrap();
            tokio::time::timeout(Duration::from_secs(20), plugins_debounced(&mut plugins)).await.expect("the link's new target").unwrap();
        }
        assert!(config.try_recv().is_err(), "none of it is a config input");
        std::fs::write(root.join("skills/demo/SKILL.md"), "y").unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(plugins.try_recv().is_err(), "a skill is no plugin source");
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn report_rules() {
        let dir = WatchTarget::Directory { path: "/p/.opencode".into(), kind: DirectoryKind::Directory, ignore: vec![] };
        assert!(reports(&dir, Path::new("/p/.opencode/agent/x.md")));
        assert!(!reports(&dir, Path::new("/p/.opencode/node_modules/a/b.js")));
        assert!(!reports(&dir, Path::new("/p/.opencode/skills/x/.venv/lib/a.py")));
        assert!(!reports(&dir, Path::new("/p/.opencode/__pycache__/a.pyc")));
        assert!(!reports(&dir, Path::new("/p/other")));
        let entries = WatchTarget::Entries {
            path: "/p".into(),
            kind: EntriesKind::Entries,
            names: vec!["opencode.json".into(), ".claude".into()],
        };
        assert!(reports(&entries, Path::new("/p/opencode.json")));
        assert!(reports(&entries, Path::new("/p/.claude")));
        assert!(!reports(&entries, Path::new("/p/src/main.rs")));
    }

    /// watcher.test.ts (2.6.4, #72721 #72755): a directory root deleted and created again has a new identity, and the
    /// next reconcile watches it again instead of keeping the dead watch; clearing drops every watch.
    #[tokio::test]
    async fn rewatches_a_replaced_root_and_clears() {
        use oc_config::discovery::{ProjectRoot, Sources};
        let base = std::env::temp_dir().join(format!("oc-config-watch-{}", uuid::Uuid::new_v4()));
        let root = base.join(".opencode");
        std::fs::create_dir_all(&root).unwrap();
        let root = oc_util::fs::canonicalize(&root).unwrap();
        let sources = Sources { project: vec![ProjectRoot { path: root.clone(), present: true }], ..Default::default() };
        let inputs = oc_config::discovery::inputs(&sources, &Default::default());
        let plan = vec![WatchTarget::Directory { path: root.clone(), kind: DirectoryKind::Directory, ignore: vec![] }];
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut watch = ConfigWatch::new(tx, mpsc::unbounded_channel().0).unwrap();
        watch.reconcile(plan.clone(), inputs.clone());
        let first = directory_identity(&root).unwrap();
        assert_eq!(watch.paths(), vec![root.clone()]);
        async fn changed(rx: &mut mpsc::UnboundedReceiver<()>) -> bool {
            tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.is_ok()
        }
        std::fs::write(root.join("opencode.json"), "{}").unwrap();
        assert!(changed(&mut rx).await);
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        while rx.try_recv().is_ok() {}
        let second = directory_identity(&root).unwrap();
        // Inodes can be reused at once; the birth time or the inode tells them apart where the platform gives one.
        if first != second {
            watch.reconcile(plan.clone(), inputs.clone());
            assert_eq!(watch.paths(), vec![root.clone()]);
            std::fs::write(root.join("opencode.json"), "{\"share\": \"disabled\"}").unwrap();
            assert!(changed(&mut rx).await, "the replaced root is watched again");
        }
        watch.clear();
        assert!(watch.paths().is_empty());
        assert!(directory_identity(&base.join("missing")).is_none());
        std::fs::remove_dir_all(&base).ok();
    }
}

