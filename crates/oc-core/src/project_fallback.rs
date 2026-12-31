//! The project a model request is filed under when its session sits in a folder without version control
//! (`session/project-fallback.ts`, 2.7.0 #75878).
//!
//! Every model request names its project in `x-opencode-project`. A session started in a plain folder (a home
//! folder, say) has only that folder's own ID, though its work happens in repositories elsewhere. For such a
//! Location the request's messages are scanned, newest turn first, for the paths its tool calls and attachments
//! touched, and the first one inside a repository with an identity of its own names the project. Writes (`edit`,
//! `write`, `patch`, a shell's `workdir`, `cd`) come before reads (`read`, `grep`, `glob`, attached files) within a
//! turn. A Location with version control keeps the session's project and looks nothing up.
//!
//! Only the header changes: the session's stored project stays as it is.
//!
//! Upstream also resolves inside a connected remote workspace, through the workspace's own Git (`remoteGitProject`).
//! ocd has no workspace connector and runs no workspace sessions, so only the local branch is here; a Location
//! inside a workspace would hook in where [`Resolver::new`] decides `active`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use indexmap::IndexMap;
use oc_ai::types::{ContentPart, Message, Role};
use oc_schema::message::Message as SessionMessage;
use oc_schema::types::AttachmentSource;
use serde_json::Value;
use tokio::time::Instant;

use crate::project::Resolved;

const CACHE_CAPACITY: usize = 512;
const SESSION_CACHE_CAPACITY: usize = 256;
/// How long one directory's lookup may take.
pub const RESOLVE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a lookup that timed out is not tried again.
pub const FAILURE_TTL: Duration = Duration::from_secs(30);
const MAX_CANDIDATES: usize = 32;

/// What a path a message names is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Directory,
    /// A file or a directory: the file system says which.
    Unknown,
}

/// A path a message touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub path: String,
    pub kind: Kind,
}

/// The `file:` attachments of stored user messages, by message ID (`attachFiles`): the request message built from
/// a user message carries them as read candidates, whatever its content says about them.
pub type Attachments = HashMap<String, Vec<Candidate>>;

/// [`Attachments`] of a session's stored messages.
pub fn attachments(messages: &[SessionMessage]) -> Attachments {
    let mut out = Attachments::new();
    for message in messages {
        let SessionMessage::User { id, files, .. } = message else { continue };
        let candidates: Vec<Candidate> = files
            .iter()
            .flatten()
            .rev()
            .filter_map(|file| match &file.source {
                AttachmentSource::Uri { uri } if uri.starts_with("file:") => {
                    Some(Candidate { path: uri.clone(), kind: if file.mime == "application/x-directory" { Kind::Directory } else { Kind::File } })
                }
                _ => None,
            })
            .collect();
        if !candidates.is_empty() {
            out.insert(id.clone(), candidates);
        }
    }
    out
}

/// A directory's lookup: its project, or none (`CacheEntry`). A miss that came from a timeout is not `cacheable`:
/// it is tried again after [`FAILURE_TTL`].
#[derive(Debug, Clone)]
struct Entry {
    id: Option<String>,
    cacheable: bool,
}

/// Where a session's scan stopped (`SessionCursor`), so the next request reads only the messages added since.
#[derive(Debug, Clone)]
struct Cursor {
    message_count: usize,
    head_key: String,
    tail_key: String,
    resolved: Option<String>,
    current_turn_has_primary: bool,
}

#[derive(Default)]
struct State {
    /// Lookups by directory, with when a failed one may be tried again.
    lookups: IndexMap<String, (Entry, Option<Instant>)>,
    directories: IndexMap<String, bool>,
    sessions: IndexMap<String, Cursor>,
}

/// Puts `key` last and drops the oldest entry past `capacity`.
fn remember<V>(map: &mut IndexMap<String, V>, key: &str, value: V, capacity: usize) {
    map.shift_remove(key);
    map.insert(key.to_string(), value);
    if map.len() > capacity {
        map.shift_remove_index(0);
    }
}

/// `Project.resolve(directory, { persist: false, local: true })`.
pub type Lookup = Arc<dyn Fn(PathBuf) -> Pin<Box<dyn Future<Output = Resolved> + Send>> + Send + Sync>;

