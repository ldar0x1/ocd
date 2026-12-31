//! permission.test.ts "Permission path rules" (2.7.0, #75588) and the replies that settle once (#75987).
//!
//! Upstream runs these against a POSIX location, a POSIX workspace sandbox and a Windows workspace. Here the
//! location's path rules are data ([`PermissionLocation`]), so every case runs on every platform.

use super::*;
use oc_config::policy::Statement;
use oc_config::schema::{PolicyAction, PolicyEffect};

/// Configured rules, saved approvals, managed policy statements and the session's location.
struct PathCtx {
    rules: Mutex<Ruleset>,
    saved: Mutex<Vec<PermissionRule>>,
    policies: Mutex<Vec<Statement>>,
    location: Mutex<Option<PermissionLocation>>,
    replies: Mutex<Vec<String>>,
    /// What saving an "Allow always" fails with.
    save_error: Mutex<Option<String>>,
}

impl PathCtx {
    fn at(directory: &str, windows: bool, cross_environment: bool) -> Arc<Self> {
        Arc::new(PathCtx {
            rules: Mutex::new(vec![]),
            saved: Mutex::new(vec![]),
            policies: Mutex::new(vec![]),
            location: Mutex::new(Some(PermissionLocation { directory: directory.into(), windows, cross_environment })),
            replies: Mutex::new(vec![]),
            save_error: Mutex::new(None),
        })
    }

    /// A POSIX location at `/project` with `machines` on, as upstream's default runner.
    fn posix() -> Arc<Self> {
        Self::at("/project", false, true)
    }

    fn rules(&self, rules: &[(&str, &str, Effect)]) {
        *self.rules.lock() = rules.iter().map(|(action, resource, effect)| rule(action, resource, *effect)).collect();
    }

    fn policies(&self, list: &[(&str, &str, &str)]) {
        *self.policies.lock() = list.iter().map(|(action, resource, effect)| statement(action, resource, effect)).collect();
    }
}

impl PermissionContext for PathCtx {
    fn configured(&self, _session_id: &str, _agent: Option<&str>) -> Option<Ruleset> {
        Some(self.rules.lock().clone())
    }
    fn saved(&self, _session_id: &str) -> Vec<PermissionRule> {
        self.saved.lock().clone()
    }
    fn save(&self, _session_id: &str, action: &str, resources: &[String]) -> Result<(), String> {
        if let Some(error) = self.save_error.lock().clone() {
            return Err(error);
        }
        self.saved.lock().extend(resources.iter().map(|r| rule(action, r, Effect::Allow)));
        Ok(())
    }
    fn location(&self, _session_id: &str) -> Option<PermissionLocation> {
        self.location.lock().clone()
    }
    fn publish(&self, kind: &str, data: Value) {
        if kind == "permission.replied" {
            self.replies.lock().push(data["reply"].as_str().unwrap().to_string());
        }
    }
    fn policies(&self, _session_id: &str) -> Vec<Statement> {
        self.policies.lock().clone()
    }
}

fn rule(action: &str, resource: &str, effect: Effect) -> PermissionRule {
    PermissionRule { action: action.into(), resource: resource.into(), effect }
}

fn statement(action: &str, resource: &str, effect: &str) -> Statement {
    Statement {
        action: PolicyAction::parse(action).unwrap(),
        resource: resource.to_string(),
        effect: PolicyEffect::parse(effect).unwrap(),
        message: oc_config::policy::CONFIGURATION_POLICY_MESSAGE.into(),
    }
}

const TOOL: &str = "tool.use";
const AUTO: &str = "experimental.tool.auto";
const SAVE: &str = "experimental.permission.save";
const ALLOW_ALL: (&str, &str, Effect) = ("*", "*", Effect::Allow);

fn assertion(action: &str, resources: &[&str], save: Option<&[&str]>, options: AssertOptions) -> AssertInput {
    AssertInput {
        id: None,
        session_id: "ses_test".into(),
        action: action.into(),
        resources: resources.iter().map(|r| r.to_string()).collect(),
        save: save.map(|s| s.iter().map(|r| r.to_string()).collect()),
        metadata: None,
        source: None,
        agent: None,
        options,
    }
}

fn within(directory: &str) -> AssertOptions {
    AssertOptions { aliases: None, directory: Some(directory.into()) }
}

