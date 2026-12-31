//! Project identification (`core/src/project.ts` resolve, `core/src/git.ts`).

use std::path::{Path, PathBuf};
use std::process::Stdio;

use oc_util::hash;

pub const GLOBAL: &str = "global";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vcs {
    Git { store: PathBuf },
    Hg { store: PathBuf },
}

impl Vcs {
    pub fn kind(&self) -> &'static str {
        match self {
            Vcs::Git { .. } => "git",
            Vcs::Hg { .. } => "hg",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Resolved {
    pub id: String,
    /// The ID this directory's sessions were filed under before: the cached one (`<store>/opencode`), else `legacy`.
    pub previous: Option<String>,
    /// Worktree root of the directory.
    pub directory: PathBuf,
    /// Main worktree (canonical project directory).
    pub canonical: PathBuf,
    pub vcs: Option<Vcs>,
    /// The ID a release before 2.7.0 gave this repository, when it differs from `id` (`gitDiscover`'s `legacy`, which
    /// upstream carries beside the resolved project): [`persist`] moves what that ID owns to `id`.
    pub legacy: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GitRepo {
    pub git_directory: PathBuf,
    pub common_directory: PathBuf,
    pub worktree: PathBuf,
}

/// Runs Git; `None` when it could not start, else its exit code and stdout.
async fn git_status(cwd: &Path, args: &[&str]) -> Option<(i32, String)> {
    let out = tokio::process::Command::new(oc_git::process::git_executable())
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    Some((out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned()))
}

async fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    git_status(cwd, args).await.filter(|(code, _)| *code == 0).map(|(_, out)| out)
}

pub async fn discover_git(dir: &Path) -> Option<GitRepo> {
    let out = git(dir, &["rev-parse", "--git-dir", "--git-common-dir", "--show-toplevel"]).await?;
    let mut lines = out.lines();
    let abs = |p: &str| {
        let p = PathBuf::from(p.trim());
        let p = if p.is_absolute() { p } else { dir.join(p) };
        oc_util::fs::canonicalize(&p).unwrap_or(p)
    };
    Some(GitRepo { git_directory: abs(lines.next()?), common_directory: abs(lines.next()?), worktree: abs(lines.next()?) })
}

/// Hosts whose repository paths ignore case (`CASE_INSENSITIVE_HOSTS`).
const CASE_INSENSITIVE_HOSTS: [&str; 6] =
    ["github.com", "gitlab.com", "bitbucket.org", "dev.azure.com", "ssh.dev.azure.com", "vs-ssh.visualstudio.com"];

/// A parsed `origin` URL (`ParsedRemote`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRemote {
    /// `host/path`: the host lowercased, and the path too on a host that ignores case.
    pub normalized: String,
    /// What a release before 2.7.0 made of the same URL (host lowercased, `.git` stripped as written), when that
    /// differs. A userless SCP remote had no remote identity then, so it has none.
    pub legacy: Option<String>,
    /// `host:path` without `user@`, which a release before 2.7.0 did not take for a remote.
    pub userless_scp: bool,
}

/// `String.prototype.trim`.
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// `name.replace(/^\/+/, "").replace(/\.git\/?$/, "").replace(/\/+$/, "")`, the middle one ignoring case when asked.
fn clean_remote_path(name: &str, ignore_case: bool) -> &str {
    let name = name.trim_start_matches('/');
    let base = name.strip_suffix('/').unwrap_or(name);
    let bytes = base.as_bytes();
    let tail = &bytes[bytes.len().saturating_sub(4)..];
    let dot_git = if ignore_case { tail.eq_ignore_ascii_case(b".git") } else { tail == b".git" };
    let name = if dot_git { &base[..base.len() - 4] } else { name };
    name.trim_end_matches('/')
}

/// `remoteParts`.
fn remote_parts(host: &str, name: &str, userless_scp: bool) -> Option<ParsedRemote> {
    let lower_host = host.to_lowercase();
    let ignore_case = CASE_INSENSITIVE_HOSTS.contains(&lower_host.as_str());
    let pathname = clean_remote_path(name, ignore_case);
    if host.is_empty() || pathname.is_empty() {
        return None;
    }
    let normalized = format!("{lower_host}/{}", if ignore_case { pathname.to_lowercase() } else { pathname.to_string() });
    let legacy = format!("{lower_host}/{}", clean_remote_path(name, false));
    Some(ParsedRemote { legacy: (!userless_scp && legacy != normalized).then_some(legacy), normalized, userless_scp })
}

/// `parseRemote`: an `origin` URL as `host/path`. A URL (`scheme://`), or the SCP form `[user@]host:path`; a `file:`
/// URL, a local path and a Windows drive path are no remote.
pub fn parse_remote(input: &str) -> Option<ParsedRemote> {
    static DRIVE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"^[a-zA-Z]:[\\/]").unwrap());
    // `.` leaves out the line terminators, as in JavaScript.
    static SCP: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^([^@/\\:]+@)?([^/\\:]+):([^\n\r\u{2028}\u{2029}]+)$").unwrap());
    let value = js_trim(input);
    if value.is_empty() {
        return None;
    }
    if value.contains("://") {
        let parsed = url::Url::parse(value).ok()?;
        if parsed.scheme() == "file" {
            return None;
        }
        return remote_parts(parsed.host_str().unwrap_or(""), parsed.path(), false);
    }
    if value.get(..5).is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:")) || DRIVE.is_match(value) {
        return None;
    }
    let scp = SCP.captures(value)?;
    remote_parts(&scp[2], &scp[3], scp.get(1).is_none())
}

/// `remoteID`: the project ID of a repository with this `origin` URL.
pub fn remote_id(input: &str) -> Option<String> {
    parse_remote(input).map(|parsed| hash::fast(format!("git-remote:{}", parsed.normalized)))
}

/// `cachedID`: a cached project ID as read from its file; an empty one, or a corrupt one holding control characters
/// (2.3.1, #62576), is none.
pub fn cached_id(raw: &str) -> Option<String> {
    let value = js_trim(raw);
    (!value.is_empty() && !value.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}')).then(|| value.to_string())
}

/// The project ID cached in the VCS directory (read only, never written).
fn cached(store: &Path) -> Option<String> {
    std::fs::read_to_string(store.join("opencode")).ok().and_then(|raw| cached_id(&raw))
}

/// Walk up for the first `.git` or `.hg`.
fn find_vcs(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(d) = dir {
        for name in [".git", ".hg"] {
            let p = d.join(name);
            if p.exists() {
                return Some(p);
            }
        }
        dir = d.parent();
    }
    None
}

/// `remote(repo)`'s answer: the ID of the normalized `origin` URL, and the one a release before 2.7.0 gave it.
struct Origin {
    id: String,
    legacy: Option<String>,
    userless_scp: bool,
}

/// `remote(repo)`: the hashed normalized `origin` URL. `Err` when Git could not answer (exit 2,
/// no such remote, is `Ok(None)`).
async fn remote(repo: &GitRepo) -> Result<Option<Origin>, ()> {
    let (code, out) = git_status(&repo.worktree, &["remote", "get-url", "origin"]).await.ok_or(())?;
    match code {
        0 => Ok(Some(out.trim().to_string()).filter(|origin| !origin.is_empty()).and_then(|origin| parse_remote(&origin)).map(|parsed| {
            Origin {
                id: hash::fast(format!("git-remote:{}", parsed.normalized)),
                legacy: parsed.legacy.map(|legacy| hash::fast(format!("git-remote:{legacy}"))),
                userless_scp: parsed.userless_scp,
            }
        })),
        2 => Ok(None),
        _ => Err(()),
    }
}