/// One Location's resolver (`SessionProjectFallback.make`).
pub struct Resolver {
    /// Whether anything is looked up: only for a Location without version control.
    active: bool,
    /// The Location's directory, which relative paths resolve against.
    directory: PathBuf,
    home: PathBuf,
    /// OpenCode's own folders, whose files name no project (`localInternalRoots`).
    internal: Vec<PathBuf>,
    lookup: Lookup,
    state: parking_lot::Mutex<State>,
}

impl std::fmt::Debug for Resolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("project_fallback::Resolver").field("active", &self.active).field("directory", &self.directory).finish()
    }
}

/// Whether paths differing only in case are one (`caseInsensitive`).
const CASE_INSENSITIVE: bool = cfg!(any(target_os = "macos", windows));

/// `normalizeForCompare`.
fn comparable(path: &Path) -> PathBuf {
    let resolved = oc_git::paths::resolve(&std::env::current_dir().unwrap_or_default(), path);
    if CASE_INSENSITIVE { PathBuf::from(resolved.to_string_lossy().to_lowercase()) } else { resolved }
}

/// `patchEnvironment`: the environment a patch names on its second line.
fn patch_environment(patch_text: &str) -> Option<String> {
    let header = patch_text.trim().split('\n').nth(1)?.trim();
    let rest = header.strip_prefix("*** Environment ID:")?.trim();
    (!rest.is_empty()).then(|| rest.to_string())
}

/// `extractPatchPaths`: the files a patch for this environment touches, last first.
fn patch_paths(patch_text: &str) -> Vec<String> {
    if patch_environment(patch_text).is_some_and(|environment| environment != oc_machine::path::LOCAL) {
        return vec![];
    }
    let Ok(hunks) = oc_tools::patch::parse(patch_text) else { return vec![] };
    let mut paths = Vec::new();
    for hunk in &hunks {
        if !hunk.path().is_empty() {
            paths.push(hunk.path().to_string());
        }
        if let oc_tools::patch::Hunk::Update { move_path: Some(to), .. } = hunk
            && !to.is_empty()
        {
            paths.push(to.clone());
        }
    }
    paths.reverse();
    paths
}

/// `nonEmptyString`.
fn text<'a>(input: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty())
}

/// `collectMessageCandidates`: the paths one turn touched, newest first: writes (`primary`) and reads (`secondary`).
fn turn_candidates(group: &[&Message], attachments: &Attachments) -> (Vec<Candidate>, Vec<Candidate>) {
    let (mut primary, mut secondary) = (Vec::new(), Vec::new());
    let candidate = |path: &str, kind: Kind| Candidate { path: path.to_string(), kind };
    for message in group.iter().rev() {
        match message.role {
            Role::Assistant => {
                for part in message.content.iter().rev() {
                    let ContentPart::ToolCall(call) = part else { continue };
                    if call.namespace.is_some() || call.provider_executed == Some(true) {
                        continue;
                    }
                    let Some(input) = call.input.as_object() else { continue };
                    // `filePath` is the V1 parameter name, kept for migrated histories; `bash` the V1 tool name.
                    match call.name.as_str() {
                        "edit" | "write" => {
                            if let Some(target) = text(input, "path").or_else(|| text(input, "filePath")) {
                                primary.push(candidate(target, Kind::File));
                            }
                        }
                        "patch" => {
                            if let Some(patch_text) = text(input, "patchText") {
                                primary.extend(patch_paths(patch_text).iter().map(|target| candidate(target, Kind::File)));
                            }
                        }
                        "shell" | "bash" => {
                            if let Some(workdir) = text(input, "workdir") {
                                primary.push(candidate(workdir, Kind::Directory));
                            }
                        }
                        "cd" => {
                            if let Some(target) = text(input, "path") {
                                primary.push(candidate(target, Kind::Directory));
                            }
                        }
                        "read" => {
                            if let Some(target) = text(input, "path").or_else(|| text(input, "filePath")) {
                                secondary.push(candidate(target, Kind::Unknown));
                            }
                        }
                        "grep" => {
                            if let Some(target) = text(input, "path") {
                                secondary.push(candidate(target, Kind::Unknown));
                            }
                        }
                        "glob" => {
                            if let Some(target) = text(input, "path") {
                                secondary.push(candidate(target, Kind::Directory));
                            }
                        }
                        _ => {}
                    }
                }
            }
            Role::User => {
                if let Some(attached) = message.id.as_ref().and_then(|id| attachments.get(id)) {
                    secondary.extend(attached.iter().cloned());
                }
                for part in message.content.iter().rev() {
                    if let ContentPart::Media(media) = part
                        && let oc_ai::media::MediaSource::Url { url, .. } = &media.media.source
                        && url.starts_with("file:")
                    {
                        secondary.push(candidate(url, Kind::File));
                    }
                }
            }
            _ => {}
        }
    }
    (primary, secondary)
}

