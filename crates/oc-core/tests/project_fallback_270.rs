//! The project a model request names outside Git (2.7.0, #75878): `core/test/session-project-fallback.test.ts`.
//! The cases inside a connected remote workspace have no counterpart: ocd has no workspace connector.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use oc_ai::types::{ContentPart, MediaPart, Message, ToolCallPart, ToolResultPart, ToolResultValue};
use oc_core::project::{Resolved, Vcs};
use oc_core::project_fallback::{Attachments, Lookup, Resolver, attachments};
use parking_lot::Mutex;
use serde_json::{Value, json};

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = oc_util::fs::canonicalize(dir.path()).unwrap();
    (dir, path)
}

/// OpenCode's folders under `root`, laid out as on a Linux home.
fn global(root: &Path) -> oc_util::Global {
    let home = root.join("home");
    oc_util::Global {
        data: home.join(".local/share/opencode"),
        config: home.join(".config/opencode"),
        cache: home.join(".cache/opencode"),
        state: home.join(".local/state/opencode"),
        tmp: root.join("tmp/opencode"),
        bin: home.join(".cache/opencode/bin"),
        log: home.join(".local/share/opencode/log"),
        repos: home.join(".local/share/opencode/repos"),
        home,
    }
}

fn s(path: &Path) -> String {
    path.display().to_string()
}

fn directory_id(directory: &Path) -> String {
    oc_util::hash::fast(format!("directory:{}", directory.display()))
}

fn tool_step(name: &str, input: Value, id: &str) -> Vec<Message> {
    let call = ToolCallPart { id: id.into(), name: name.into(), namespace: None, input, provider_executed: None, cache: None, metadata: None, provider_metadata: None };
    let result: ToolResultPart = serde_json::from_value(json!({"id": id, "name": name, "result": {"type": "text", "value": "ok"}})).unwrap();
    assert!(matches!(result.result, ToolResultValue::Text(_)));
    vec![Message::assistant(vec![ContentPart::ToolCall(call)]), Message::tool(result)]
}

fn assistant(text: &str) -> Message {
    Message::assistant(vec![ContentPart::text(text)])
}

fn resolved_vcs(directory: &Path, id: &str) -> Resolved {
    Resolved {
        id: id.into(),
        previous: None,
        directory: directory.to_path_buf(),
        canonical: directory.to_path_buf(),
        vcs: Some(Vcs::Git { store: directory.join(".git") }),
        legacy: None,
    }
}

fn resolved_plain(directory: &Path) -> Resolved {
    Resolved { id: directory_id(directory), previous: None, directory: directory.to_path_buf(), canonical: directory.to_path_buf(), vcs: None, legacy: None }
}

/// A project lookup that records the directories asked for.
fn spy(resolver: impl Fn(&Path) -> Resolved + Send + Sync + 'static) -> (Arc<Mutex<Vec<PathBuf>>>, Lookup) {
    let calls: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let recorded = calls.clone();
    let lookup: Lookup = Arc::new(move |directory: PathBuf| {
        recorded.lock().push(directory.clone());
        let found = resolver(&directory);
        Box::pin(async move { found })
    });
    (calls, lookup)
}

async fn header(resolver: &Resolver, session: &str, fallback: &str, messages: &[Message]) -> String {
    resolver.resolve(session, fallback, messages, &Attachments::new()).await
}