/// `rootCommit(repo)`: the first sorted root commit; `Ok(None)` when HEAD is unborn.
async fn root_commit(repo: &GitRepo) -> Result<Option<String>, ()> {
    let (code, out) = git_status(&repo.worktree, &["rev-list", "--max-parents=0", "HEAD"]).await.ok_or(())?;
    if code == 0 {
        let mut roots: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        roots.sort();
        return Ok(roots.first().map(|s| s.to_string()));
    }
    // `rev-parse -q --verify` exits 1 only when HEAD doesn't resolve, i.e. it is unborn.
    match git_status(&repo.worktree, &["rev-parse", "-q", "--verify", "HEAD"]).await {
        Some((1, _)) => Ok(None),
        _ => Err(()),
    }
}

/// `gitDiscover`: failures resolve like dev (no remote / no root / own worktree) but aren't cached.
async fn git_discover(dot_git: &Path) -> (Option<Resolved>, bool) {
    let Some(repo) = discover_git(dot_git.parent().unwrap_or(Path::new("/"))).await else { return (None, false) };
    let mut cacheable = true;
    let cached_id = cached(&repo.common_directory);
    let origin = remote(&repo).await.unwrap_or_else(|_| {
        cacheable = false;
        None
    });
    // The root commit identifies a repository without a usable origin, and was the identity of one whose origin is
    // a userless SCP remote before 2.7.0.
    let root = match &origin {
        Some(origin) if !origin.userless_scp => None,
        _ => root_commit(&repo).await.unwrap_or_else(|_| {
            cacheable = false;
            None
        }),
    };
    let id = origin.as_ref().map(|origin| origin.id.clone()).or_else(|| cached_id.clone()).or_else(|| root.clone());
    let legacy = match &origin {
        Some(origin) if origin.userless_scp => root,
        Some(origin) => origin.legacy.clone(),
        None => None,
    }
    .filter(|legacy| Some(legacy) != id.as_ref());
    let canonical = if repo.git_directory == repo.common_directory {
        repo.worktree.clone()
    } else {
        match git(&repo.worktree, &["worktree", "list", "--porcelain"]).await {
            Some(out) => out
                .lines()
                .next()
                .and_then(|l| l.strip_prefix("worktree "))
                // Upstream resolves the line against the worktree (`path.resolve`), which also gives it the
                // platform's separators: Git for Windows prints `C:/dir`, and the stored path is `C:\dir`.
                .map(|line| repo.worktree.join(line.trim()).components().collect::<PathBuf>())
                .unwrap_or_else(|| repo.worktree.clone()),
            None => {
                cacheable = false;
                repo.worktree.clone()
            }
        }
    };
    // 2.4.3 (#67144): an unborn repository is identified by its directory, not `global`.
    let resolved = Resolved {
        id: id.unwrap_or_else(|| directory_id(&oc_util::fs::canonicalize(&canonical).unwrap_or(canonical.clone()))),
        previous: cached_id.or_else(|| legacy.clone()),
        directory: repo.worktree.clone(),
        canonical,
        vcs: Some(Vcs::Git { store: repo.common_directory }),
        legacy,
    };
    (Some(resolved), cacheable)
}

const GIT_CACHE_CAPACITY: usize = 512;

/// Discovery results keyed by `.git` path plus its metadata fingerprint, so repeat resolves spawn
/// no Git (`gitCache`).
#[derive(Default)]
struct GitCache {
    entries: std::collections::HashMap<String, Resolved>,
    order: std::collections::VecDeque<String>,
}

static GIT_CACHE: std::sync::LazyLock<std::sync::Mutex<GitCache>> = std::sync::LazyLock::new(Default::default);

async fn git_lookup(dot_git: &Path) -> Option<Resolved> {
    let Some(fingerprint) = oc_git::git::fingerprint(dot_git) else { return git_discover(dot_git).await.0 };
    let key = format!("{}\0{fingerprint}", dot_git.display());
    if let Some(hit) = GIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()).entries.get(&key).cloned() {
        return Some(hit);
    }
    let (resolved, cacheable) = git_discover(dot_git).await;
    if cacheable && let Some(resolved) = &resolved {
        let mut cache = GIT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if cache.entries.insert(key.clone(), resolved.clone()).is_none() {
            cache.order.push_back(key);
        }
        while cache.order.len() > GIT_CACHE_CAPACITY {
            if let Some(oldest) = cache.order.pop_front() {
                cache.entries.remove(&oldest);
            }
        }
    }
    resolved
}

/// `directoryID`: the project ID of a directory without a resolvable repository identity.
pub fn directory_id(directory: &Path) -> String {
    hash::fast(format!("directory:{}", directory.display()))
}

// ---- scratch folders (`no_project`, 2.6.4 #71430; removed in 2.7.0, #75716) -----------------------
//
// 2.7.0 no longer makes scratch folders (`Project.scratch`, its route and the flag are gone), but the ones the
// experiment made keep their sessions, so they still resolve to their own projects.

/// The prefix of a scratch folder's project ID (`visibleProject` leaves these out).
pub const SCRATCH_PREFIX: &str = "scratch-";

/// `<data>/scratch` of each app in this process, resolved: a scratch folder is a UUID v4 folder right under one.
static SCRATCH_ROOTS: parking_lot::RwLock<Vec<PathBuf>> = parking_lot::RwLock::new(Vec::new());

/// Records an app's data folder, so its scratch folders resolve to their own projects (`Project.layer`'s
/// `scratchRoot`). Called once per app.
pub fn register_scratch_root(data: &Path) {
    let data = oc_util::fs::canonicalize(data).unwrap_or_else(|_| data.to_path_buf());
    let root = data.join("scratch");
    let mut roots = SCRATCH_ROOTS.write();
    if !roots.contains(&root) {
        roots.push(root);
    }
}

/// `Schema.isUUID(4)`.
fn is_uuid_v4(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            14 => *c == b'4',
            19 => matches!(c, b'8' | b'9' | b'a' | b'b' | b'A' | b'B'),
            _ => c.is_ascii_hexdigit(),
        })
}

/// The project ID of a scratch folder (`scratch-<uuid>`): sessions started with the removed `no_project` experiment
/// each keep their own scratch folder and project.
pub fn scratch_id(directory: &Path) -> Option<String> {
    let name = directory.file_name()?.to_str()?;
    if !is_uuid_v4(name) {
        return None;
    }
    let parent = directory.parent()?;
    SCRATCH_ROOTS.read().iter().any(|root| root == parent).then(|| format!("{SCRATCH_PREFIX}{name}"))
}

/// Whether a project is a scratch folder's, which backs sessions but is no user-managed project.
pub fn is_scratch(project_id: &str) -> bool {
    project_id.starts_with(SCRATCH_PREFIX)
}