/// `groupTurns`: a user message starts a turn.
fn group_turns(messages: &[Message]) -> Vec<Vec<&Message>> {
    let mut groups: Vec<Vec<&Message>> = Vec::new();
    for message in messages {
        match groups.last_mut() {
            Some(group) if message.role != Role::User => group.push(message),
            _ => groups.push(vec![message]),
        }
    }
    groups
}

/// `messageKey`: enough of a message to tell whether the history a cursor points into is still the same.
fn message_key(message: Option<&Message>) -> String {
    let Some(message) = message else { return String::new() };
    let tail = match message.content.last() {
        None => String::new(),
        Some(ContentPart::ToolCall(part)) => format!("tool-call:{}:{}", part.id, part.name),
        Some(ContentPart::ToolResult(part)) => format!("tool-result:{}:{}", part.id, part.name),
        Some(ContentPart::Text(part)) => {
            let units: Vec<u16> = part.text.encode_utf16().collect();
            format!("text:{}:{}", units.len(), String::from_utf16_lossy(&units[..units.len().min(64)]))
        }
        Some(part) => part.type_name().to_string(),
    };
    format!("{}|{}|{}|{tail}", message.id.as_deref().unwrap_or(""), message.role.as_str(), message.content.len())
}

/// Node's `fileURLToPath` of a `file:` URL's text.
fn file_url_path(text: &str) -> Option<String> {
    let url = url::Url::parse(text).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    if url.host_str().is_some_and(|host| !host.is_empty()) {
        // A host is a UNC share on Windows and an error elsewhere.
        return if cfg!(windows) { url.to_file_path().ok().map(|path| path.to_string_lossy().into_owned()) } else { None };
    }
    crate::browser::files::file_url_to_path(&url)
}

/// What one bucket of candidates came to (`resolveBucket`).
struct Bucket {
    id: Option<String>,
    capped: bool,
    transient: bool,
}

/// What a scan of turns came to (`resolveTurns`).
struct Scan {
    id: Option<String>,
    newest_turn_has_primary: bool,
    transient: bool,
}

impl Resolver {
    /// The resolver of a Location at `directory`; `vcs` says whether it has version control.
    pub fn new(directory: &Path, vcs: bool, global: &oc_util::Global) -> Self {
        Self::with_lookup(directory, vcs, global, Arc::new(|directory| Box::pin(async move { crate::project::resolve(&directory).await })))
    }

    /// [`Resolver::new`] with the project lookup given.
    pub fn with_lookup(directory: &Path, vcs: bool, global: &oc_util::Global, lookup: Lookup) -> Self {
        let mut internal: Vec<PathBuf> = Vec::new();
        for root in [&global.data, &global.config, &global.cache, &global.state, &global.tmp, &global.bin, &global.log, &global.repos] {
            let root = comparable(root);
            if !internal.contains(&root) {
                internal.push(root);
            }
        }
        Resolver { active: !vcs, directory: directory.to_path_buf(), home: global.home.clone(), internal, lookup, state: Default::default() }
    }

    /// `isInternal`.
    fn is_internal(&self, directory: &Path) -> bool {
        let target = comparable(directory);
        self.internal.iter().any(|root| oc_git::paths::contains(root, &target))
    }

    /// `lookupDirectory`: the project of the repository holding `directory`, when it has an identity of its own.
    async fn lookup_directory(&self, directory: &Path) -> Entry {
        let miss = |cacheable| Entry { id: None, cacheable };
        // A link into OpenCode's own folders names no project either.
        let real = oc_git::paths::real_or_resolved(directory);
        if real.as_path() != directory && self.is_internal(&real) {
            return miss(true);
        }
        let Ok(found) = tokio::time::timeout(RESOLVE_TIMEOUT, (self.lookup)(directory.to_path_buf())).await else { return miss(false) };
        if found.vcs.is_none() {
            return miss(true);
        }
        // A repository identified only by its directory (no remote, no commit) says no more than the session's own.
        let canonical = oc_git::paths::real_or_resolved(&found.canonical);
        if found.id == crate::project::directory_id(&canonical) || found.id == crate::project::directory_id(&found.canonical) {
            return miss(true);
        }
        Entry { id: Some(found.id), cacheable: true }
    }