fn git(directory: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(["-c", "user.email=t@example.com", "-c", "user.name=t", "-c", "init.defaultBranch=main", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(directory)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn git_available() -> bool {
    std::process::Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success())
}

fn file_url(path: &Path) -> String {
    url::Url::from_file_path(path).unwrap().to_string()
}

// "does zero fallback lookups and keeps session.projectID when location already has VCS"
#[tokio::test]
async fn does_zero_fallback_lookups_when_the_location_already_has_vcs() {
    let (_dir, base) = tmp();
    let other = base.join("work/other-repo");
    let (calls, lookup) = spy(move |directory| resolved_vcs(directory, "proj_other_repo"));
    let resolver = Resolver::with_lookup(&base.join("work/main-repo"), true, &global(&base), lookup);
    let mut messages = vec![Message::user_text("edit other repo")];
    messages.extend(tool_step("edit", json!({"path": s(&other.join("src/index.ts")), "oldString": "a", "newString": "b"}), "call_1"));
    assert_eq!(header(&resolver, "ses_project_fallback", "proj_main_repo", &messages).await, "proj_main_repo");
    assert!(calls.lock().is_empty());
}

// "resolves across turns outside Git, carries forward, switches repos, and uses structured file:// attachments"
#[tokio::test]
async fn resolves_across_turns_outside_git_carries_forward_and_switches_repositories() {
    if !git_available() {
        return;
    }
    let (_dir, base) = tmp();
    let (home, repo_a, repo_b) = (base.join("home"), base.join("repo-a"), base.join("repo-b"));
    std::fs::create_dir_all(&home).unwrap();
    for (repo, remote) in [(&repo_a, "https://github.com/Example/Repo-A.git"), (&repo_b, "https://github.com/Example/Repo-B.git")] {
        std::fs::create_dir_all(repo.join("src")).unwrap();
        git(repo, &["init", "-q"]);
        git(repo, &["commit", "-q", "--allow-empty", "-m", "root"]);
        git(repo, &["remote", "add", "origin", remote]);
    }
    let (file_a, file_b) = (repo_a.join("src/a.ts"), repo_b.join("src/b.ts"));
    std::fs::write(&file_a, "export const a = 1\n").unwrap();
    std::fs::write(&file_b, "export const b = 2\n").unwrap();
    let id_a = oc_core::project::resolve(&repo_a).await.id;
    let id_b = oc_core::project::resolve(&repo_b).await.id;
    assert_eq!(id_a, oc_util::hash::fast("git-remote:github.com/example/repo-a"));
    assert_ne!(id_a, id_b);

    let own = directory_id(&home);
    let resolver = Resolver::new(&home, false, &global(&base));

    // Turn 1 step 1 (no attachments): keeps session.projectID
    assert_eq!(header(&resolver, "ses_turns", &own, &[Message::user_text("hello")]).await, own);

    // Turn 1 step 1 with structured replay attachment (even when file.name is a bare basename)
    let stored: oc_schema::Message = serde_json::from_value(json!({
        "type": "user", "id": "msg_u1", "time": {"created": 0}, "text": "check this file",
        "files": [{"data": "ZXhwb3J0IGNvbnN0IGEgPSAx", "mime": "text/plain", "name": "a.ts", "source": {"type": "uri", "uri": file_url(&file_a)}}],
    }))
    .unwrap();
    let model = oc_schema::types::ModelRef { id: "gpt-5.5".into(), provider_id: "test".into(), variant: None };
    let replayed = oc_core::lower::to_request_messages(std::slice::from_ref(&stored), &model, None, None, None);
    assert!(replayed.iter().any(|message| message.id.as_deref() == Some("msg_u1")), "{replayed:?}");
    let attached = attachments(std::slice::from_ref(&stored));
    assert_eq!(resolver.resolve("ses_attach_replay", &own, &replayed, &attached).await, id_a);
    // Without the stored message's files the same request names nothing.
    assert_eq!(header(&resolver, "ses_attach_none", &own, &replayed).await, own);

    // Turn 1 step 1 with structured file:// MediaPart
    let media = MediaPart { media: oc_ai::media::MediaAsset::url(file_url(&file_a), Some("application/pdf".into())), filename: None, cache: None, metadata: None, provider_metadata: None };
    assert_eq!(header(&resolver, "ses_attach_media", &own, &[Message::user(vec![ContentPart::Media(media)])]).await, id_a);

    // Turn 1 step 2 (read in repoA) -> Turn 2 chat-only (carries repoA) -> Turn 3 edit in repoB (switches)
    let mut turn1 = vec![Message::user_text("inspect repo a")];
    turn1.extend(tool_step("read", json!({"path": s(&file_a)}), "c1"));
    assert_eq!(header(&resolver, "ses_turns", &own, &turn1).await, id_a);
    let mut turn2 = turn1.clone();
    turn2.extend([assistant("Looks good."), Message::user_text("Summarize?")]);
    assert_eq!(header(&resolver, "ses_turns", &own, &turn2).await, id_a);
    let mut turn3 = turn2.clone();
    turn3.extend([assistant("Summary..."), Message::user_text("Now edit repo B")]);
    turn3.extend(tool_step("edit", json!({"path": s(&file_b), "oldString": "2", "newString": "3"}), "c2"));
    assert_eq!(header(&resolver, "ses_turns", &own, &turn3).await, id_b);
    // A session that starts from the whole history comes to the same answer as the one that followed it step by step.
    assert_eq!(header(&resolver, "ses_whole", &own, &turn3).await, id_b);
    assert_eq!(header(&resolver, "ses_whole_2", &own, &turn2).await, id_a);

    // Reading a repository directory directly and editing via relative path both resolve
    let mut list = vec![Message::user_text("list repo A")];
    list.extend(tool_step("read", json!({"path": s(&repo_a)}), "c3"));
    assert_eq!(header(&resolver, "ses_dir_read", &own, &list).await, id_a);
    let mut relative = vec![Message::user_text("edit relative path")];
    relative.extend(tool_step("edit", json!({"path": "../repo-b/src/b.ts", "oldString": "2", "newString": "3"}), "c4"));
    assert_eq!(header(&resolver, "ses_rel", &own, &relative).await, id_b);
    // `~` is the home folder, a `file:` URL is its path, and a `local:` path is this machine's.
    let resolver = Resolver::new(&base, false, &oc_util::Global { home: repo_a.clone(), ..global(&base) });
    for (session, path) in [("ses_home", "~/src/a.ts".to_string()), ("ses_url", file_url(&file_a)), ("ses_local", format!("local:{}", s(&file_a)))] {
        let mut messages = vec![Message::user_text("edit")];
        messages.extend(tool_step("write", json!({"path": path, "content": "x"}), "c5"));
        if cfg!(unix) {
            assert_eq!(header(&resolver, session, &own, &messages).await, id_a, "{path}");
        }
    }
    // Another machine's path, a URL and a data URL name no folder here.
    for (session, path) in [("ses_machine", format!("gpu:{}", s(&file_a))), ("ses_http", "https://example.com/src/a.ts".to_string()), ("ses_data", "data:text/plain,hi".to_string())] {
        let mut messages = vec![Message::user_text("edit")];
        messages.extend(tool_step("write", json!({"path": path, "content": "x"}), "c6"));
        assert_eq!(header(&resolver, session, &own, &messages).await, own, "{path}");
    }
}

// "prefers writes and explicit shell workdir over reads, ignores prose attachments and shell commands"
#[tokio::test]
async fn prefers_writes_and_explicit_shell_workdir_over_reads() {
    let (_dir, base) = tmp();
    let work = base.join("work");
    let repos = ["ref", "edit", "write", "patch", "shell", "moved", "cd"].map(|name| (work.join(format!("{name}-repo")), format!("proj_{name}")));
    let known = repos.clone();
    let (calls, lookup) = spy(move |directory| match known.iter().find(|(root, _)| directory.starts_with(root)) {
        Some((root, id)) => resolved_vcs(root, id),
        None => resolved_plain(directory),
    });
    let resolver = Resolver::with_lookup(&base.join("home/user"), false, &global(&base), lookup);
    let own = "proj_home";
    let at = |name: &str, rest: &str| s(&work.join(format!("{name}-repo")).join(rest));
    let read_ref = || tool_step("read", json!({"path": at("ref", "src/ref.ts")}), "c2");

    // Bare filename in rendered "Attached file: package.json" prose is NOT scraped or resolved against session dir
    assert_eq!(header(&resolver, "ses_prose", own, &[Message::user_text("\n\nAttached file: package.json\n\n{}")]).await, own);
    assert!(calls.lock().is_empty());

    // edit beats newer read/grep/glob in the same turn
    let mut messages = vec![Message::user_text("edit and cross-check reference")];
    messages.extend(tool_step("edit", json!({"path": at("edit", "src/a.ts"), "oldString": "x", "newString": "y"}), "c1"));
    messages.extend(read_ref());
    messages.extend(tool_step("grep", json!({"pattern": "foo", "path": at("ref", "src")}), "c3"));
    messages.extend(tool_step("glob", json!({"pattern": "*.ts", "path": at("ref", "")}), "c4"));
    assert_eq!(header(&resolver, "ses_edit", own, &messages).await, "proj_edit");

    // write beats read
    let mut messages = vec![Message::user_text("write file")];
    messages.extend(tool_step("write", json!({"path": at("write", "src/new.ts"), "content": "hi"}), "c1"));
    messages.extend(read_ref());
    assert_eq!(header(&resolver, "ses_write", own, &messages).await, "proj_write");

    // patch beats read (parsed like the patch tool does)
    let patch_text = ["*** Begin Patch".to_string(), format!("*** Update File: {}", at("patch", "src/app.ts")), "@@".into(), "-a".into(), "+b".into(), "*** End Patch".into()].join("\n");
    let mut messages = vec![Message::user_text("apply patch")];
    messages.extend(tool_step("patch", json!({"patchText": patch_text}), "c1"));
    messages.extend(read_ref());
    assert_eq!(header(&resolver, "ses_patch", own, &messages).await, "proj_patch");
    // The last file a patch names counts first, a move's destination before its source.
    let patch_text = [
        "*** Begin Patch".to_string(),
        format!("*** Update File: {}", at("patch", "src/app.ts")),
        format!("*** Move to: {}", at("moved", "src/app.ts")),
        "@@".into(),
        "-a".into(),
        "+b".into(),
        "*** End Patch".into(),
    ]
    .join("\n");
    let mut messages = vec![Message::user_text("move by patch")];
    messages.extend(tool_step("patch", json!({"patchText": patch_text}), "c1"));
    assert_eq!(header(&resolver, "ses_patch_move", own, &messages).await, "proj_moved");
    // A patch for another environment names no folder here.
    let foreign = ["*** Begin Patch".to_string(), "*** Environment ID: gpu".into(), format!("*** Update File: {}", at("patch", "src/app.ts")), "@@".into(), "-a".into(), "+b".into(), "*** End Patch".into()].join("\n");
    let mut messages = vec![Message::user_text("apply elsewhere")];
    messages.extend(tool_step("patch", json!({"patchText": foreign}), "c1"));
    assert_eq!(header(&resolver, "ses_patch_foreign", own, &messages).await, own);

    // shell workdir beats read, while arbitrary `cd ...` commands without workdir are ignored
    let mut messages = vec![Message::user_text("run tests")];
    messages.extend(tool_step("shell", json!({"command": "bun test", "workdir": at("shell", "")}), "c1"));
    messages.extend(read_ref());
    assert_eq!(header(&resolver, "ses_shell", own, &messages).await, "proj_shell");
    let mut messages = vec![Message::user_text("run cd command")];
    messages.extend(tool_step("shell", json!({"command": format!("cd {} && git status", at("shell", ""))}), "c1"));
    assert_eq!(header(&resolver, "ses_cd_cmd", own, &messages).await, own);

    // The `cd` tool, and the names a V1 history used.
    let mut messages = vec![Message::user_text("change folder")];
    messages.extend(tool_step("cd", json!({"path": at("cd", "")}), "c1"));
    messages.extend(read_ref());
    assert_eq!(header(&resolver, "ses_cd", own, &messages).await, "proj_cd");
    let mut messages = vec![Message::user_text("old names")];
    messages.extend(tool_step("bash", json!({"command": "ls", "workdir": at("shell", "")}), "c1"));
    assert_eq!(header(&resolver, "ses_bash", own, &messages).await, "proj_shell");
    let mut messages = vec![Message::user_text("old names")];
    messages.extend(tool_step("edit", json!({"filePath": at("edit", "a.ts")}), "c1"));
    assert_eq!(header(&resolver, "ses_file_path", own, &messages).await, "proj_edit");

    // A read counts when the turn wrote nothing, and a later turn's read beats an earlier turn's write.
    let mut messages = vec![Message::user_text("first")];
    messages.extend(tool_step("write", json!({"path": at("write", "a.ts"), "content": "x"}), "c1"));
    messages.push(Message::user_text("second"));
    messages.extend(read_ref());
    assert_eq!(header(&resolver, "ses_later_read", own, &messages).await, "proj_ref");

    // A namespaced (MCP) call and one the provider ran are not this host's tools.
    let mut call = tool_step("write", json!({"path": at("write", "a.ts"), "content": "x"}), "c1");
    if let ContentPart::ToolCall(part) = &mut call[0].content[0] {
        part.namespace = Some("server".into());
    }
    let mut messages = vec![Message::user_text("mcp")];
    messages.extend(call);
    assert_eq!(header(&resolver, "ses_namespaced", own, &messages).await, own);
    let mut call = tool_step("write", json!({"path": at("write", "a.ts"), "content": "x"}), "c1");
    if let ContentPart::ToolCall(part) = &mut call[0].content[0] {
        part.provider_executed = Some(true);
    }
    let mut messages = vec![Message::user_text("hosted")];
    messages.extend(call);
    assert_eq!(header(&resolver, "ses_hosted", own, &messages).await, own);
    assert!(!calls.lock().is_empty());
}

// "ignores OpenCode internal data, config, cache, state, and tmp paths"
#[tokio::test]
async fn ignores_opencodes_own_data_config_cache_state_and_tmp_paths() {
    let (_dir, base) = tmp();
    let global = global(&base);
    let (calls, lookup) = spy(|directory| resolved_vcs(directory, "proj_should_not_be_used"));
    let resolver = Resolver::with_lookup(&global.home, false, &global, lookup);
    let files = [
        s(&global.data.join("scratch/note.md")),
        s(&global.data.join("repos/some-repo/README.md")),
        s(&global.config.join("skills/my-skill/SKILL.md")),
        "~/.local/share/opencode/scratch/tilde-note.md".to_string(),
        "~/.config/opencode/skills/tilde-skill/SKILL.md".to_string(),
        s(&global.cache.join("models.json")),
        s(&global.state.join("kv.json")),
        s(&global.tmp.join("temp.txt")),
    ];
    let mut messages = vec![Message::user_text("inspect opencode files")];
    for (index, file) in files.iter().enumerate() {
        messages.extend(tool_step("edit", json!({"path": file, "oldString": "a", "newString": "b"}), &format!("c{index}")));
    }
    assert_eq!(header(&resolver, "ses_project_fallback", "proj_home", &messages).await, "proj_home");
    assert!(calls.lock().is_empty(), "{:?}", calls.lock());

    // A link that leads into one of those folders is its folder.
    #[cfg(unix)]
    {
        std::fs::create_dir_all(global.data.join("repos/linked")).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(global.data.join("repos/linked"), &link).unwrap();
        let mut messages = vec![Message::user_text("through a link")];
        messages.extend(tool_step("write", json!({"path": s(&link.join("a.md")), "content": "x"}), "c1"));
        assert_eq!(header(&resolver, "ses_link", "proj_home", &messages).await, "proj_home");
        assert!(calls.lock().is_empty(), "{:?}", calls.lock());
    }
}

// "does not override session.projectID for non-git dirs or empty git repos without remote/commits"
#[tokio::test]
async fn does_not_override_the_session_project_for_plain_folders_or_empty_repositories() {
    if !git_available() {
        return;
    }
    let (_dir, base) = tmp();
    let (home, plain, empty) = (base.join("home"), base.join("plain-dir"), base.join("empty-git"));
    for directory in [&home, &plain, &empty] {
        std::fs::create_dir_all(directory).unwrap();
    }
    git(&empty, &["init", "-q"]);
    std::fs::write(plain.join("notes.txt"), "hello").unwrap();
    std::fs::write(empty.join("README.md"), "hello").unwrap();
    let own = directory_id(&home);
    let resolver = Resolver::new(&home, false, &global(&base));
    for (session, file) in [("ses_plain", plain.join("notes.txt")), ("ses_empty_git", empty.join("README.md"))] {
        let mut messages = vec![Message::user_text("edit")];
        messages.extend(tool_step("edit", json!({"path": s(&file), "oldString": "hello", "newString": "world"}), "call_1"));
        assert_eq!(header(&resolver, session, &own, &messages).await, own, "{session}");
    }
}

// "caches directory lookups and uses an incremental per-session cursor that resets on rewind"
#[tokio::test]
async fn caches_directory_lookups_and_scans_only_new_messages_until_a_rewind() {
    let (_dir, base) = tmp();
    let work = base.join("work");
    let (cached, reference) = (work.join("cached-repo"), work.join("ref-repo"));
    let known = [(cached.clone(), "proj_cached"), (reference.clone(), "proj_ref")];
    let (calls, lookup) = spy(move |directory| match known.iter().find(|(root, _)| directory.starts_with(root)) {
        Some((root, id)) => resolved_vcs(root, id),
        None => resolved_plain(directory),
    });
    let resolver = Resolver::with_lookup(&base.join("home/user"), false, &global(&base), lookup);
    let own = "proj_home";

    // Directory cache: repeat files in same dir only resolve once (positive and negative)
    let mut step2 = vec![Message::user_text("work in repo")];
    step2.extend(tool_step("edit", json!({"path": s(&cached.join("src/a.ts")), "oldString": "1", "newString": "2"}), "c1"));
    let mut step3 = step2.clone();
    step3.extend(tool_step("edit", json!({"path": s(&cached.join("src/b.ts")), "oldString": "1", "newString": "2"}), "c2"));
    assert_eq!(header(&resolver, "ses_cache", own, &step2).await, "proj_cached");
    assert_eq!(header(&resolver, "ses_cache", own, &step3).await, "proj_cached");
    assert_eq!(calls.lock().len(), 1);

    // Same-turn read after write keeps write without resolving reference repo
    let mut step4 = step3.clone();
    step4.extend(tool_step("read", json!({"path": s(&reference.join("src/r.ts"))}), "c3"));
    assert_eq!(header(&resolver, "ses_cache", own, &step4).await, "proj_cached");
    assert_eq!(calls.lock().len(), 1);

    // Incremental cursor: appending messages in a long session outside Git does not look earlier messages up again,
    // even once the directory cache forgot them (a miss here is cached like a hit, so count the scan by its lookups
    // of a directory only the first message names).
    let mut initial = vec![Message::user_text("start")];
    initial.extend(tool_step("edit", json!({"path": s(&base.join("tmp/non-git-dir/a.txt")), "oldString": "1", "newString": "2"}), "nc1"));
    assert_eq!(header(&resolver, "ses_cursor", own, &initial).await, own);
    assert_eq!(calls.lock().len(), 2);
    let mut extended = initial.clone();
    extended.extend([assistant("ok"), Message::user_text("follow up 1")]);
    assert_eq!(header(&resolver, "ses_cursor", own, &extended).await, own);
    assert_eq!(calls.lock().len(), 2);
    // The same history again reads nothing at all.
    assert_eq!(header(&resolver, "ses_cursor", own, &extended).await, own);
    assert_eq!(calls.lock().len(), 2);

    // Rewind (`messages.length < prevCount`) re-scans cleanly
    assert_eq!(header(&resolver, "ses_cache", own, &[Message::user_text("work in repo")]).await, own);
    // And the history after the rewind counts from there.
    assert_eq!(header(&resolver, "ses_cache", own, &step2).await, "proj_cached");
    assert_eq!(calls.lock().len(), 2);
    // No messages at all forget the session.
    assert_eq!(header(&resolver, "ses_cache", own, &[]).await, own);
}

/// A turn that stays in the folders it already tried still stops at 32 distinct folders (`MAX_CANDIDATES`), so a
/// request never looks an unbounded history up.
#[tokio::test]
async fn stops_after_thirty_two_distinct_folders() {
    let (_dir, base) = tmp();
    let repo = base.join("work/repo");
    let known = repo.clone();
    let (calls, lookup) = spy(move |directory| if directory.starts_with(&known) { resolved_vcs(&known, "proj_repo") } else { resolved_plain(directory) });
    let resolver = Resolver::with_lookup(&base.join("home"), false, &global(&base), lookup);
    let mut messages = vec![Message::user_text("first")];
    messages.extend(tool_step("write", json!({"path": s(&repo.join("a.ts")), "content": "x"}), "c0"));
    messages.push(Message::user_text("then many plain folders"));
    for index in 0..40 {
        messages.extend(tool_step("write", json!({"path": s(&base.join(format!("plain/{index}/a.ts"))), "content": "x"}), &format!("c{}", index + 1)));
    }
    assert_eq!(header(&resolver, "ses_capped", "proj_home", &messages).await, "proj_home");
    assert_eq!(calls.lock().len(), 32);
}

// "retries a timed-out lookup after the failure TTL instead of pinning null in the session cursor"
#[tokio::test(start_paused = true)]
async fn retries_a_timed_out_lookup_after_the_failure_ttl() {
    let base = PathBuf::from(if cfg!(windows) { "C:\\oc-fallback" } else { "/oc-fallback" });
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = attempts.clone();
    let lookup: Lookup = Arc::new(move |directory: PathBuf| {
        let attempt = counted.fetch_add(1, Ordering::SeqCst) + 1;
        Box::pin(async move {
            if attempt == 1 {
                std::future::pending::<()>().await;
            }
            resolved_vcs(&directory, "proj_recovered")
        })
    });
    let resolver = Resolver::with_lookup(&base.join("home/user"), false, &global(&base), lookup);
    let own = "proj_home";
    let mut messages = vec![Message::user_text("edit slow repo")];
    messages.extend(tool_step("edit", json!({"path": s(&base.join("work/slow-repo/src/index.ts")), "oldString": "a", "newString": "b"}), "call_1"));

    // First request hits the 2s resolve timeout -> falls back to session.projectID
    let started = tokio::time::Instant::now();
    assert_eq!(header(&resolver, "ses_retry", own, &messages).await, own);
    assert_eq!(started.elapsed(), oc_core::project_fallback::RESOLVE_TIMEOUT);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    // Within the 30s failure TTL, the cached transient miss prevents hammering
    assert_eq!(header(&resolver, "ses_retry", own, &messages).await, own);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    tokio::time::advance(oc_core::project_fallback::FAILURE_TTL - Duration::from_secs(1)).await;
    assert_eq!(header(&resolver, "ses_retry", own, &messages).await, own);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    // After the 30s failure TTL expires, the same session retries and resolves the Git repo
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(header(&resolver, "ses_retry", own, &messages).await, "proj_recovered");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    // A project found earlier is kept while a newer folder's lookup is failing.
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = attempts.clone();
    let slow = base.join("work/slow-repo");
    let lookup: Lookup = Arc::new(move |directory: PathBuf| {
        counted.fetch_add(1, Ordering::SeqCst);
        let hangs = directory.starts_with(&slow);
        Box::pin(async move {
            if hangs {
                std::future::pending::<()>().await;
            }
            resolved_vcs(&directory, "proj_first")
        })
    });
    let resolver = Resolver::with_lookup(&base.join("home/user"), false, &global(&base), lookup);
    let mut first = vec![Message::user_text("edit")];
    first.extend(tool_step("write", json!({"path": s(&base.join("work/first/a.ts")), "content": "x"}), "c1"));
    assert_eq!(header(&resolver, "ses_keep", own, &first).await, "proj_first");
    let mut second = first.clone();
    second.push(Message::user_text("now the slow one"));
    second.extend(tool_step("write", json!({"path": s(&base.join("work/slow-repo/a.ts")), "content": "x"}), "c2"));
    assert_eq!(header(&resolver, "ses_keep", own, &second).await, "proj_first");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}
