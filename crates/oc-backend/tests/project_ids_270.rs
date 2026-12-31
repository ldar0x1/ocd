//! Normalized Git project IDs and what follows a repository from its old ID (2.7.0, #75880 and #77079):
//! `core/test/project.test.ts`, the cases added in 2.7.0. The parser's own cases are in `oc-core/src/project.rs`.

mod common;

use std::path::{Path, PathBuf};

use common::*;
use oc_core::project::{self, Resolved};
use oc_schema::types::LocationRef;
use serde_json::{Value, json};

fn remote_id(normalized: &str) -> String {
    oc_util::hash::fast(format!("git-remote:{normalized}"))
}

fn directory_id(directory: &str) -> String {
    oc_util::hash::fast(format!("directory:{directory}"))
}

/// A repository, with a first commit and an `origin` when asked (`initRepo`).
fn init_repo(directory: &Path, commit: bool, remote: Option<&str>) {
    std::fs::create_dir_all(directory).unwrap();
    git(directory, &["init", "-q"]);
    if commit {
        git(directory, &["-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "root"]);
    }
    if let Some(remote) = remote {
        git(directory, &["remote", "add", "origin", remote]);
    }
}

fn root_commit(directory: &Path) -> String {
    let out = std::process::Command::new("git").args(["rev-list", "--max-parents=0", "HEAD"]).current_dir(directory).output().unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A fresh folder under the harness's root, resolved.
fn folder(h: &Harness, name: &str) -> PathBuf {
    let directory = oc_util::fs::canonicalize(h.root.path()).unwrap().join("repos").join(name);
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn execute(h: &Harness, sql: &str, params: impl rusqlite::Params) {
    h.app.bus.db().with(|c| c.execute(sql, params)).unwrap();
}

fn insert_project(h: &Harness, id: &str, worktree: &Path, extra: &str) {
    let (columns, values) = if extra.is_empty() { (String::new(), String::new()) } else { extra.split_once('|').map(|(c, v)| (format!(", {c}"), format!(", {v}"))).unwrap() };
    let times = if columns.contains("time_created") { ("", "") } else { (", time_created, time_updated", ", 1, 1") };
    execute(
        h,
        &format!("INSERT INTO project (id, worktree, vcs, sandboxes{}{columns}) VALUES (?1, ?2, 'git', '[]'{}{values})", times.0, times.1),
        rusqlite::params![id, worktree.display().to_string()],
    );
}

async fn create_session(h: &Harness, directory: &str, workspace: Option<&str>) -> oc_schema::types::SessionInfo {
    let location = LocationRef { directory: directory.to_string(), workspace_id: workspace.map(str::to_string) };
    h.app.sessions.create(oc_core::session::CreateInput { location: Some(location), ..Default::default() }).await.unwrap()
}

fn session_project(h: &Harness, id: &str) -> (String, String) {
    h.app.bus.db().with(|c| c.query_row("SELECT project_id, path FROM session_v2 WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default())))).unwrap()
}

fn ids(list: &[Value]) -> Vec<String> {
    list.iter().map(|p| p["id"].as_str().unwrap().to_string()).collect()
}

async fn resolve(h: &Harness, directory: &Path) -> Resolved {
    project::resolve_and_persist(&h.app.bus, directory).await.unwrap()
}

/// Every `worktree.resolved` published so far.
fn resolved_events(events: &mut tokio::sync::broadcast::Receiver<oc_core::bus::Event>) -> Vec<Value> {
    let mut out = vec![];
    while let Ok(event) = events.try_recv() {
        if event.kind == "worktree.resolved" {
            out.push(event.data.clone());
        }
    }
    out
}

// project.test.ts "parses scp remotes without user@ and still rejects local paths"
#[tokio::test]
async fn parses_scp_remotes_without_a_user_and_still_rejects_local_paths() {
    if !git_available() {
        return;
    }
    let h = harness();
    let file_url = folder(&h, "file-url");
    let remotes = [
        ("bare", "github.com:owner/repo".to_string()),
        ("dot-git", "github.com:owner/repo.git".to_string()),
        ("file-url", format!("file:{}", file_url.display())),
        ("local-path", "/tmp/local/repo".to_string()),
        ("drive-path", "C:/Users/me/repo.git".to_string()),
    ];
    let mut resolved = Vec::new();
    for (name, remote) in &remotes {
        let directory = folder(&h, name);
        init_repo(&directory, true, Some(remote));
        resolved.push((project::resolve(&directory).await, root_commit(&directory)));
    }
    assert_eq!(resolved[0].0.id, remote_id("github.com/owner/repo"));
    assert_eq!(resolved[1].0.id, remote_id("github.com/owner/repo"));
    // A release before 2.7.0 took these for no remote and identified the repository by its root commit.
    for (found, root) in &resolved[..2] {
        assert_eq!((found.previous.as_deref(), found.legacy.as_deref()), (Some(root.as_str()), Some(root.as_str())));
    }
    for (found, root) in &resolved[2..] {
        assert_eq!(&found.id, root);
        assert_eq!((found.previous.as_deref(), found.legacy.as_deref()), (None, None));
    }
}

// project.test.ts "normalizes mixed-case remote paths to the same id"
#[tokio::test]
async fn normalizes_mixed_case_remote_paths_to_the_same_id() {
    if !git_available() {
        return;
    }
    let h = harness();
    let mut found = Vec::new();
    for (name, remote) in [("https", "https://github.com/Owner/Repo.git"), ("ssh", "git@github.com:OWNER/REPO.git"), ("lower", "github.com:owner/repo")] {
        let directory = folder(&h, name);
        init_repo(&directory, true, Some(remote));
        found.push(project::resolve(&directory).await);
    }
    assert_eq!(found[0].id, remote_id("github.com/owner/repo"));
    assert_eq!(found[1].id, found[0].id);
    assert_eq!(found[2].id, found[0].id);
    assert_eq!(found[0].legacy, Some(remote_id("github.com/Owner/Repo")));
    assert_eq!(found[1].legacy, Some(remote_id("github.com/OWNER/REPO")));
    // "prefers normalized origin over root commit", as 2.7.0 expects it.
    let acme = folder(&h, "acme");
    init_repo(&acme, true, Some("git@github.com:Acme/App.git"));
    let result = project::resolve(&acme).await;
    assert_eq!(result.id, remote_id("github.com/acme/app"));
    assert_ne!(result.id, root_commit(&acme));
    // Elsewhere a path keeps its case, and nothing differs from before.
    let generic = folder(&h, "generic");
    init_repo(&generic, true, Some("git@git.example.com:Team/Repo.git"));
    let result = project::resolve(&generic).await;
    assert_eq!((result.id, result.legacy, result.previous), (remote_id("git.example.com/Team/Repo"), None, None));
}

// project.test.ts "adopts sessions and metadata from legacy mixed-case remote ids without duplicating projects"
#[tokio::test]
async fn adopts_sessions_and_metadata_from_legacy_mixed_case_remote_ids() {
    if !git_available() {
        return;
    }
    let h = harness();
    let root = folder(&h, "app");
    let sub = root.join("packages").join("app");
    init_repo(&root, true, Some("git@github.com:Acme/App.git"));
    std::fs::create_dir_all(&sub).unwrap();
    let (legacy, normalized) = (remote_id("github.com/Acme/App"), remote_id("github.com/acme/app"));
    let data = h.app.global.data.clone();
    let old_snapshot = oc_git::snapshot::store_directory(&data, &legacy, &root);
    let new_snapshot = oc_git::snapshot::store_directory(&data, &normalized, &root);
    std::fs::create_dir_all(&old_snapshot).unwrap();
    std::fs::write(old_snapshot.join("HEAD"), "ref: refs/heads/main\n").unwrap();

    insert_project(
        &h,
        &legacy,
        &root,
        "name, icon_color, commands, time_created, time_updated, time_active|'Acme App', '#123456', '{\"start\":\"bun dev\"}', 10, 20, 30",
    );
    let root_session = create_session(&h, &root.display().to_string(), None).await;
    let sub_session = create_session(&h, &sub.display().to_string(), None).await;
    // Simulate sessions created before case normalization.
    execute(&h, "UPDATE session_v2 SET project_id = ?1 WHERE id = ?2", rusqlite::params![legacy, root_session.id]);
    execute(&h, "UPDATE session_v2 SET project_id = ?1, path = 'packages/app' WHERE id = ?2", rusqlite::params![legacy, sub_session.id]);
    execute(
        &h,
        "INSERT INTO automation (id, project_id, directory, name, trigger, tz, action, time_created, time_updated) \
         VALUES ('aut_legacy', ?1, ?2, 'a', '{\"type\":\"at\",\"at\":\"2030-01-01T00:00:00Z\"}', 'UTC', '{\"type\":\"prompt\",\"prompt\":\"Run\"}', 1, 7)",
        rusqlite::params![legacy, sub.display().to_string()],
    );
    // Remove the normalized row created by session.create (its directories go with it) and bring the old row back,
    // so resolve performs the fresh migration of a database a release before 2.7.0 wrote.
    execute(&h, "DELETE FROM project WHERE id = ?", [&normalized]);
    execute(&h, "UPDATE project SET time_archived = NULL WHERE id = ?", [&legacy]);

    let mut events = h.app.bus.subscribe();
    let resolved = resolve(&h, &root).await;
    let repeat = resolve(&h, &root).await;

    assert_eq!(resolved.id, normalized);
    assert_eq!(resolved.previous.as_deref(), Some(legacy.as_str()));
    assert_eq!(repeat.id, normalized);
    assert_eq!(session_project(&h, &root_session.id), (normalized.clone(), String::new()));
    assert_eq!(session_project(&h, &sub_session.id), (normalized.clone(), "packages/app".to_string()));
    let active = project::list(&h.app.bus, false).unwrap();
    assert_eq!(ids(&active), vec![normalized.clone()]);
    assert_eq!(active[0]["name"], "Acme App");
    assert_eq!(active[0]["icon"]["color"], "#123456");
    assert_eq!(active[0]["commands"], json!({"start": "bun dev"}));
    // The old row's times come along, so the project keeps its place in the list.
    assert_eq!(active[0]["time"], json!({"created": 10, "updated": 20, "active": 30}));
    let all = project::list(&h.app.bus, true).unwrap();
    let archived = all.iter().find(|p| p["id"] == legacy.as_str()).unwrap();
    assert!(archived["time"]["archived"].is_number());
    assert_eq!(archived["time"]["updated"], 20, "archiving is no metadata edit");
    assert!(new_snapshot.join("HEAD").exists());
    assert!(!old_snapshot.join("HEAD").exists());
    // Automations follow their directory like its sessions do, `time_updated` kept.
    let automation: (String, i64) =
        h.app.bus.db().with(|c| c.query_row("SELECT project_id, time_updated FROM automation WHERE id = 'aut_legacy'", [], |r| Ok((r.get(0)?, r.get(1)?)))).unwrap();
    assert_eq!(automation, (normalized.clone(), 7));
    // One announcement for the directory, naming the old ID; the old row's archiving is announced too.
    let mut resolved_events = vec![];
    let mut archived_events = 0;
    while let Ok(event) = events.try_recv() {
        match event.kind.as_str() {
            "worktree.resolved" => resolved_events.push(event.data.clone()),
            "project.updated" if event.data["id"] == legacy.as_str() => archived_events += 1,
            _ => {}
        }
    }
    assert_eq!(resolved_events, vec![json!({"projectID": normalized, "directory": root.display().to_string(), "previous": legacy})]);
    assert_eq!(archived_events, 1);
}

// project.test.ts "moves saved permissions and artifacts from an archived legacy mixed-case id without resurrecting"
#[tokio::test]
async fn moves_saved_permissions_and_artifacts_from_an_archived_legacy_id_without_resurrecting() {
    if !git_available() {
        return;
    }
    let h = harness();
    let root = folder(&h, "app");
    init_repo(&root, true, Some("git@github.com:Acme/App.git"));
    let (legacy, normalized) = (remote_id("github.com/Acme/App"), remote_id("github.com/acme/app"));
    insert_project(&h, &legacy, &root, "time_archived|50");
    insert_project(&h, &normalized, &root, "");
    for (id, project, action, resource, created, updated) in [
        ("per_moved", &legacy, "shell", "bun test", 100, 200),
        ("per_duplicate", &legacy, "edit", "src/*", 110, 210),
        ("per_kept", &normalized, "edit", "src/*", 300, 400),
    ] {
        execute(
            &h,
            "INSERT INTO permission (id, project_id, action, resource, time_created, time_updated) VALUES (?, ?, ?, ?, ?, ?)",
            rusqlite::params![id, project, action, resource, created, updated],
        );
    }
    execute(
        &h,
        "INSERT INTO artifact (id, project_id, directory, provider, title, entry, url, time_created, time_updated) \
         VALUES ('art_report', ?1, ?2, 'local', 'Report', 'index.html', 'http://localhost/report', 150, 250)",
        rusqlite::params![legacy, root.display().to_string()],
    );
    let permissions = |project: &str| -> Vec<(String, i64)> {
        h.app
            .bus
            .db()
            .with(|c| {
                let mut s = c.prepare("SELECT id, time_updated FROM permission WHERE project_id = ? ORDER BY id")?;
                let rows = s.query_map([project], |r| Ok((r.get(0)?, r.get(1)?)))?.collect();
                rows
            })
            .unwrap()
    };
    let artifact = || -> (String, i64) {
        h.app.bus.db().with(|c| c.query_row("SELECT project_id, time_updated FROM artifact WHERE id = 'art_report'", [], |r| Ok((r.get(0)?, r.get(1)?)))).unwrap()
    };

    resolve(&h, &root).await;

    assert_eq!(permissions(&normalized), vec![("per_kept".to_string(), 400), ("per_moved".to_string(), 200)]);
    assert_eq!(permissions(&legacy), vec![]);
    assert_eq!(artifact(), (normalized.clone(), 250));
    // The archived old row stays archived, with its own time.
    let all = project::list(&h.app.bus, true).unwrap();
    assert_eq!(all.iter().find(|p| p["id"] == legacy.as_str()).unwrap()["time"]["archived"], 50);

    // Revoking a rule on the normalized project must not resurrect the old duplicate on the next resolve.
    execute(&h, "DELETE FROM permission WHERE id = 'per_kept'", []);
    resolve(&h, &root).await;
    assert_eq!(permissions(&normalized), vec![("per_moved".to_string(), 200)]);
    assert_eq!(artifact(), (normalized, 250));
}

// project.test.ts "adopts both legacy mixed-case and .git/opencode ids without breaking unborn or v1-only adoption"
#[tokio::test]
async fn adopts_both_legacy_and_cached_ids_without_breaking_unborn_or_v1_only_adoption() {
    if !git_available() {
        return;
    }
    let h = harness();
    let (both, v1_only, unborn) = (folder(&h, "both"), folder(&h, "v1-only"), folder(&h, "unborn"));
    init_repo(&both, true, Some("git@github.com:Acme/App.git"));
    std::fs::write(both.join(".git").join("opencode"), "v1-cached-id").unwrap();
    init_repo(&v1_only, true, Some("git@github.com:Beta/App.git"));
    std::fs::write(v1_only.join(".git").join("opencode"), "v1-only-id").unwrap();
    init_repo(&unborn, false, None);
    let mut events = h.app.bus.subscribe();

    // Both .git/opencode and an existing legacy mixed-case row: adopt both.
    let (legacy_acme, normalized_acme) = (remote_id("github.com/Acme/App"), remote_id("github.com/acme/app"));
    insert_project(&h, &legacy_acme, &both, "");
    let both_resolved = resolve(&h, &both).await;
    assert_eq!(both_resolved.id, normalized_acme);
    assert_eq!(both_resolved.previous.as_deref(), Some("v1-cached-id"));

    // Only .git/opencode (no legacy mixed-case row in DB): preserve .git/opencode as previous.
    let v1_resolved = resolve(&h, &v1_only).await;
    assert_eq!(v1_resolved.id, remote_id("github.com/beta/app"));
    assert_eq!(v1_resolved.previous.as_deref(), Some("v1-only-id"));

    // Unborn repo transitioning directly to a mixed-case remote: preserve dirID as previous.
    let unborn_initial = resolve(&h, &unborn).await;
    assert_eq!(unborn_initial.id, directory_id(&unborn.display().to_string()));
    git(&unborn, &["-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "root"]);
    git(&unborn, &["remote", "add", "origin", "git@github.com:Gamma/App.git"]);
    let unborn_resolved = resolve(&h, &unborn).await;
    assert_eq!(unborn_resolved.id, remote_id("github.com/gamma/app"));

    let events = resolved_events(&mut events);
    let of = |project: &str| events.iter().find(|e| e["projectID"] == project).cloned().unwrap();
    assert_eq!(
        of(&normalized_acme),
        json!({"projectID": normalized_acme, "directory": both.display().to_string(), "previous": legacy_acme, "adopted": ["v1-cached-id"]})
    );
    assert_eq!(of(&v1_resolved.id), json!({"projectID": v1_resolved.id, "directory": v1_only.display().to_string(), "previous": "v1-only-id"}));
    assert_eq!(
        of(&unborn_resolved.id),
        json!({"projectID": unborn_resolved.id, "directory": unborn.display().to_string(), "previous": unborn_initial.id})
    );
}

// project.test.ts "adopts legacy root-commit sessions, metadata, and snapshots for userless scp remotes"
#[tokio::test]
async fn adopts_legacy_root_commit_sessions_metadata_and_snapshots_for_userless_scp_remotes() {
    if !git_available() {
        return;
    }
    let h = harness();
    let root = folder(&h, "scp");
    init_repo(&root, true, Some("github.com:owner/repo"));
    let (legacy, normalized) = (root_commit(&root), remote_id("github.com/owner/repo"));
    let data = h.app.global.data.clone();
    let old_snapshot = oc_git::snapshot::store_directory(&data, &legacy, &root);
    let new_snapshot = oc_git::snapshot::store_directory(&data, &normalized, &root);
    std::fs::create_dir_all(&old_snapshot).unwrap();
    std::fs::write(old_snapshot.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    insert_project(&h, &legacy, &root, "name, icon_color, commands|'Legacy SCP', '#abcdef', '{ \"start\" : \"bun dev\" }'");
    let existing = create_session(&h, &root.display().to_string(), None).await;
    execute(&h, "UPDATE session_v2 SET project_id = ?1 WHERE id = ?2", rusqlite::params![legacy, existing.id]);
    execute(&h, "DELETE FROM project WHERE id = ?", [&normalized]);

    let resolved = resolve(&h, &root).await;

    assert_eq!(resolved.id, normalized);
    assert_eq!(resolved.previous.as_deref(), Some(legacy.as_str()));
    assert_eq!(session_project(&h, &existing.id).0, normalized);
    let active = project::list(&h.app.bus, false).unwrap();
    assert_eq!(ids(&active), vec![normalized.clone()]);
    assert_eq!((active[0]["name"].as_str(), active[0]["icon"]["color"].as_str()), (Some("Legacy SCP"), Some("#abcdef")));
    // The JSON columns are read and written again on the way, so they arrive in JSON's short form.
    let commands: String = h.app.bus.db().with(|c| c.query_row("SELECT commands FROM project WHERE id = ?", [&normalized], |r| r.get(0))).unwrap();
    assert_eq!(commands, r#"{"start":"bun dev"}"#);
    let all = project::list(&h.app.bus, true).unwrap();
    assert!(all.iter().find(|p| p["id"] == legacy.as_str()).unwrap()["time"]["archived"].is_number());
    assert!(new_snapshot.join("HEAD").exists());
    assert!(!old_snapshot.join("HEAD").exists());
}

/// A snapshot store already under the new ID is kept, and the old one stays where it is (`migrateSnapshot`'s guard).
#[tokio::test]
async fn keeps_a_snapshot_store_the_new_id_already_has() {
    if !git_available() {
        return;
    }
    let h = harness();
    let root = folder(&h, "app");
    init_repo(&root, true, Some("https://gitlab.com/Group/App.git"));
    let (legacy, normalized) = (remote_id("gitlab.com/Group/App"), remote_id("gitlab.com/group/app"));
    let data = h.app.global.data.clone();
    let old_snapshot = oc_git::snapshot::store_directory(&data, &legacy, &root);
    let new_snapshot = oc_git::snapshot::store_directory(&data, &normalized, &root);
    for (store, content) in [(&old_snapshot, "old"), (&new_snapshot, "new")] {
        std::fs::create_dir_all(store).unwrap();
        std::fs::write(store.join("HEAD"), content).unwrap();
    }
    insert_project(&h, &legacy, &root, "");
    assert_eq!(resolve(&h, &root).await.id, normalized);
    assert_eq!(std::fs::read_to_string(new_snapshot.join("HEAD")).unwrap(), "new");
    assert_eq!(std::fs::read_to_string(old_snapshot.join("HEAD")).unwrap(), "old");
}

/// A linked worktree's directory brings its own snapshot store and sessions along, as the main checkout does.
#[tokio::test]
async fn adopts_a_linked_worktree_of_a_legacy_project() {
    if !git_available() {
        return;
    }
    let h = harness();
    let root = folder(&h, "main");
    init_repo(&root, true, Some("https://github.com/Owner/Repo"));
    let linked = oc_util::fs::canonicalize(h.root.path()).unwrap().join("repos").join("linked");
    git(&root, &["worktree", "add", "-q", linked.to_str().unwrap(), "-b", "feature"]);
    let (legacy, normalized) = (remote_id("github.com/Owner/Repo"), remote_id("github.com/owner/repo"));
    let data = h.app.global.data.clone();
    let old_snapshot = oc_git::snapshot::store_directory(&data, &legacy, &linked);
    std::fs::create_dir_all(&old_snapshot).unwrap();
    std::fs::write(old_snapshot.join("HEAD"), "x").unwrap();
    insert_project(&h, &legacy, &root, "");
    execute(&h, "INSERT INTO worktree (project_id, directory, strategy, time_created) VALUES (?1, ?2, 'git', 1)", rusqlite::params![legacy, linked.display().to_string()]);
    let session = create_session(&h, &linked.display().to_string(), None).await;
    execute(&h, "UPDATE session_v2 SET project_id = ?1 WHERE id = ?2", rusqlite::params![legacy, session.id]);
    execute(&h, "DELETE FROM project WHERE id = ?", [&normalized]);

    let resolved = resolve(&h, &linked).await;

    assert_eq!((resolved.id.as_str(), resolved.directory.as_path(), resolved.canonical.as_path()), (normalized.as_str(), linked.as_path(), root.as_path()));
    assert_eq!(session_project(&h, &session.id).0, normalized);
    assert!(oc_git::snapshot::store_directory(&data, &normalized, &linked).join("HEAD").exists());
    assert!(!old_snapshot.exists());
    let stored: Vec<(String, Option<String>)> = h
        .app
        .bus
        .db()
        .with(|c| {
            let mut s = c.prepare("SELECT directory, strategy FROM worktree WHERE project_id = ? ORDER BY strategy IS NOT NULL")?;
            let rows = s.query_map([&normalized], |r| Ok((r.get(0)?, r.get(1)?)))?.collect();
            rows
        })
        .unwrap();
    assert_eq!(stored, vec![(root.display().to_string(), None), (linked.display().to_string(), Some("git".to_string()))]);
}

// ---- workspaces (the disconnected branch; ocd has no workspace connector) -------------------------------------

fn insert_workspace_session(h: &Harness, id: &str, project: &str, workspace: &str, directory: &str, path: &str, updated: i64) {
    execute(
        h,
        "INSERT INTO session_v2 (id, project_id, workspace_id, slug, directory, path, title, version, time_created, time_updated) \
         VALUES (?1, ?2, ?3, ?1, ?4, ?5, '', '1', 100, ?6)",
        rusqlite::params![id, project, workspace, directory, path, updated],
    );
}

fn project_row(h: &Harness, id: &str) -> Option<(String, Option<String>, Option<i64>)> {
    use rusqlite::OptionalExtension;
    h.app
        .bus
        .db()
        .with(|c| c.query_row("SELECT worktree, vcs, time_archived FROM project WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional())
        .unwrap()
}

// project.test.ts "reuses last-known git project id while a remote workspace is cold"
#[tokio::test]
async fn reuses_the_last_known_git_project_id_while_a_remote_workspace_is_cold() {
    let h = harness();
    let workspace = "wrk_cold_remember";
    let input = "/workspace/repo/packages/app";
    let git_id = remote_id("github.com/owner/repo");
    execute(&h, "INSERT INTO project (id, worktree, sandboxes, time_created, time_updated) VALUES (?, '/workspace/repo', '[]', 1, 1)", [&git_id]);
    insert_workspace_session(&h, "ses_remembered", &git_id, workspace, input, "packages/app", 200);

    let resolved = project::resolve_remote(&h.app.bus, workspace, input).unwrap();
    assert_eq!(
        (resolved.id.as_str(), resolved.directory.as_path(), resolved.canonical.as_path(), resolved.vcs.is_none(), resolved.previous.is_none()),
        (git_id.as_str(), Path::new("/workspace/repo"), Path::new("/workspace/repo"), true, true)
    );
    // Directory with no stored Git ID still falls back to directoryID.
    let fresh = "/workspace/other";
    assert_eq!(project::resolve_remote(&h.app.bus, workspace, fresh).unwrap().id, directory_id(fresh));
    // Another workspace remembers nothing about this one's directory.
    assert_eq!(project::resolve_remote(&h.app.bus, "wrk_other", input).unwrap().id, directory_id(input));
    // The newest session decides; one filed under the directory's own ID, `global` or a scratch folder does not.
    let other = remote_id("github.com/owner/other");
    execute(&h, "INSERT INTO project (id, worktree, sandboxes, time_created, time_updated) VALUES (?, '/workspace/repo', '[]', 1, 1)", [&other]);
    insert_workspace_session(&h, "ses_newer", &other, workspace, input, "", 300);
    for (id, stale) in [("ses_dir", directory_id(input)), ("ses_global", "global".to_string())] {
        execute(&h, "INSERT OR IGNORE INTO project (id, worktree, sandboxes, time_created, time_updated) VALUES (?, '/', '[]', 1, 1)", [&stale]);
        insert_workspace_session(&h, id, &stale, workspace, input, "", 400);
    }
    let newest = project::resolve_remote(&h.app.bus, workspace, input).unwrap();
    // Without a subpath the session's directory is the project's.
    assert_eq!((newest.id.as_str(), newest.directory.as_path()), (other.as_str(), Path::new(input)));
}

// project.test.ts "skips git probing while a remote workspace is cold and resolves once connected" (the cold half)
// and "reconciles cold remote workspace sessions to the resolved git project without duplicating projects" (the
// sessions made while cold).
#[tokio::test]
async fn a_cold_workspace_directory_is_its_own_project_and_leaves_local_rows_alone() {
    if !git_available() {
        return;
    }
    let h = harness();
    // The directory exists on this host too, as a repository: a workspace's directory is still not this host's.
    let local = folder(&h, "local");
    init_repo(&local, true, Some("https://github.com/Owner/Repo.git"));
    let directory = local.display().to_string();
    let sub = local.join("packages").join("app");
    std::fs::create_dir_all(&sub).unwrap();
    let cold_root = create_session(&h, &directory, Some("wrk_remote_cold")).await;
    let cold_sub = create_session(&h, &sub.display().to_string(), Some("wrk_remote_cold")).await;
    assert_eq!(cold_root.project_id, directory_id(&directory));
    assert_eq!(cold_sub.project_id, directory_id(&sub.display().to_string()));
    assert_eq!(session_project(&h, &cold_sub.id).1, "");
    assert_eq!(project_row(&h, &cold_root.project_id), Some((directory.clone(), None, None)));
    // A row is active from the moment it is made, like every new project's.
    let active: (i64, i64) = h
        .app
        .bus
        .db()
        .with(|c| c.query_row("SELECT time_active, time_created FROM project WHERE id = ?", [&cold_root.project_id], |r| Ok((r.get(0)?, r.get(1)?))))
        .unwrap();
    assert!(active.0 > 0 && active.0 == active.1, "{active:?}");
    // Nothing was resolved through this host's Git.
    assert_eq!(project_row(&h, &remote_id("github.com/owner/repo")), None);
    let worktrees: i64 = h.app.bus.db().with(|c| c.query_row("SELECT count(*) FROM worktree", [], |r| r.get(0))).unwrap();
    assert_eq!(worktrees, 0);

    // A row this host resolved is not overwritten, and an archived one comes back.
    let plain = folder(&h, "plain");
    let plain_id = directory_id(&plain.display().to_string());
    execute(
        &h,
        "INSERT INTO project (id, worktree, vcs, name, sandboxes, time_created, time_updated, time_archived) VALUES (?, '/elsewhere', 'hg', 'Kept', '[]', 1, 2, 9)",
        [&plain_id],
    );
    let mut events = h.app.bus.subscribe();
    let created = create_session(&h, &plain.display().to_string(), Some("wrk_remote_cold")).await;
    assert_eq!(created.project_id, plain_id);
    assert_eq!(project_row(&h, &plain_id), Some(("/elsewhere".to_string(), Some("hg".to_string()), None)));
    let updated: Vec<Value> = std::iter::from_fn(|| events.try_recv().ok()).filter(|e| e.kind == "project.updated").map(|e| e.data.clone()).collect();
    assert_eq!(updated.len(), 1);
    assert_eq!((updated[0]["id"].as_str(), updated[0]["name"].as_str(), updated[0]["time"]["updated"].as_i64()), (Some(plain_id.as_str()), Some("Kept"), Some(2)));
}

/// `persist` with `local: false` and its workspace context: once a workspace's directory has a remembered project,
/// the workspace's sessions filed under directory IDs or `global` follow into it, and directory projects left
/// empty are archived. Sessions of other workspaces stay.
#[tokio::test]
async fn reconciles_a_cold_workspaces_sessions_to_the_remembered_project() {
    let h = harness();
    let (workspace, other_workspace) = ("wrk_reconcile", "wrk_other");
    let (root, sub) = ("/workspace/repo", "/workspace/repo/packages/app");
    let git_id = remote_id("github.com/owner/repo");
    // Created while cold: stored under directory projects.
    let cold_root = create_session(&h, root, Some(workspace)).await;
    let cold_sub = create_session(&h, sub, Some(workspace)).await;
    let other = create_session(&h, root, Some(other_workspace)).await;
    assert_eq!((cold_root.project_id.as_str(), cold_sub.project_id.as_str()), (directory_id(root).as_str(), directory_id(sub).as_str()));
    // A release with a connected workspace resolved the repository and filed a session under it.
    execute(&h, "INSERT INTO project (id, worktree, sandboxes, time_created, time_updated) VALUES (?, '/workspace/repo', '[]', 1, 1)", [&git_id]);
    insert_workspace_session(&h, "ses_resolved", &git_id, workspace, sub, "packages/app", 500);

    let created = create_session(&h, sub, Some(workspace)).await;

    assert_eq!(created.project_id, git_id);
    assert_eq!(session_project(&h, &created.id), (git_id.clone(), "packages/app".to_string()));
    assert_eq!(session_project(&h, &cold_root.id), (git_id.clone(), String::new()));
    assert_eq!(session_project(&h, &cold_sub.id), (git_id.clone(), "packages/app".to_string()));
    // Sessions in another workspace remain untouched, and its shared root directory project stays unarchived.
    assert_eq!(session_project(&h, &other.id).0, directory_id(root));
    let active = ids(&project::list(&h.app.bus, false).unwrap());
    assert!(active.contains(&git_id));
    assert!(!active.contains(&directory_id(sub)));
    assert!(active.contains(&directory_id(root)));
    // The remembered row keeps what it had.
    assert_eq!(project_row(&h, &git_id), Some(("/workspace/repo".to_string(), None, None)));
}