    /// The cached lookup of `directory`: for good, or for [`FAILURE_TTL`] after one that timed out.
    async fn cached_lookup(&self, directory: &Path) -> Entry {
        let key = directory.to_string_lossy().into_owned();
        {
            let mut state = self.state.lock();
            match state.lookups.get(&key) {
                Some((_, Some(expires))) if Instant::now() >= *expires => {
                    state.lookups.shift_remove(&key);
                }
                Some((entry, expires)) => {
                    let hit = (entry.clone(), *expires);
                    remember(&mut state.lookups, &key, hit.clone(), CACHE_CAPACITY);
                    return hit.0;
                }
                None => {}
            }
        }
        let entry = self.lookup_directory(directory).await;
        let expires = (!entry.cacheable).then(|| Instant::now() + FAILURE_TTL);
        remember(&mut self.state.lock().lookups, &key, (entry.clone(), expires), CACHE_CAPACITY);
        entry
    }

    fn is_directory(&self, resolved: &Path) -> bool {
        let key = resolved.to_string_lossy().into_owned();
        if let Some(known) = self.state.lock().directories.get(&key) {
            return *known;
        }
        let known = resolved.is_dir();
        remember(&mut self.state.lock().directories, &key, known, CACHE_CAPACITY);
        known
    }

    /// `normalizePath`: a path as a message wrote it, absolute; nothing for a URL or another environment's path.
    fn normalize_path(&self, input: &str) -> Option<PathBuf> {
        static SCHEME: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*://").unwrap());
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return None;
        }
        let unwrapped = if trimmed.starts_with("file:") {
            file_url_path(trimmed)?
        } else if SCHEME.is_match(trimmed) || trimmed.starts_with("data:") || trimmed.starts_with("media:") {
            return None;
        } else {
            trimmed.to_string()
        };
        if unwrapped.is_empty() {
            return None;
        }
        let target = match oc_machine::path::parse(&unwrapped) {
            Some(prefixed) if prefixed.environment != oc_machine::path::LOCAL => return None,
            Some(prefixed) => prefixed.path,
            None => unwrapped,
        };
        let home_path = target == "~" || target.starts_with("~/") || (cfg!(windows) && target.starts_with("~\\"));
        let expanded = if home_path {
            oc_git::paths::normalize(Path::new(&format!("{}{}", self.home.to_string_lossy(), &target[1..])))
        } else {
            PathBuf::from(target)
        };
        if expanded.as_os_str().is_empty() {
            return None;
        }
        Some(oc_git::paths::resolve(&self.directory, expanded))
    }

    /// `candidateDirectory`.
    fn candidate_directory(&self, candidate: &Candidate) -> Option<PathBuf> {
        let resolved = self.normalize_path(&candidate.path)?;
        let parent = |path: &Path| path.parent().map(Path::to_path_buf).unwrap_or_else(|| path.to_path_buf());
        Some(match candidate.kind {
            Kind::File => parent(&resolved),
            Kind::Directory => resolved,
            Kind::Unknown if self.is_directory(&resolved) => resolved,
            Kind::Unknown => parent(&resolved),
        })
    }

    /// `resolveBucket`.
    async fn resolve_bucket(&self, candidates: &[Candidate], tried: &mut HashSet<PathBuf>) -> Bucket {
        let mut transient = false;
        for candidate in candidates {
            let Some(directory) = self.candidate_directory(candidate) else { continue };
            if !tried.insert(comparable(&directory)) {
                continue;
            }
            if tried.len() > MAX_CANDIDATES {
                return Bucket { id: None, capped: true, transient };
            }
            if self.is_internal(&directory) {
                continue;
            }
            let entry = self.cached_lookup(&directory).await;
            if entry.id.is_some() {
                return Bucket { id: entry.id, capped: false, transient: false };
            }
            if !entry.cacheable {
                transient = true;
            }
        }
        Bucket { id: None, capped: false, transient }
    }

    /// `resolveTurns`: the newest turn that names a project wins, its writes before its reads. The oldest turn's
    /// reads count unless that turn already resolved from a write before the cursor.
    async fn resolve_turns(&self, groups: &[Vec<&Message>], attachments: &Attachments, allow_oldest_secondary: bool) -> Scan {
        let candidates: Vec<(Vec<Candidate>, Vec<Candidate>)> = groups.iter().map(|group| turn_candidates(group, attachments)).collect();
        let none = |transient| Scan { id: None, newest_turn_has_primary: false, transient };
        if candidates.iter().all(|(primary, secondary)| primary.is_empty() && secondary.is_empty()) {
            return none(false);
        }
        let mut tried = HashSet::new();
        let newest = candidates.len() - 1;
        let mut transient = false;
        for index in (0..=newest).rev() {
            let (primary, secondary) = &candidates[index];
            let found = self.resolve_bucket(primary, &mut tried).await;
            transient |= found.transient;
            if found.id.is_some() {
                return Scan { id: found.id, newest_turn_has_primary: index == newest, transient: false };
            }
            if found.capped {
                return none(transient);
            }
            if index == 0 && !allow_oldest_secondary {
                continue;
            }
            let found = self.resolve_bucket(secondary, &mut tried).await;
            transient |= found.transient;
            if found.id.is_some() {
                return Scan { id: found.id, newest_turn_has_primary: false, transient: false };
            }
            if found.capped {
                return none(transient);
            }
        }
        none(transient)
    }

    fn set_cursor(&self, session: &str, cursor: Cursor) {
        remember(&mut self.state.lock().sessions, session, cursor, SESSION_CACHE_CAPACITY);
    }

    /// `resolve`: the project ID a request of `session` with these messages names: the repository its newest turn
    /// touched, the one an earlier request resolved, or `fallback` (the session's own project).
    pub async fn resolve(&self, session: &str, fallback: &str, messages: &[Message], attachments: &Attachments) -> String {
        if !self.active {
            return fallback.to_string();
        }
        if messages.is_empty() {
            self.state.lock().sessions.shift_remove(session);
            return fallback.to_string();
        }
        let head_key = message_key(messages.first());
        let tail_key = message_key(messages.last());
        let previous = self.state.lock().sessions.get(session).cloned();
        let resumable = previous.filter(|previous| {
            messages.len() >= previous.message_count
                && previous.head_key == head_key
                && message_key(previous.message_count.checked_sub(1).and_then(|last| messages.get(last))) == previous.tail_key
        });
        if let Some(previous) = resumable {
            if messages.len() == previous.message_count {
                let resolved = previous.resolved.clone();
                self.set_cursor(session, previous);
                return resolved.unwrap_or_else(|| fallback.to_string());
            }
            let delta = &messages[previous.message_count..];
            let started_new_turn = delta.iter().any(|message| message.role == Role::User);
            let continues_previous_turn = delta.first().is_some_and(|message| message.role != Role::User);
            let scanned = self
                .resolve_turns(&group_turns(delta), attachments, !(continues_previous_turn && previous.current_turn_has_primary))
                .await;
            if scanned.id.is_none() && scanned.transient {
                // Leave the cursor behind the transient miss so it retries once the failure TTL expires.
                return previous.resolved.unwrap_or_else(|| fallback.to_string());
            }
            let resolved = scanned.id.or(previous.resolved);
            let current_turn_has_primary =
                if started_new_turn { scanned.newest_turn_has_primary } else { previous.current_turn_has_primary || scanned.newest_turn_has_primary };
            self.set_cursor(
                session,
                Cursor { message_count: messages.len(), head_key, tail_key, resolved: resolved.clone(), current_turn_has_primary },
            );
            return resolved.unwrap_or_else(|| fallback.to_string());
        }
        let scanned = self.resolve_turns(&group_turns(messages), attachments, true).await;
        if scanned.id.is_none() && scanned.transient {
            self.state.lock().sessions.shift_remove(session);
            return fallback.to_string();
        }
        self.set_cursor(
            session,
            Cursor {
                message_count: messages.len(),
                head_key,
                tail_key,
                resolved: scanned.id.clone(),
                current_turn_has_primary: scanned.newest_turn_has_primary,
            },
        );
        scanned.id.unwrap_or_else(|| fallback.to_string())
    }
}