/// `check(action, expected, ...resources)`: each resource alone evaluates to `expected`.
async fn check(perms: &Permissions, action: &str, expected: Effect, resources: &[&str]) {
    let mut got = vec![];
    for resource in resources {
        got.push((*resource, perms.ask(assertion(action, &[resource], None, AssertOptions::default())).await.unwrap().1));
    }
    assert_eq!(got, resources.iter().map(|r| (*r, expected)).collect::<Vec<_>>(), "{action}");
}

/// `askOnce(input, opts)`: the request asks; answered once, it is returned as it was pending.
async fn ask_once(perms: &Permissions, input: AssertInput) -> Request {
    let (id, effect) = perms.ask(input).await.unwrap();
    assert_eq!(effect, Effect::Ask);
    let pending = perms.get(&id).unwrap();
    perms.reply(&id, Reply::Once, None).await.unwrap();
    pending
}

fn required(request: &Request) -> Option<Value> {
    request.metadata.as_ref().and_then(|m| m.get("required").cloned())
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// "matches absolute and wildcard policies while keeping requests relative"
#[tokio::test]
async fn matches_absolute_and_wildcard_policies_while_keeping_requests_relative() {
    let ctx = PathCtx::posix();
    ctx.rules(&[("read", "*", Effect::Allow), ("edit", "*", Effect::Ask)]);
    ctx.saved.lock().push(rule("edit", "*", Effect::Allow));
    ctx.policies(&[
        (TOOL, "read:/project/secret.json", "deny"),
        (TOOL, "edit:/project/sub/*", "deny"),
        (TOOL, "read:/other/secret.json", "deny"),
        (TOOL, "read:*/project/wild/*", "deny"),
        (AUTO, "edit:/project/auto.json", "deny"),
        (AUTO, "read:*/project/auto/*", "deny"),
        (SAVE, "edit:/project/nosave.json", "deny"),
        (SAVE, "edit:../other/nosave.json", "allow"),
        (SAVE, "edit:/other/nosave.json", "deny"),
    ]);
    let perms = Permissions::new(ctx.clone());
    // The request a caller is refused keeps the resource it asked for.
    let blocked = perms.assert(assertion("read", &["secret.json"], None, AssertOptions::default())).await.unwrap_err();
    let PermissionError::Blocked { resources, .. } = blocked else { panic!("{blocked:?}") };
    assert_eq!(resources, strings(&["secret.json"]));
    check(&perms, "read", Effect::Deny, &["../other/secret.json", "wild/key"]).await;
    check(&perms, "edit", Effect::Deny, &["sub/secret.json"]).await;
    check(&perms, "read", Effect::Allow, &["public.json"]).await;
    check(&perms, "edit", Effect::Allow, &["public.json"]).await;
    let ask_edit = |resource: &'static str| assertion("edit", &[resource], Some(&["*"]), AssertOptions::default());
    let shape = |r: Request| (r.resources.clone(), r.save.clone(), required(&r));
    assert_eq!(shape(ask_once(&perms, ask_edit("auto.json")).await), (strings(&["auto.json"]), None, Some(Value::Bool(true))));
    let auto = ask_once(&perms, assertion("read", &["auto/item.txt"], None, AssertOptions::default())).await;
    assert_eq!(auto.resources, strings(&["auto/item.txt"]));
    assert_eq!(shape(ask_once(&perms, ask_edit("nosave.json")).await), (strings(&["nosave.json"]), None, None));
    // The deny of the absolute path comes after the allow of the path as written.
    assert_eq!(ask_once(&perms, ask_edit("../other/nosave.json")).await.save, None);
}

/// "preserves last-match precedence, policy ordering, and unattended rules"
#[tokio::test]
async fn preserves_last_match_precedence_policy_ordering_and_unattended_rules() {
    let ctx = PathCtx::posix();
    ctx.rules(&[
        ("edit", "*", Effect::Deny),
        ("edit", "/project/plan/*", Effect::Allow),
        ("read", "*", Effect::Allow),
        ("read", "/project/secret.json", Effect::Ask),
        ("read", "/project/private/*", Effect::Deny),
        ("read", "/project/private/public.txt", Effect::Allow),
        ("read", "private/public.txt", Effect::Deny),
    ]);
    let perms = Permissions::new(ctx.clone());
    check(&perms, "edit", Effect::Allow, &["plan/work.md"]).await;
    check(&perms, "edit", Effect::Deny, &["other.md"]).await;
    check(&perms, "read", Effect::Deny, &["private/a.txt", "private/public.txt"]).await;
    let asked = ask_once(&perms, assertion("read", &["secret.json"], None, AssertOptions::default())).await;
    assert_eq!(asked.resources, strings(&["secret.json"]));

    ctx.rules(&[("edit", "*", Effect::Allow)]);
    ctx.policies(&[(TOOL, "edit:/project/*", "deny"), (TOOL, "edit:/project/public/*", "allow")]);
    check(&perms, "edit", Effect::Allow, &["public/ok.txt"]).await;
    check(&perms, "edit", Effect::Deny, &["secret.json"]).await;
    // An organization's policy loads first and so decides last: a later document's allows, of the path as written or
    // of its absolute form, don't lift it. (`statements` puts the earliest entry's statements last.)
    ctx.policies(&[(TOOL, "edit:secret.json", "allow"), (TOOL, "edit:/project/secret.json", "allow"), (TOOL, "edit:/project/*", "deny")]);
    check(&perms, "edit", Effect::Deny, &["secret.json"]).await;

    ctx.policies(&[]);
    ctx.rules(&[("read", "*", Effect::Ask)]);
    let rules = vec![rule("read", "/project/docs/*", Effect::Allow)];
    unattended(rules, check(&perms, "read", Effect::Allow, &["docs/guide.md"])).await;
}

/// "resolves against CurrentWorkingDirectory, directory override, and reply aliases". The session's working
/// directory reaches the service as the request's directory (`CoreHost::assert_input`), which also leaves another
/// environment's working directory out.
#[tokio::test]
async fn resolves_against_the_requests_directory_and_keeps_aliases_for_replies() {
    let ctx = PathCtx::posix();
    ctx.rules(&[("read", "*", Effect::Allow), ("read", "/other/secret.json", Effect::Deny)]);
    let perms = Permissions::new(ctx.clone());
    let secret = |options: AssertOptions| assertion("read", &["secret.json"], None, options);
    assert_eq!(perms.ask(secret(AssertOptions::default())).await.unwrap().1, Effect::Allow);
    assert_eq!(perms.ask(secret(within("/other"))).await.unwrap().1, Effect::Deny);
    assert_eq!(perms.ask(secret(within("/project"))).await.unwrap().1, Effect::Allow);

    ctx.rules(&[("read", "*", Effect::Ask)]);
    let first = perms.ask(assertion("read", &["a.txt"], None, within("/other"))).await.unwrap();
    let second = perms.ask(assertion("read", &["b.txt"], None, within("/other"))).await.unwrap();
    let pattern = perms.ask(assertion("read", &["*", "*.env"], None, AssertOptions::verbatim())).await.unwrap();
    assert_eq!([first.1, second.1, pattern.1], [Effect::Ask; 3]);
    let pending = || [&first.0, &second.0, &pattern.0].map(|id| perms.get(id).is_some());
    // Another request's "Allow always", by the patterns it saves.
    let always = |resource: &'static str, save: &'static str| {
        let perms = &perms;
        async move {
            let (id, _) = perms.ask(assertion("read", &[resource], Some(&[save]), AssertOptions::default())).await.unwrap();
            perms.reply(&id, Reply::Always, None).await.unwrap();
        }
    };
    always("c.txt", "/project/*").await;
    assert_eq!(pending(), [true, true, true]);
    // `/other/*` now allows both files under `/other`, by the aliases they were asked with; saved approvals may not
    // replay for `b.txt`.
    ctx.policies(&[(SAVE, "read:/other/b.txt", "deny")]);
    always("/other/d.txt", "/other/*").await;
    assert_eq!(pending(), [false, true, true]);
    for id in [&second.0, &pattern.0] {
        perms.reply(id, Reply::Once, None).await.unwrap();
    }
}

/// "keeps original save patterns when re-evaluating pending requests under save policies"
#[tokio::test]
async fn keeps_original_save_patterns_when_reevaluating_pending_requests() {
    let ctx = PathCtx::posix();
    ctx.saved.lock().push(rule("read", "*", Effect::Allow));
    ctx.policies(&[(SAVE, "read:*", "deny"), (SAVE, "read:/project/src/*", "allow")]);
    let perms = Permissions::new(ctx.clone());
    let guarded = perms.ask(assertion("read", &["src/index.ts"], Some(&["*"]), AssertOptions::default())).await.unwrap();
    assert_eq!(guarded.1, Effect::Ask);
    assert_eq!(perms.get(&guarded.0).unwrap().save, None);
    let other = perms.ask(assertion("edit", &["README.md"], Some(&["*"]), AssertOptions::default())).await.unwrap();
    perms.reply(&other.0, Reply::Always, None).await.unwrap();
    // The request shows no save patterns, but the `*` it asked to save still keeps saved approvals from replaying.
    assert_eq!(perms.list().into_iter().map(|r| r.id).collect::<Vec<_>>(), vec![guarded.0.clone()]);
    perms.reply(&guarded.0, Reply::Once, None).await.unwrap();
}

/// "skips non-relative and cross-environment resources while resolving local POSIX paths"
#[tokio::test]
async fn skips_non_relative_and_cross_environment_resources() {
    let ctx = PathCtx::posix();
    ctx.rules(&[
        ALLOW_ALL,
        ("read", "/project/*", Effect::Deny),
        ("read", "gpu:*", Effect::Ask),
        ("edit", "*", Effect::Ask),
        ("shell", "/project/*", Effect::Deny),
    ]);
    ctx.policies(&[(SAVE, "edit:/project/*", "deny")]);
    let perms = Permissions::new(ctx.clone());
    check(&perms, "read", Effect::Allow, &["", "*", "skill://guide/ref.md", "/a", "wrk_abc:C:/a", "wrk_abc:/a", "local:/a"]).await;
    check(&perms, "read", Effect::Deny, &["\\secret.json", "C:/secret.json", "D:secret.json", "./gpu:/work/a", "wrk_other:*"]).await;
    check(&perms, "read", Effect::Deny, &["docs:v2/secret.ts", "wrk_other:\\a", "local:\\a"]).await;
    // Only file resources are paths.
    check(&perms, "shell", Effect::Allow, &["secret.json"]).await;
    ask_once(&perms, assertion("read", &["gpu:/work/a"], None, AssertOptions::default())).await;
    let gpu = ask_once(&perms, assertion("edit", &["gpu:/work/a"], Some(&["gpu:*"]), AssertOptions::default())).await;
    let wrk = ask_once(&perms, assertion("edit", &["wrk_abc:/workspace/a"], Some(&["wrk_abc:*"]), AssertOptions::default())).await;
    assert_eq!([gpu.save, wrk.save], [Some(strings(&["gpu:*"])), Some(strings(&["wrk_abc:*"]))]);
    ctx.rules(&[("read", "*", Effect::Allow), ("read", "gpu:*", Effect::Deny)]);
    check(&perms, "read", Effect::Allow, &["./gpu:/work/a"]).await;
}

/// The paths upstream's `local` list resolves on this server whatever they look like.
const LOCAL: [&str; 7] = ["./gpu:/work/a", "ab://secret.json", "wrk_other:C:/a", "\\secret.json", "C:/secret.json", "*", "*.env"];

/// "resolves local POSIX paths through FileAccess when machines is off": with no other environment to name, a
/// resource that looks like a machine's path is a file in the project. (The `FileAccess` half is
/// `oc_tools::file_access`'s `aliases_are_the_absolute_paths_of_relative_resources`.)
#[tokio::test]
async fn resolves_every_relative_resource_when_no_other_environment_can_be_named() {
    let ctx = PathCtx::at("/project", false, false);
    ctx.rules(&[ALLOW_ALL]);
    ctx.policies(&[(TOOL, "edit:/project/*", "deny"), (TOOL, "read:/project/*", "deny")]);
    let perms = Permissions::new(ctx.clone());
    let paths = ["gpu:/work/a", "gpu:~/a", "gpu:C:/a", "gpu:\\a", "gpu:*", "__proto__"];
    for action in ["read", "edit"] {
        check(&perms, action, Effect::Deny, &paths).await;
        check(&perms, action, Effect::Deny, &LOCAL.into_iter().filter(|p| *p != "*" && *p != "ab://secret.json").collect::<Vec<_>>()).await;
    }
    // A pattern that matches everything and a URI are never paths.
    check(&perms, "read", Effect::Allow, &["*", "ab://secret.json"]).await;
}

/// "resolves prefixed local paths inside a POSIX workspace sandbox": a sandbox names no other environment.
#[tokio::test]
async fn resolves_prefixed_paths_inside_a_posix_workspace_sandbox() {
    let ctx = PathCtx::at("/project", false, false);
    ctx.rules(&[ALLOW_ALL]);
    ctx.policies(&[(TOOL, "edit:/project/*", "deny")]);
    let perms = Permissions::new(ctx.clone());
    check(&perms, "edit", Effect::Deny, &["local:C:/a", "local:\\a", "local:*", "gpu:/work/a", "wrk_other:C:/a", "\\a", "C:/a"]).await;
    check(&perms, "read", Effect::Allow, &["local:C:/a"]).await;
}

/// "matches absolute Windows rules and skips absolute or drive-relative inputs": a Windows workspace's resources
/// resolve by Windows rules on any server.
#[tokio::test]
async fn matches_absolute_windows_rules_and_skips_absolute_or_drive_relative_inputs() {
    let ctx = PathCtx::at("C:\\project", true, false);
    ctx.rules(&[ALLOW_ALL, ("read", "C:\\project\\ask.txt", Effect::Ask)]);
    ctx.policies(&[
        (TOOL, "read:C:/project/secret.json", "deny"),
        (TOOL, "edit:C:\\project\\sub\\*", "deny"),
        (TOOL, "read:c:/OTHER/secret.json", "deny"),
        (TOOL, "read:*/project/wild/*", "deny"),
    ]);
    let perms = Permissions::new(ctx.clone());
    check(&perms, "read", Effect::Deny, &["secret.json", "SECRET.JSON", "../other/secret.json", "wild/key"]).await;
    check(&perms, "edit", Effect::Deny, &["sub/secret.json", "sub\\secret.json"]).await;
    check(&perms, "read", Effect::Allow, &["public.json"]).await;
    let asked = ask_once(&perms, assertion("read", &["ask.txt"], None, AssertOptions::default())).await;
    assert_eq!(asked.resources, strings(&["ask.txt"]));
    ctx.policies(&[(TOOL, "read:C:/project/*", "deny"), (TOOL, "read:*/project/*", "deny")]);
    check(&perms, "read", Effect::Allow, &["\\a", "/a", "C:/a", "C:\\a", "D:secret.json", "C:secret.json"]).await;
}

/// `pathAliases`, one resource at a time.
#[test]
fn path_aliases_are_the_absolute_form_of_relative_resources() {
    let posix = |resource: &str| path_alias(false, "/project", true, resource);
    assert_eq!(posix("secret.json").as_deref(), Some("/project/secret.json"));
    assert_eq!(posix("../other/secret.json").as_deref(), Some("/other/secret.json"));
    assert_eq!(posix("./src/../a.txt").as_deref(), Some("/project/a.txt"));
    assert_eq!(posix("*.env").as_deref(), Some("/project/*.env"));
    for skipped in ["", "*", "skill://guide/ref.md", "/a", "/project/a", "gpu:/work/a", "wrk_abc:C:/a", "local:/a"] {
        assert_eq!(posix(skipped), None, "{skipped}");
    }
    // Without another environment to name, only the shape of the path itself counts.
    let alone = |resource: &str| path_alias(false, "/project", false, resource);
    assert_eq!(alone("gpu:/work/a").as_deref(), Some("/project/gpu:/work/a"));
    assert_eq!(alone("local:C:/a").as_deref(), Some("/project/local:C:/a"));
    assert_eq!(alone("skill://guide/ref.md"), None);
    // Windows rules: the absolute form is written with `/`, as file resources are.
    let windows = |resource: &str| path_alias(true, "C:\\project", false, resource);
    assert_eq!(windows("secret.json").as_deref(), Some("C:/project/secret.json"));
    assert_eq!(windows("sub\\secret.json").as_deref(), Some("C:/project/sub/secret.json"));
    assert_eq!(windows("..\\other\\a").as_deref(), Some("C:/other/a"));
    for skipped in ["\\a", "/a", "C:/a", "C:\\a", "D:secret.json", "C:secret.json", "\\\\server\\share\\a"] {
        assert_eq!(windows(skipped), None, "{skipped}");
    }
}

/// Exact aliases replace the ones a path would get; an empty set means the resources are matched as written.
#[tokio::test]
async fn exact_aliases_replace_path_aliases() {
    let ctx = PathCtx::posix();
    ctx.rules(&[ALLOW_ALL, ("read", "/project/*", Effect::Deny), ("read", "/elsewhere/*", Effect::Ask)]);
    let perms = Permissions::new(ctx.clone());
    let read = |options: AssertOptions| assertion("read", &["notes.md"], None, options);
    assert_eq!(perms.ask(read(AssertOptions::default())).await.unwrap().1, Effect::Deny);
    assert_eq!(perms.ask(read(AssertOptions::verbatim())).await.unwrap().1, Effect::Allow);
    let exact = AssertOptions { aliases: Some(HashMap::from([("notes.md".to_string(), strings(&["/elsewhere/notes.md"]))])), directory: None };
    let asked = ask_once(&perms, read(exact)).await;
    assert_eq!(asked.resources, strings(&["notes.md"]));
    // Other actions never get aliases, whatever the caller passes.
    let shell = AssertOptions { aliases: Some(HashMap::from([("notes.md".to_string(), strings(&["/project/notes.md"]))])), directory: None };
    ctx.rules(&[ALLOW_ALL, ("shell", "/project/*", Effect::Deny)]);
    assert_eq!(perms.ask(assertion("shell", &["notes.md"], None, shell)).await.unwrap().1, Effect::Allow);
    // A session with no location resolves nothing.
    *ctx.location.lock() = None;
    ctx.rules(&[ALLOW_ALL, ("read", "/project/*", Effect::Deny)]);
    assert_eq!(perms.ask(read(AssertOptions::default())).await.unwrap().1, Effect::Allow);
}

/// Waits until `id` is pending.
async fn pending(perms: &Permissions, id: &str) {
    while perms.get(id).is_none() {
        tokio::task::yield_now().await;
    }
}

fn waiting(perms: &Arc<Permissions>, id: &str) -> tokio::task::JoinHandle<Result<(), PermissionError>> {
    let mut input = assertion("read", &["src/index.ts"], Some(&["src/*"]), AssertOptions::default());
    input.id = Some(id.into());
    let perms = perms.clone();
    tokio::spawn(async move { perms.assert(input).await })
}

/// "settles a request once when two replies arrive together" (2.7.0, #75987): the first reply takes the request; the
/// second finds none, saves nothing and publishes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settles_a_request_once_when_two_replies_arrive_together() {
    for round in 0..50 {
        let ctx = PathCtx::posix();
        let perms = Arc::new(Permissions::new(ctx.clone()));
        let tool = waiting(&perms, "per_test");
        pending(&perms, "per_test").await;
        let reply = |reply: Reply| {
            let perms = perms.clone();
            tokio::spawn(async move { perms.reply("per_test", reply, None).await })
        };
        let (once, always) = (reply(Reply::Once), reply(Reply::Always));
        let results = [once.await.unwrap(), always.await.unwrap()];
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "round {round}: {results:?}");
        assert!(results.contains(&Err(ReplyError::NotFound("per_test".into()))), "round {round}: {results:?}");
        assert!(tool.await.unwrap().is_ok());
        assert!(perms.list().is_empty());
        // One reply was published, and rules were saved only if it was the "always".
        let replies = ctx.replies.lock().clone();
        assert_eq!(replies.len(), 1, "round {round}");
        assert_eq!(ctx.saved.lock().len(), usize::from(replies[0] == "always"), "round {round}");
    }
    // In order: the request is gone once answered.
    let ctx = PathCtx::posix();
    let perms = Arc::new(Permissions::new(ctx.clone()));
    let tool = waiting(&perms, "per_test");
    pending(&perms, "per_test").await;
    perms.reply("per_test", Reply::Once, None).await.unwrap();
    assert!(perms.list().is_empty());
    assert_eq!(perms.reply("per_test", Reply::Always, None).await, Err(ReplyError::NotFound("per_test".into())));
    assert!(tool.await.unwrap().is_ok());
    assert_eq!(*ctx.replies.lock(), vec!["once".to_string()]);
    assert!(ctx.saved.lock().is_empty());
}

/// "releases the tool when an always reply can't be saved" (2.7.0, #75987): the reply fails, and the tool it answered
/// goes on all the same.
#[tokio::test]
async fn releases_the_tool_when_an_always_reply_cant_be_saved() {
    let ctx = PathCtx::posix();
    *ctx.save_error.lock() = Some("disk full".into());
    let perms = Arc::new(Permissions::new(ctx.clone()));
    let tool = waiting(&perms, "per_test");
    pending(&perms, "per_test").await;
    let other = waiting(&perms, "per_other");
    pending(&perms, "per_other").await;
    assert_eq!(perms.reply("per_test", Reply::Always, None).await, Err(ReplyError::Save("disk full".into())));
    assert!(tool.await.unwrap().is_ok());
    // Nothing was saved, so nothing else is settled by it.
    assert_eq!(perms.list().into_iter().map(|r| r.id).collect::<Vec<_>>(), vec!["per_other".to_string()]);
    assert!(ctx.saved.lock().is_empty());
    perms.reply("per_other", Reply::Once, None).await.unwrap();
    assert!(other.await.unwrap().is_ok());
}