pub async fn resolve(input: &Path) -> Resolved {
    let directory = oc_util::fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf());
    if let Some(id) = scratch_id(&directory) {
        return Resolved { id, previous: None, canonical: directory.clone(), directory, vcs: None, legacy: None };
    }
    let native = find_vcs(&directory);
    if let Some(native) = native.as_ref().filter(|p| p.file_name().is_some_and(|n| n == ".git"))
        && let Some(resolved) = git_lookup(native).await
    {
        return resolved;
    }
    if let Some(dot_hg) = native.filter(|p| p.file_name().is_some_and(|n| n == ".hg")) {
        let worktree = dot_hg.parent().unwrap().to_path_buf();
        let previous = cached(&dot_hg);
        let id = match previous.clone() {
            Some(id) => Some(id),
            None => {
                let out = tokio::process::Command::new("hg")
                    .args(["log", "-r", "roots(all())", "-T", "{node}\n"])
                    .current_dir(&worktree)
                    .env("HGPLAIN", "1")
                    .stdin(Stdio::null())
                    .output()
                    .await
                    .ok()
                    .filter(|o| o.status.success());
                out.and_then(|o| {
                    let s = String::from_utf8_lossy(&o.stdout).into_owned();
                    let mut v: Vec<String> = s.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
                    v.sort();
                    v.into_iter().next()
                })
            }
        };
        return Resolved {
            id: id.unwrap_or_else(|| directory_id(&worktree)),
            previous,
            canonical: worktree.clone(),
            directory: worktree,
            vcs: Some(Vcs::Hg { store: dot_hg }),
            legacy: None,
        };
    }
    Resolved {
        id: directory_id(&directory),
        previous: None,
        canonical: directory.clone(),
        directory,
        vcs: None,
        legacy: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{ParsedRemote, parse_remote, remote_id};

    fn normalized(input: &str) -> Option<String> {
        parse_remote(input).map(|parsed| parsed.normalized)
    }

    fn hashed(normalized: &str) -> Option<String> {
        Some(oc_util::hash::fast(format!("git-remote:{normalized}")))
    }

    #[test]
    fn remotes() {
        assert_eq!(normalized("https://GitHub.com/a/b.git").as_deref(), Some("github.com/a/b"));
        assert_eq!(normalized("git@github.com:a/b.git").as_deref(), Some("github.com/a/b"));
        assert_eq!(normalized("ssh://git@host:22/a/b/").as_deref(), Some("host/a/b"));
        assert_eq!(normalized("  https://example.com/a/b.git/\n").as_deref(), Some("example.com/a/b"));
        assert_eq!(normalized("file:///tmp/x"), None);
        assert_eq!(normalized(""), None);
        assert_eq!(normalized("https://github.com"), None);
        assert_eq!(normalized("ssh://git@github.com:owner/repo.git"), None, "a URL with a bad port is no remote");
    }

    /// project.test.ts "parses scp remotes without user@ and still rejects local paths" (2.7.0, #75880), the parser's
    /// part.
    #[test]
    fn parses_scp_remotes_without_a_user_and_still_rejects_local_paths() {
        let userless = |normalized: &str| Some(ParsedRemote { normalized: normalized.into(), legacy: None, userless_scp: true });
        assert_eq!(parse_remote("github.com:owner/repo"), userless("github.com/owner/repo"));
        assert_eq!(parse_remote("github.com:owner/repo.git"), userless("github.com/owner/repo"));
        // A release before 2.7.0 had no remote identity for these, so there is no old remote ID to adopt.
        assert_eq!(parse_remote("GitHub.com:Owner/Repo.GIT"), userless("github.com/owner/repo"));
        assert_eq!(remote_id("github.com:owner/repo"), hashed("github.com/owner/repo"));
        assert_eq!(remote_id("git@github.com:owner/repo.git"), remote_id("github.com:owner/repo"));
        for local in ["file:/tmp/repo", "FILE:/tmp/repo", "file:repo", "/tmp/local/repo", "C:/Users/me/repo.git", "c:\\Users\\me\\repo", "../repo", "repo", "./a:b"] {
            assert_eq!(parse_remote(local), None, "{local}");
        }
        // A backslash is no part of a host or a user.
        assert_eq!(parse_remote("host\\x:path"), None);
        assert_eq!(parse_remote("a\\b@host:path"), None);
        // One letter and a colon is a host unless a slash follows (a drive path).
        assert_eq!(parse_remote("c:repo"), userless("c/repo"));
    }

    /// project.test.ts "normalizes mixed-case remote paths to the same id" (2.7.0, #75880), the parser's part.
    #[test]
    fn normalizes_mixed_case_remote_paths_to_the_same_id() {
        let id = hashed("github.com/owner/repo");
        for remote in ["https://github.com/Owner/Repo.git", "git@github.com:OWNER/REPO.git", "github.com:owner/repo", "https://GITHUB.com/owner/repo.GIT/"] {
            assert_eq!(remote_id(remote), id, "{remote}");
        }
        // The ID a release before 2.7.0 gave the same URL is kept beside it when it differs.
        assert_eq!(
            parse_remote("https://github.com/Owner/Repo.git"),
            Some(ParsedRemote { normalized: "github.com/owner/repo".into(), legacy: Some("github.com/Owner/Repo".into()), userless_scp: false })
        );
        assert_eq!(
            parse_remote("git@github.com:owner/repo.GIT"),
            Some(ParsedRemote { normalized: "github.com/owner/repo".into(), legacy: Some("github.com/owner/repo.GIT".into()), userless_scp: false })
        );
        assert_eq!(
            parse_remote("git@github.com:owner/repo.git"),
            Some(ParsedRemote { normalized: "github.com/owner/repo".into(), legacy: None, userless_scp: false })
        );
    }

    /// project.test.ts "lowercases paths only on case-insensitive hosts and preserves case on generic SSH hosts"
    /// (2.7.0, #75880).
    #[test]
    fn lowercases_paths_only_on_case_insensitive_hosts() {
        for host in ["github.com", "gitlab.com", "bitbucket.org", "dev.azure.com", "ssh.dev.azure.com", "vs-ssh.visualstudio.com"] {
            assert_eq!(remote_id(&format!("https://{host}/Owner/Repo.git")), remote_id(&format!("https://{host}/owner/repo")), "{host}");
            assert_eq!(remote_id(&format!("git@{}:Owner/Repo.git", host.to_uppercase())), remote_id(&format!("https://{host}/owner/repo")), "{host}");
        }
        let upper = remote_id("git@git.example.com:srv/git/Foo.git");
        let lower = remote_id("git@git.example.com:srv/git/foo.git");
        assert_eq!(upper, hashed("git.example.com/srv/git/Foo"));
        assert_eq!(lower, hashed("git.example.com/srv/git/foo"));
        assert_ne!(upper, lower);
        assert_eq!(
            parse_remote("git.example.com:/srv/git/Foo.git"),
            Some(ParsedRemote { normalized: "git.example.com/srv/git/Foo".into(), legacy: None, userless_scp: true })
        );
        // Elsewhere `.git` is stripped as written, and nothing differs from before 2.7.0.
        assert_eq!(
            parse_remote("git@git.example.com:Team/Repo.GIT"),
            Some(ParsedRemote { normalized: "git.example.com/Team/Repo.GIT".into(), legacy: None, userless_scp: false })
        );
        assert_eq!(normalized("https://Git.Example.com/Team/Repo.git").as_deref(), Some("git.example.com/Team/Repo"));
    }

    /// project.test.ts "falls back to root commit when origin is missing and the cached id is corrupt" (2.3.1,
    /// #62576): a cached id with control characters is ignored.
    #[test]
    fn ignores_a_corrupt_cached_id() {
        let dir = tempfile::tempdir().unwrap();
        for (content, expected) in [
            ("\u{0}".repeat(40), None),
            ("abc\u{7f}".into(), None),
            ("abc\u{1b}def\n".into(), None),
            ("  6f1a9c\n".into(), Some("6f1a9c")),
            ("\n".into(), None),
        ] {
            std::fs::write(dir.path().join("opencode"), &content).unwrap();
            assert_eq!(super::cached(dir.path()).as_deref(), expected, "{content:?}");
        }
    }

    /// `Project.activate` (also for a Location whose directory is gone): an existing row is touched and announced
    /// with the Location, at most once a minute.
    #[tokio::test]
    async fn activation_touches_an_existing_project_once_a_minute() {
        let bus = crate::bus::Bus::new(oc_storage::Database::memory().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let root = oc_util::fs::canonicalize(dir.path()).unwrap().join("project");
        let id = super::resolve(&root).await.id;
        let mut rx = bus.subscribe();
        // No row yet: nothing to touch.
        super::activate(&bus, &super::Activity::default(), &id, None);
        assert!(rx.try_recv().is_err());
        std::fs::create_dir(&root).unwrap();
        super::persist(&bus, &super::resolve(&root).await).unwrap();
        std::fs::remove_dir(&root).unwrap();
        while rx.try_recv().is_ok() {}
        let activity = super::Activity::default();
        let at = oc_schema::types::LocationRef { directory: root.display().to_string(), workspace_id: None };
        super::activate(&bus, &activity, &id, Some(at.clone()));
        let event = rx.try_recv().unwrap();
        assert_eq!((event.kind.as_str(), event.location.clone()), ("project.updated", Some(at.clone())));
        assert_eq!(event.data["id"], id.as_str());
        assert!(event.data["time"]["active"].is_number());
        super::activate(&bus, &activity, &id, Some(at));
        assert!(rx.try_recv().is_err());
    }

    // Mercurial cases of `packages/core/test/project.test.ts`.
    mod mercurial {
        use super::super::{GLOBAL, directory_id, resolve};
        use std::path::{Path, PathBuf};
        use std::process::Command;

        fn run(program: &str, cwd: &Path, args: &[&str]) -> String {
            let out = Command::new(program).args(args).current_dir(cwd).env("HGPLAIN", "1").output().unwrap();
            assert!(out.status.success(), "{program} {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        }

        fn git_repo(directory: &Path) {
            std::fs::create_dir_all(directory).unwrap();
            run("git", directory, &["init", "-q"]);
            let identity = ["-c", "user.name=test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"];
            run("git", directory, &[&identity[..], &["commit", "-q", "--allow-empty", "-m", "root"]].concat());
        }

        fn have_hg() -> bool {
            let found = Command::new("hg").arg("--version").output().is_ok_and(|o| o.status.success());
            if !found {
                eprintln!("skipping: hg is not on PATH");
            }
            found
        }

        fn tmp() -> (tempfile::TempDir, PathBuf) {
            let dir = tempfile::tempdir().unwrap();
            let path = oc_util::fs::canonicalize(dir.path()).unwrap();
            (dir, path)
        }

        #[tokio::test]
        async fn prefers_git_when_both_git_and_mercurial_metadata_exist() {
            let (_dir, root) = tmp();
            git_repo(&root);
            std::fs::create_dir(root.join(".hg")).unwrap();
            assert_eq!(resolve(&root).await.vcs.unwrap().kind(), "git");
        }

        #[tokio::test]
        async fn prefers_the_nearest_mercurial_marker_over_an_outer_git_repository() {
            let (_dir, root) = tmp();
            git_repo(&root);
            let nested = root.join("nested");
            std::fs::create_dir_all(nested.join(".hg")).unwrap();
            std::fs::create_dir(nested.join("app")).unwrap();
            let result = resolve(&nested.join("app")).await;
            assert_eq!(result.vcs.unwrap().kind(), "hg");
            assert_eq!(result.directory, nested);
            assert_eq!(result.canonical, nested);
        }

        #[tokio::test]
        async fn prefers_the_nearest_git_marker_over_an_outer_mercurial_repository() {
            let (_dir, root) = tmp();
            std::fs::create_dir(root.join(".hg")).unwrap();
            let nested = root.join("nested");
            std::fs::create_dir_all(nested.join("app")).unwrap();
            git_repo(&nested);
            let result = resolve(&nested.join("app")).await;
            assert_eq!(result.vcs.unwrap().kind(), "git");
            assert_eq!(result.directory, nested);
        }

        #[tokio::test]
        async fn returns_directory_project_for_unreadable_mercurial_metadata() {
            let (_dir, root) = tmp();
            std::fs::create_dir(root.join(".hg")).unwrap();
            let result = resolve(&root).await;
            assert_eq!(result.vcs, Some(super::super::Vcs::Hg { store: root.join(".hg") }));
            assert_eq!(result.id, directory_id(&root));
            assert_ne!(result.id, GLOBAL);
        }

        /// project.test.ts "returns deterministic directory project for git repo with no commits and no remote"
        /// (2.4.3, #67144).
        #[tokio::test]
        async fn returns_a_directory_project_for_an_unborn_git_repository() {
            if std::process::Command::new("git").arg("--version").output().is_err() {
                return;
            }
            let (_dir, root) = tmp();
            let (first, second) = (root.join("first"), root.join("second"));
            for dir in [&first, &second] {
                std::fs::create_dir(dir).unwrap();
                run("git", dir, &["init", "-q"]);
            }
            let result = resolve(&first).await;
            let other = resolve(&second).await;
            assert_eq!(result.id, directory_id(&first));
            assert_ne!(result.id, GLOBAL);
            assert_ne!(other.id, result.id);
            assert_eq!((result.directory.as_path(), result.canonical.as_path()), (first.as_path(), first.as_path()));
            assert_eq!(result.previous, None);
            assert_eq!(result.vcs.unwrap().kind(), "git");
        }

        /// session-create.test.ts "follows the directory's project identity established after creation" (2.6.4, #69585): the
        /// automations under a directory follow it into the project it resolves to, keeping `time_updated`.
        #[tokio::test]
        async fn moves_automations_under_a_resolved_directory_into_its_project() {
            if std::process::Command::new("git").arg("--version").output().is_err() {
                return;
            }
            let (_dir, root) = tmp();
            let directory = root.join("repo");
            std::fs::create_dir_all(directory.join("packages/app")).unwrap();
            run("git", &directory, &["init", "-q"]);
            let bus = crate::bus::Bus::new(oc_storage::Database::memory().unwrap());
            let unborn = resolve(&directory).await;
            super::super::persist(&bus, &unborn).unwrap();
            let rows = [
                ("aut_nested", directory.join("packages/app")),
                ("aut_root", directory.clone()),
                ("aut_sibling", root.join("repo-other")),
            ];
            bus.db()
                .with(|c| {
                    for (id, dir) in &rows {
                        c.execute(
                            "INSERT INTO automation (id, project_id, directory, name, trigger, tz, action, time_created, time_updated) \
                             VALUES (?1, ?2, ?3, ?1, '{\"type\":\"at\",\"at\":\"2030-01-01T00:00:00Z\"}', 'UTC', '{\"type\":\"prompt\",\"prompt\":\"Run\"}', 1, 7)",
                            rusqlite::params![id, unborn.id, dir.display().to_string()],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
            let identity = ["-c", "user.name=test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"];
            run("git", &directory, &[&identity[..], &["commit", "-q", "--allow-empty", "-m", "root"]].concat());
            let project = resolve(&directory).await;
            assert_ne!(project.id, unborn.id);
            super::super::persist(&bus, &project).unwrap();
            let moved: Vec<(String, String, i64)> = bus
                .db()
                .with(|c| {
                    let mut s = c.prepare("SELECT id, project_id, time_updated FROM automation ORDER BY id")?;
                    let r = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect();
                    r
                })
                .unwrap();
            assert_eq!(
                moved,
                [("aut_nested", &project.id), ("aut_root", &project.id), ("aut_sibling", &unborn.id)]
                    .map(|(id, project)| (id.to_string(), project.clone(), 7))
                    .to_vec()
            );
        }

        #[tokio::test]
        async fn identifies_by_the_cached_id_or_the_first_root_changeset() {
            if !have_hg() {
                return;
            }
            let (_dir, root) = tmp();
            run("hg", &root, &["init"]);
            assert_eq!(resolve(&root).await.id, directory_id(&root));
            std::fs::write(root.join("a.txt"), "a\n").unwrap();
            run("hg", &root, &["commit", "-q", "-A", "-m", "root", "-u", "test"]);
            let node = run("hg", &root, &["log", "-r", "0", "-T", "{node}"]);
            std::fs::create_dir(root.join("sub")).unwrap();
            let result = resolve(&root.join("sub")).await;
            assert_eq!((result.id.as_str(), result.previous.as_deref()), (node.as_str(), None));
            assert_eq!(result.directory, root);
            std::fs::write(root.join(".hg/opencode"), " cached-id\n").unwrap();
            let result = resolve(&root).await;
            assert_eq!((result.id.as_str(), result.previous.as_deref()), ("cached-id", Some("cached-id")));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Persistence (`project.ts` persist/list/update/activate, `project/sql.ts` upsertProject)

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::bus::Bus;

pub fn project_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let icon_url: Option<String> = r.get("icon_url")?;
    let icon_override: Option<String> = r.get("icon_url_override")?;
    let icon_color: Option<String> = r.get("icon_color")?;
    let mut info = serde_json::Map::new();
    info.insert("id".into(), json!(r.get::<_, String>("id")?));
    info.insert("canonical".into(), json!(r.get::<_, String>("worktree")?));
    if let Some(v) = r.get::<_, Option<String>>("vcs")? {
        info.insert("vcs".into(), json!(v));
    }
    if let Some(v) = r.get::<_, Option<String>>("name")? {
        info.insert("name".into(), json!(v));
    }
    if icon_url.is_some() || icon_override.is_some() || icon_color.is_some() {
        let mut icon = serde_json::Map::new();
        if let Some(v) = icon_url {
            icon.insert("url".into(), json!(v));
        }
        if let Some(v) = icon_override {
            icon.insert("override".into(), json!(v));
        }
        if let Some(v) = icon_color {
            icon.insert("color".into(), json!(v));
        }
        info.insert("icon".into(), Value::Object(icon));
    }
    if let Some(v) = r.get::<_, Option<String>>("commands")? {
        if let Ok(c) = serde_json::from_str::<Value>(&v) {
            info.insert("commands".into(), c);
        }
    }
    let mut time = json!({"created": r.get::<_, i64>("time_created")?, "updated": r.get::<_, i64>("time_updated")?, "active": r.get::<_, i64>("time_active")?});
    if let Some(archived) = r.get::<_, Option<i64>>("time_archived")? {
        time["archived"] = json!(archived);
    }
    info.insert("time".into(), time);
    let sandboxes: String = r.get("sandboxes")?;
    info.insert("sandboxes".into(), serde_json::from_str(&sandboxes).unwrap_or(json!([])));
    Ok(Value::Object(info))
}

pub fn get(bus: &Bus, id: &str) -> anyhow::Result<Option<Value>> {
    bus.db().with(|c| c.query_row("SELECT * FROM project WHERE id = ?", [id], project_json).optional())
}

/// `Project.list`: archived Projects are left out unless `archived` is true.
/// Scratch folders' projects are left out (`visibleProject`).
pub fn list(bus: &Bus, archived: bool) -> anyhow::Result<Vec<Value>> {
    let filter = if archived { " WHERE id NOT LIKE 'scratch-%'" } else { " WHERE id NOT LIKE 'scratch-%' AND time_archived IS NULL" };
    bus.db().with(|c| {
        let mut s = c.prepare(&format!("SELECT * FROM project{filter} ORDER BY time_active DESC, id ASC"))?;
        let r = s.query_map([], project_json)?.collect();
        r
    })
}

/// How long a Project must be idle (no update, no activity) before the sweep looks at it, and how often the
/// sweep runs (`SWEEP_INTERVAL`).
pub const SWEEP_INTERVAL_MS: i64 = 60 * 60 * 1000;

/// `Project.sweep`: archive idle Projects whose known directories are all gone. When the canonical directory is
/// gone but another main checkout survives, the Project moves there instead; surviving linked worktrees alone
/// leave it untouched. Each change publishes `project.updated`. Unreadable paths count as present.
pub fn sweep(bus: &Bus) -> anyhow::Result<()> {
    let db = bus.db();
    let cutoff = oc_schema::id::now_ms() as i64 - SWEEP_INTERVAL_MS;
    const IDLE: &str = "time_archived IS NULL AND time_updated < ?1 AND time_active < ?1";
    let projects: Vec<(String, String)> = db.with(|c| {
        let mut s = c.prepare(&format!("SELECT id, worktree FROM project WHERE id NOT LIKE 'scratch-%' AND {IDLE} AND id <> ?2"))?;
        s.query_map(params![cutoff, GLOBAL], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    })?;
    if projects.is_empty() {
        return Ok(());
    }
    let worktrees: Vec<(String, String, Option<String>)> = db.with(|c| {
        let mut s = c.prepare("SELECT project_id, directory, strategy FROM worktree")?;
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect()
    })?;
    let exists = |directory: &str| Path::new(directory).try_exists().unwrap_or(true);
    for (id, canonical) in projects {
        if exists(&canonical) {
            continue;
        }
        let surviving: Vec<&(String, String, Option<String>)> = worktrees
            .iter()
            .filter(|(project, directory, _)| *project == id && *directory != canonical && exists(directory))
            .collect();
        // Linked worktrees carry a strategy; only another main checkout can become the canonical directory.
        let main = surviving.iter().find(|(_, _, strategy)| strategy.is_none());
        if main.is_none() && !surviving.is_empty() {
            continue;
        }
        let now = oc_schema::id::now_ms() as i64;
        let row = db.with(|c| match main {
            Some((_, directory, _)) => c
                .query_row(
                    &format!("UPDATE project SET worktree = ?3, time_updated = ?4 WHERE id = ?2 AND {IDLE} RETURNING *"),
                    params![cutoff, id, directory, now],
                    project_json,
                )
                .optional(),
            None => c
                .query_row(
                    &format!("UPDATE project SET time_archived = ?3 WHERE id = ?2 AND {IDLE} RETURNING *"),
                    params![cutoff, id, now],
                    project_json,
                )
                .optional(),
        })?;
        if let Some(info) = row {
            bus.publish("project.updated", info, None);
        }
    }
    Ok(())
}

fn contains(parent: &Path, child: &Path) -> bool {
    child.starts_with(parent)
}

/// `Project.activate`'s throttle: when each project last recorded activity.
#[derive(Default)]
pub struct Activity(parking_lot::Mutex<std::collections::HashMap<String, std::time::Instant>>);

/// How often `Project.activate` records activity per project.
pub const ACTIVATE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// `Project.activate`: records the project's activity (`time_active`) at most once per minute and announces the
/// updated row (`project.updated`, carrying `location` when it runs inside a Location's scope).
pub fn activate(bus: &Bus, activity: &Activity, project_id: &str, location: Option<oc_schema::types::LocationRef>) {
    if is_scratch(project_id) {
        return;
    }
    {
        let mut activated = activity.0.lock();
        let now = std::time::Instant::now();
        if activated.get(project_id).is_some_and(|t| now.duration_since(*t) < ACTIVATE_INTERVAL) {
            return;
        }
        activated.insert(project_id.to_string(), now);
    }
    let now = oc_schema::id::now_ms() as i64;
    let updated = bus
        .db()
        .with(|c| c.execute("UPDATE project SET time_active = ? WHERE id = ?", params![now, project_id]))
        .unwrap_or(0);
    if updated > 0
        && let Ok(Some(info)) = get(bus, project_id)
    {
        bus.publish("project.updated", info, location);
    }
}

/// Resolve + persist (`Project.resolve`) for a directory on this host.
pub async fn resolve_and_persist(bus: &Bus, input: &Path) -> anyhow::Result<Resolved> {
    let project = resolve(input).await;
    persist(bus, &project)?;
    Ok(project)
}

/// `Project.resolve` for a Location, persisted: a directory on this host resolves through its files
/// ([`resolve_and_persist`]); one inside a workspace resolves from what the database remembers ([`resolve_remote`]),
/// since its files are not this host's.
pub async fn resolve_location(bus: &Bus, location: &oc_schema::types::LocationRef) -> anyhow::Result<Resolved> {
    match location.workspace_id.as_deref() {
        None => resolve_and_persist(bus, Path::new(&location.directory)).await,
        Some(workspace) => {
            let project = resolve_remote(bus, workspace, &location.directory)?;
            persist_remote(bus, &project, Some((workspace, &location.directory)))?;
            Ok(project)
        }
    }
}

/// `Project.resolve` with `local: false`, unpersisted: the project of a directory inside a workspace.
///
/// 2.7.0 asks a connected workspace's own Git (`remoteDiscover`: `git rev-parse --show-toplevel`,
/// `git remote get-url origin` and `git rev-list --max-parents=0 HEAD` through the workspace's spawner, cached for
/// five minutes, thirty seconds after a failure). ocd has no workspace connector, so every workspace is
/// disconnected ("cold") here, as with upstream's default connector, and only that branch exists: the project the
/// workspace's last session in this directory was filed under (`rememberedRemote`), else the directory's own ID. A
/// connector's probe would go first in this function.
pub fn resolve_remote(bus: &Bus, workspace: &str, input: &str) -> anyhow::Result<Resolved> {
    let directory_project = hash::fast(format!("directory:{input}"));
    let remembered: Option<(String, Option<String>)> = bus.db().with(|c| {
        c.query_row(
            "SELECT project_id, path FROM session_v2 WHERE workspace_id = ?1 AND directory = ?2 AND project_id <> ?3 \
             AND project_id <> ?4 AND project_id NOT LIKE 'scratch-%' ORDER BY time_updated DESC, time_created DESC LIMIT 1",
            params![workspace, input, directory_project, GLOBAL],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
    })?;
    let Some((id, subpath)) = remembered else {
        return Ok(Resolved { id: directory_project, previous: None, directory: input.into(), canonical: input.into(), vcs: None, legacy: None });
    };
    // The session's subpath leads back from its directory to the project's.
    let suffix = subpath.filter(|path| !path.is_empty()).map(|path| format!("/{}", path.trim_start_matches('/'))).unwrap_or_default();
    let directory = match input.strip_suffix(suffix.as_str()) {
        Some(root) if !suffix.is_empty() && !root.is_empty() => root,
        _ => input,
    };
    Ok(Resolved { id, previous: None, directory: directory.into(), canonical: directory.into(), vcs: None, legacy: None })
}

/// `path.posix.relative` of two absolute paths.
fn posix_relative(from: &str, to: &str) -> String {
    fn normal(path: &str) -> Vec<&str> {
        let mut parts: Vec<&str> = Vec::new();
        for part in path.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                part => parts.push(part),
            }
        }
        parts
    }
    let (from, to) = (normal(from), normal(to));
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts = vec![".."; from.len() - common];
    parts.extend(&to[common..]);
    parts.join("/")
}

/// `persist` with `local: false`: records a project resolved inside a workspace. A row this host already has
/// (its canonical directory and VCS are this host's) is left as it is, and an archived one comes back. With
/// `context` (the workspace and the directory asked for), the workspace's sessions that were filed under the
/// directory's own ID, the project root's or `global` follow into the project, and a directory project left empty by
/// that is archived.
pub fn persist_remote(bus: &Bus, project: &Resolved, context: Option<(&str, &str)>) -> anyhow::Result<()> {
    let db = bus.db();
    let now = oc_schema::id::now_ms() as i64;
    let root = project.directory.display().to_string();
    db.with(|c| {
        c.execute(
            "INSERT INTO project (id, worktree, vcs, sandboxes, time_created, time_updated, time_active) VALUES (?1, ?2, ?3, '[]', ?4, ?4, ?4) ON CONFLICT DO NOTHING",
            params![project.id, project.canonical.display().to_string(), project.vcs.as_ref().map(|v| v.kind()), now],
        )
    })?;
    let unarchived = db.with(|c| {
        c.query_row("UPDATE project SET time_archived = NULL WHERE id = ? AND time_archived IS NOT NULL RETURNING *", [&project.id], project_json)
            .optional()
    })?;
    if let Some(info) = unarchived {
        bus.publish("project.updated", info, None);
    }
    let Some((workspace, input)) = context else { return Ok(()) };
    let input_project = hash::fast(format!("directory:{input}"));
    let mut stale = vec![input_project.clone()];
    let root_project = hash::fast(format!("directory:{root}"));
    if root_project != input_project {
        stale.push(root_project);
    }
    stale.retain(|id| *id != project.id);
    let mut candidates = stale.clone();
    if project.id != GLOBAL {
        candidates.push(GLOBAL.to_string());
    }
    if candidates.is_empty() || project.id == input_project {
        return Ok(());
    }
    let placeholders = vec!["?"; candidates.len()].join(",");
    let rows: Vec<(String, String)> = db.with(|c| {
        let mut s = c.prepare(&format!("SELECT id, directory FROM session_v2 WHERE workspace_id = ? AND project_id IN ({placeholders})"))?;
        let params = std::iter::once(workspace).chain(candidates.iter().map(String::as_str));
        let r = s.query_map(rusqlite::params_from_iter(params), |r| Ok((r.get(0)?, r.get(1)?)))?.collect();
        r
    })?;
    let prefix = if root == "/" { "/".to_string() } else { format!("{root}/") };
    for (session, directory) in rows {
        if directory != input && directory != root && !directory.starts_with(&prefix) {
            continue;
        }
        // Their directory got identified; they did not move (`time_updated` kept).
        db.with(|c| {
            c.execute("UPDATE session_v2 SET project_id = ?, path = ? WHERE id = ?", params![project.id, posix_relative(&root, &directory), session])
        })?;
    }
    for old in stale {
        let remaining = db.with(|c| c.query_row("SELECT 1 FROM session_v2 WHERE project_id = ? LIMIT 1", [&old], |_| Ok(())).optional())?;
        if remaining.is_some() {
            continue;
        }
        let archived = db.with(|c| {
            c.query_row(
                "UPDATE project SET time_archived = ?1 WHERE id = ?2 AND vcs IS NULL AND time_archived IS NULL RETURNING *",
                params![oc_schema::id::now_ms() as i64, old],
                project_json,
            )
            .optional()
        })?;
        if let Some(info) = archived {
            bus.publish("project.updated", info, None);
        }
    }
    Ok(())
}

/// `<data>`, where the app keeps its snapshot stores (`Global.data`): the folder the database's blob files live in.
/// A database without one (in memory, for a test) has no snapshot stores either.
fn data_directory(bus: &Bus) -> Option<PathBuf> {
    bus.db().blob_files().and_then(|files| files.dir().parent().map(Path::to_path_buf))
}

/// `migrateSnapshot`: a directory's snapshot store follows its project from one ID to another, unless the new ID
/// already has one. Failures are ignored.
fn migrate_snapshot(data: &Path, from: &str, to: &str, directory: &Path) {
    let worktree = oc_git::paths::real_or_resolved(directory);
    let source = oc_git::snapshot::store_directory(data, from, &worktree);
    let target = oc_git::snapshot::store_directory(data, to, &worktree);
    if !source.exists() || target.exists() {
        return;
    }
    if let Some(parent) = target.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return;
    }
    let _ = std::fs::rename(&source, &target);
}

/// `persist` for a project on this host: records it, and on the first resolve of a directory announces
/// `worktree.resolved`, which moves the directory's sessions and automations to it.
///
/// A project whose ID changed in 2.7.0 (`project.legacy`: a mixed-case path on a host that ignores case, or a
/// userless SCP remote) adopts what the old ID owns, lazily and per repository, each step with upstream's guard:
/// the name, icon, commands, sandboxes and times when the new row is first made; saved permissions and artifacts
/// on every resolve while the old row exists; the snapshot store, sessions and automations when a directory is
/// first resolved under the new ID; and the old row is archived.
pub fn persist(bus: &Bus, project: &Resolved) -> anyhow::Result<()> {
    let db = bus.db();
    let now = oc_schema::id::now_ms() as i64;
    let canonical = project.canonical.display().to_string();
    let vcs = project.vcs.as_ref().map(|v| v.kind());
    let existing: Option<String> = db.with(|c| {
        c.query_row("SELECT worktree FROM project WHERE id = ?", [&project.id], |r| r.get(0)).optional()
    })?;
    let legacy = project.legacy.as_deref().filter(|legacy| *legacy != project.id);
    /// The old ID's row: whether it is archived.
    struct LegacyRow {
        id: String,
        archived: bool,
    }
    let legacy_row: Option<LegacyRow> = match legacy {
        Some(legacy) => db.with(|c| {
            c.query_row("SELECT time_archived FROM project WHERE id = ?", [legacy], |r| {
                Ok(LegacyRow { id: legacy.to_string(), archived: r.get::<_, Option<i64>>(0)?.is_some() })
            })
            .optional()
        })?,
        None => None,
    };
    // A new row is active from the moment it is made (`time_active`'s insert default).
    db.with(|c| match vcs {
        Some(v) => c.execute(
            "INSERT INTO project (id, worktree, vcs, sandboxes, time_created, time_updated, time_active) VALUES (?1, ?2, ?3, '[]', ?4, ?4, ?4) ON CONFLICT(id) DO UPDATE SET vcs = ?3 WHERE vcs IS NULL OR vcs <> ?3",
            params![project.id, canonical, v, now],
        ),
        None => c.execute(
            "INSERT INTO project (id, worktree, vcs, sandboxes, time_created, time_updated, time_active) VALUES (?1, ?2, NULL, '[]', ?3, ?3, ?3) ON CONFLICT(id) DO UPDATE SET vcs = NULL WHERE vcs IS NOT NULL",
            params![project.id, canonical, now],
        ),
    })?;
    // A scratch folder's project is only recorded (2.6.4 `Project.resolve`).
    if is_scratch(&project.id) {
        return Ok(());
    }
    if let Some(old) = &legacy_row {
        // A new row takes the old one's metadata and times. Upstream reads the two JSON columns and writes them
        // again, so they arrive in JSON's short form whatever wrote them.
        if existing.is_none() {
            db.with(|c| {
                c.execute(
                    "UPDATE project SET (name, icon_url, icon_url_override, icon_color, commands, sandboxes, time_created, time_updated, time_active) = \
                     (SELECT name, icon_url, icon_url_override, icon_color, \
                     CASE WHEN json_valid(commands) THEN json(commands) ELSE commands END, \
                     CASE WHEN json_valid(sandboxes) THEN json(sandboxes) ELSE sandboxes END, \
                     time_created, time_updated, time_active FROM project WHERE id = ?2) \
                     WHERE id = ?1",
                    params![project.id, old.id],
                )
            })?;
        }
        if old.id != GLOBAL {
            db.with(|c| {
                // Keep rules already on the new ID and drop leftover duplicates so revoked rules cannot resurrect.
                c.execute("UPDATE OR IGNORE permission SET project_id = ?1 WHERE project_id = ?2", params![project.id, old.id])?;
                c.execute("DELETE FROM permission WHERE project_id = ?", [&old.id])?;
                c.execute("UPDATE artifact SET project_id = ?1 WHERE project_id = ?2", params![project.id, old.id])
            })?;
        }
    }
    // Resolving a Project unarchives it (time_updated kept).
    let unarchived = db.with(|c| {
        c.execute("UPDATE project SET time_archived = NULL WHERE id = ? AND time_archived IS NOT NULL", [&project.id])
    })? > 0;
    // Clones share a project ID; only replace a canonical directory that is gone.
    let replaced = match existing.filter(|p| *p != canonical && !Path::new(p).try_exists().unwrap_or(true)) {
        Some(_) => {
            db.with(|c| c.execute("UPDATE project SET worktree = ?, time_updated = ? WHERE id = ?", params![canonical, now, project.id]))?
                > 0
        }
        None => false,
    };
    if (replaced || unarchived)
        && let Some(info) = get(bus, &project.id)?
    {
        bus.publish("project.updated", info, None);
    }
    crate::project_icon::spawn_refresh(bus, &project.id, &project.directory);
    let Some(vcs) = &project.vcs else { return Ok(()) };
    let mut directories: Vec<(PathBuf, Option<&str>)> = vec![(project.canonical.clone(), None)];
    if project.directory != project.canonical {
        directories.push((project.directory.clone(), matches!(vcs, Vcs::Git { .. }).then_some("git")));
    }
    for (directory, strategy) in directories {
        let dir_s = directory.display().to_string();
        let stored = db.with(|c| {
            c.query_row(
                "SELECT directory FROM worktree WHERE project_id = ? AND directory = ?",
                params![project.id, dir_s],
                |r| r.get::<_, String>(0),
            )
            .optional()
        })?;
        if stored.is_some() {
            continue;
        }
        if let Some(legacy) = legacy
            && let Some(data) = data_directory(bus)
        {
            migrate_snapshot(&data, legacy, &project.id, &directory);
        }
        let resolved = oc_util::fs::canonicalize(&directory).unwrap_or(directory.clone());
        let candidates: Vec<(String, String)> = db.with(|c| {
            let mut s = c.prepare("SELECT id, worktree FROM project WHERE vcs IS NULL AND worktree >= ?1 AND worktree <= ?1 || char(65535)")?;
            let r = s.query_map([resolved.display().to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?.collect();
            r
        })?;
        let mut adopted: Vec<String> = candidates
            .into_iter()
            .filter(|(id, dir)| {
                id != &project.id
                    && contains(&resolved, Path::new(dir))
                    && find_vcs(Path::new(dir))
                        .and_then(|f| f.parent().map(|p| oc_util::fs::canonicalize(p).unwrap_or(p.to_path_buf())))
                        .is_some_and(|p| p == resolved)
            })
            .map(|(id, _)| id)
            .collect();
        // The directory's own ID, which a release before 2.7.0 may have filed its sessions under (an unborn
        // repository that has since got its first commit and a remote). Only looked up beside a legacy ID.
        let directory_project = directory_id(&resolved);
        let directory_row = match legacy {
            Some(_) if directory_project != project.id => {
                db.with(|c| c.query_row("SELECT 1 FROM project WHERE id = ?", [&directory_project], |_| Ok(())).optional())?.is_some()
            }
            _ => false,
        };
        // `global` when the directory ID is the project's own (2.4.3).
        let fallback_previous = if project.id == directory_project { GLOBAL } else { directory_project.as_str() };
        let cached_previous = project.previous.as_deref().filter(|previous| Some(*previous) != legacy);
        let previous = match &legacy_row {
            Some(old) => old.id.as_str(),
            None => cached_previous
                .or(directory_row.then_some(directory_project.as_str()))
                .or(project.previous.as_deref())
                .unwrap_or(fallback_previous),
        };
        // Beside an old row, the cached ID and the directory's own ID are adopted too.
        if legacy_row.is_some() {
            let more = [cached_previous.filter(|cached| *cached != project.id), directory_row.then_some(directory_project.as_str())];
            for id in more.into_iter().flatten() {
                if !adopted.iter().any(|known| known == id) {
                    adopted.push(id.to_string());
                }
            }
        }
        worktree_resolved(bus, &project.id, &dir_s, previous, &adopted, strategy)?;
    }
    // The old ID's row stays, archived, so nothing lists the repository twice.
    if let Some(old) = legacy_row.filter(|old| !old.archived) {
        let archived = db.with(|c| {
            c.query_row(
                "UPDATE project SET time_archived = ?1 WHERE id = ?2 AND time_archived IS NULL RETURNING *",
                params![oc_schema::id::now_ms() as i64, old.id],
                project_json,
            )
            .optional()
        })?;
        if let Some(info) = archived {
            bus.publish("project.updated", info, None);
        }
    }
    Ok(())
}

/// Durable `worktree.resolved` v1 on the project aggregate, with its projector and commit hook.
fn worktree_resolved(
    bus: &Bus,
    project_id: &str,
    directory: &str,
    previous: &str,
    adopted: &[String],
    strategy: Option<&str>,
) -> anyhow::Result<()> {
    let created = oc_schema::id::now_ms();
    let id = oc_schema::id::event();
    let seq = bus.db().immediate(|c| {
        let seq = oc_storage::projector::latest_seq(c, project_id)? + 1;
        let mut candidates: Vec<String> = Vec::new();
        for cand in std::iter::once(previous.to_string()).chain([GLOBAL.to_string()]).chain(adopted.iter().cloned()) {
            if cand != project_id && !candidates.contains(&cand) {
                candidates.push(cand);
            }
        }
        if !candidates.is_empty() {
            let placeholders = vec!["?"; candidates.len()].join(",");
            let sql = format!(
                "SELECT s.id, s.directory, s.project_id, p.worktree FROM session_v2 s JOIN project p ON s.project_id = p.id WHERE s.project_id IN ({placeholders}) AND s.workspace_id IS NULL"
            );
            let mut s = c.prepare(&sql)?;
            let rows: Vec<(String, String, String, String)> = s
                .query_map(rusqlite::params_from_iter(candidates.iter()), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (sid, dir, pid, canonical) in rows {
                let is_adopted = adopted.contains(&pid);
                if !is_adopted && !(dir.as_str() >= directory && dir.as_str() <= &format!("{directory}\u{ffff}")[..]) {
                    continue;
                }
                let d = if is_adopted { PathBuf::from(canonical) } else { PathBuf::from(&dir) };
                let Ok(rel) = d.strip_prefix(directory) else { continue };
                c.execute(
                    "UPDATE session_v2 SET project_id = ?, path = ? WHERE id = ?",
                    params![project_id, rel.display().to_string().replace('\\', "/"), sid],
                )?;
            }
            // Automations follow the same way, or every run fails because its session moved to another project
            // (2.6.4, #69585). Their `time_updated` stays as it was.
            let sql = format!("SELECT id, directory FROM automation WHERE project_id IN ({placeholders}) AND directory >= ? AND directory <= ?");
            let mut s = c.prepare(&sql)?;
            let upper = format!("{directory}\u{ffff}");
            let params = candidates.iter().map(String::as_str).chain([directory, upper.as_str()]);
            let automations: Vec<(String, String)> =
                s.query_map(rusqlite::params_from_iter(params), |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            for (aid, dir) in automations {
                if Path::new(&dir).strip_prefix(directory).is_err() {
                    continue;
                }
                c.execute("UPDATE automation SET project_id = ? WHERE id = ?", params![project_id, aid])?;
            }
        }
        c.execute(
            "INSERT INTO worktree (project_id, directory, strategy, time_created) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING",
            params![project_id, directory, strategy, created as i64],
        )?;
        oc_storage::projector::store_seq(c, project_id, seq)?;
        Ok(seq)
    })?;
    let mut data = json!({"projectID": project_id, "directory": directory, "previous": previous});
    if !adopted.is_empty() {
        data["adopted"] = json!(adopted);
    }
    bus.broadcast(oc_schema::event::Envelope {
        id,
        created,
        metadata: None,
        kind: "worktree.resolved".into(),
        durable: Some(oc_schema::event::Durable { aggregate_id: project_id.into(), seq, version: 1 }),
        location: None,
        data,
    });
    Ok(())
}
