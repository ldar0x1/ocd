//! Claude Agent as a web search provider (`claude/websearch.ts`, `websearch.ts`, 2.6.7 #74882 #74993 #75024): searches
//! call Claude Code's own WebSearch tool on `claude --setting-sources= mcp serve`, one process shared by every
//! location while its executable and connection match. It closes after 5 minutes without a search. Starting it and
//! each search may take a minute; a failed start or search lets the next search start a fresh one. The provider is
//! offered while the integration is connected, and is never made the default: users pick it with
//! `websearch.provider`.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use indexmap::IndexMap;
use oc_mcp::protocol::{Client, ClientConfig, RequestOptions};
use oc_mcp::transport::stdio::{StdioOptions, StdioTransport};
use oc_mcp::types::ClientInfo;
use oc_tools::websearch::{ProviderError, ProviderInfo, SearchProvider, SearchResult};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::sessions::{self, Io};
use super::transcripts::RealIo;
use super::{ClaudeAgent, Kv, PROVIDER_ID, accounts};

/// How long a `claude` with no search running stays open.
pub const IDLE: Duration = Duration::from_secs(5 * 60);
/// How long `claude` may take to start and answer MCP's `initialize`.
pub const STARTUP: Duration = Duration::from_secs(60);
/// opencode sets no limit on a search provider, so a stuck claude would hold the tool call forever.
pub const SEARCH: Duration = Duration::from_secs(60);
/// Claude Code lists every file under its working directory on startup, so searches get one that stays empty.
pub const FOLDER: &str = "claude-websearch";

/// What Claude Code's WebSearch returns: lists of links, with Claude's notes on them as plain strings.
enum Item {
    Note(String),
    Links(Vec<(String, String)>),
}

fn decode(output: &Value) -> Option<Vec<Item>> {
    let mut items = vec![];
    for item in output.get("results")?.as_array()? {
        if let Some(note) = item.as_str() {
            items.push(Item::Note(note.to_string()));
            continue;
        }
        let mut links = vec![];
        for link in item.get("content")?.as_array()? {
            let title = link.get("title")?.as_str()?;
            let url = link.get("url")?.as_str()?;
            links.push((title.to_string(), url.to_string()));
        }
        items.push(Item::Links(links));
    }
    Some(items)
}

/// `results(output)`: the search results of a WebSearch output, `None` when it is not one.
pub fn results(output: &Value) -> Option<Vec<SearchResult>> {
    let items = decode(output)?;
    let mut found: Vec<SearchResult> = items
        .iter()
        .flat_map(|item| match item {
            Item::Note(_) => vec![],
            Item::Links(links) => links
                .iter()
                .map(|(title, url)| SearchResult { url: url.clone(), title: Some(title.clone()), content: None, published: None })
                .collect(),
        })
        .collect();
    let summary = items
        .iter()
        .filter_map(|item| match item {
            Item::Note(note) => Some(note.trim().to_string()),
            Item::Links(_) => None,
        })
        .filter(|note| !note.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let Some(first) = found.first_mut().filter(|_| !summary.is_empty()) else { return Some(found) };
    // opencode lists results without a field for the whole search, so the summary rides on the first one, which says so
    first.title =
        Some(format!("Summary of all results below, written by Claude (top source: {})", first.title.as_deref().unwrap_or_default()));
    first.content = Some(summary);
    Some(found)
}

/// One `claude mcp serve` to start (`Launch`). Searches share a process only when the executable and the connection
/// match.
#[derive(Debug, Clone)]
pub struct Launch {
    pub executable: String,
    /// The environment before our isolation settings (`io.env()`).
    pub process: BTreeMap<String, String>,
    pub connection: Vec<(String, String)>,
    /// The working directory: `<cache>/claude-websearch`, created when the process starts.
    pub cwd: PathBuf,
}

impl Launch {
    fn key(&self) -> Key {
        let mut connection = self.connection.clone();
        connection.sort();
        Key { executable: self.executable.clone(), connection }
    }

    /// The command line and environment of the search process.
    pub fn stdio(&self) -> StdioOptions {
        let mut environment: IndexMap<String, String> = sessions::base_env(self.process.clone(), &self.connection).into_iter().collect();
        // WebSearch returns page contents encrypted, so a model has to read them. The cheapest one is enough.
        environment.insert("ANTHROPIC_MODEL".into(), "haiku".into());
        StdioOptions {
            server: FOLDER.into(),
            command: self.executable.clone(),
            // No settings files, because one can replace the model
            args: ["--setting-sources=", "mcp", "serve"].map(String::from).to_vec(),
            cwd: self.cwd.clone(),
            environment,
            isolated: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    executable: String,
    connection: Vec<(String, String)>,
}

/// How long a pooled process may idle, start and search.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub idle: Duration,
    pub startup: Duration,
    pub search: Duration,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing { idle: IDLE, startup: STARTUP, search: SEARCH }
    }
}

type Started = Option<Result<Arc<Client>, String>>;

/// One pooled process, from its start until it is dropped or idles out.
struct Entry {
    id: u64,
    key: Key,
    started: Arc<watch::Sender<Started>>,
    /// Searches holding it; the idle timer runs only at zero.
    users: Mutex<usize>,
    idle: Mutex<Option<tokio::task::AbortHandle>>,
    /// Dropped once: the next search starts another process, and searches still running on this one can finish.
    dropped: AtomicBool,
}

impl Drop for Entry {
    // Nobody can reach it anymore, so the process closes.
    fn drop(&mut self) {
        if let Some(handle) = self.idle.lock().take() {
            handle.abort();
        }
        let started = self.started.borrow().clone();
        if let Some(Ok(client)) = started
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move { client.close().await });
        }
    }
}

impl Entry {
    async fn ready(&self) -> Result<Arc<Client>, String> {
        let mut started = self.started.subscribe();
        loop {
            if let Some(result) = started.borrow_and_update().clone() {
                return result;
            }
            if started.changed().await.is_err() {
                return Err("Claude did not start".into());
            }
        }
    }
}

/// The searches' process pool (`ClaudeWebSearch.Service`). Global, so every location shares one claude: starting one
/// per search uses far more CPU and memory.
pub struct Searches {
    timing: Timing,
    entries: Mutex<HashMap<Key, Arc<Entry>>>,
    next: AtomicU64,
    me: Weak<Searches>,
}

/// The pool every location uses.
pub fn global() -> Arc<Searches> {
    static GLOBAL: LazyLock<Arc<Searches>> = LazyLock::new(|| Searches::new(Timing::default()));
    GLOBAL.clone()
}

/// A search's hold on its process: releasing the last one starts the idle timer.
struct Hold {
    searches: Weak<Searches>,
    entry: Arc<Entry>,
}

impl Drop for Hold {
    fn drop(&mut self) {
        if let Some(searches) = self.searches.upgrade() {
            searches.release(&self.entry);
        }
    }
}

impl Searches {
    pub fn new(timing: Timing) -> Arc<Searches> {
        Arc::new_cyclic(|me| Searches { timing, entries: Mutex::new(HashMap::new()), next: AtomicU64::new(0), me: me.clone() })
    }

    /// The number of processes the pool holds.
    pub fn len(&self) -> usize {
        self.entries.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn acquire(&self, launch: &Launch) -> Hold {
        let key = launch.key();
        let mut entries = self.entries.lock();
        let entry = match entries.get(&key) {
            Some(entry) => entry.clone(),
            None => {
                let entry = Arc::new(Entry {
                    id: self.next.fetch_add(1, Ordering::SeqCst),
                    key: key.clone(),
                    started: Arc::new(watch::channel(None).0),
                    users: Mutex::new(0),
                    idle: Mutex::new(None),
                    dropped: AtomicBool::new(false),
                });
                entries.insert(key, entry.clone());
                self.start(launch.clone(), &entry);
                entry
            }
        };
        *entry.users.lock() += 1;
        if let Some(handle) = entry.idle.lock().take() {
            handle.abort();
        }
        Hold { searches: self.me.clone(), entry }
    }

    fn release(&self, entry: &Arc<Entry>) {
        let mut users = entry.users.lock();
        *users -= 1;
        if *users > 0 || entry.dropped.load(Ordering::SeqCst) {
            return;
        }
        let (searches, weak, idle) = (self.me.clone(), Arc::downgrade(entry), self.timing.idle);
        let timer = tokio::spawn(async move {
            tokio::time::sleep(idle).await;
            let (Some(searches), Some(entry)) = (searches.upgrade(), weak.upgrade()) else { return };
            searches.remove_where(&entry, |entry| *entry.users.lock() == 0);
        });
        if let Some(previous) = entry.idle.lock().replace(timer.abort_handle()) {
            previous.abort();
        }
    }

    /// Takes the entry out of the pool if it is still the one there (a late close never drops a replacement) and
    /// `check` holds.
    fn remove_where(&self, entry: &Arc<Entry>, check: impl Fn(&Entry) -> bool) {
        let removed = {
            let mut entries = self.entries.lock();
            match entries.get(&entry.key) {
                Some(current) if current.id == entry.id && check(current) => entries.remove(&entry.key),
                _ => None,
            }
        };
        // Dropped outside the lock: the last reference closes the process.
        drop(removed);
    }

    /// Runs once while this entry is live: the next search starts a new claude.
    fn drop_entry(&self, entry: &Arc<Entry>) {
        if entry.dropped.swap(true, Ordering::SeqCst) {
            return;
        }
        self.remove_where(entry, |_| true);
    }

    /// Starts the process in its own task, so it keeps starting while every search waiting for it has gone.
    fn start(&self, launch: Launch, entry: &Arc<Entry>) {
        let (searches, weak, started, timing) = (self.me.clone(), Arc::downgrade(entry), entry.started.clone(), self.timing);
        tokio::spawn(async move {
            let closed = {
                let (searches, weak) = (searches.clone(), weak.clone());
                move || {
                    if let (Some(searches), Some(entry)) = (searches.upgrade(), weak.upgrade()) {
                        searches.drop_entry(&entry);
                    }
                }
            };
            let result = connect(&launch, timing.startup, closed).await;
            match (&result, weak.upgrade()) {
                // A failed start is not kept: the next search tries again.
                (Err(_), Some(entry)) => {
                    if let Some(searches) = searches.upgrade() {
                        searches.drop_entry(&entry);
                    }
                }
                // Nobody holds it anymore: close what started too late.
                (Ok(client), None) => client.close().await,
                _ => {}
            }
            started.send_replace(Some(result));
        });
    }

    /// `ClaudeWebSearch.search(launch, query)`.
    pub async fn search(&self, launch: Launch, query: &str) -> Result<Vec<SearchResult>, ProviderError> {
        let hold = self.acquire(&launch);
        let client = hold.entry.ready().await.map_err(ProviderError::new)?;
        let cancel = CancellationToken::new();
        let timer = {
            let (cancel, search) = (cancel.clone(), self.timing.search);
            tokio::spawn(async move {
                tokio::time::sleep(search).await;
                cancel.cancel();
            })
        };
        // Sent without a `mode`, which gets the extended search. The standard one is no faster and misses recent pages.
        let options = RequestOptions { timeout: Some(self.timing.search * 2), cancel: Some(cancel.clone()), ..Default::default() };
        let reply = client.call_tool(json!({ "name": "WebSearch", "arguments": { "query": query } }), &options).await;
        timer.abort();
        let reply = match reply {
            Ok(reply) => reply,
            Err(error) => {
                // The next search starts a new claude, in case this one is stuck. Searches still running on it can finish.
                self.drop_entry(&hold.entry);
                if cancel.is_cancelled() {
                    return Err(ProviderError::new("Claude did not finish the web search within a minute"));
                }
                return Err(ProviderError::new(error.to_string()));
            }
        };
        drop(hold);
        let text = reply
            .get("content")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter(|item| item.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|item| item.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        if reply.get("isError").is_some_and(oc_ai::json::truthy) {
            let message =
                if text.contains("Please run /login") { super::login_message(super::config_dir_of(&launch.connection).as_deref()) } else { text };
            return Err(ProviderError::tool(message));
        }
        serde_json::from_str::<Value>(&text)
            .ok()
            .as_ref()
            .and_then(results)
            .ok_or_else(|| ProviderError::new(format!("Claude returned web search results that could not be read: {text}")))
    }
}

/// Starts `claude mcp serve` and connects to it, within `startup`. `closed` runs when the process goes away later.
async fn connect(launch: &Launch, startup: Duration, closed: impl Fn() + Send + Sync + 'static) -> Result<Arc<Client>, String> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let opened: Arc<Mutex<Option<Arc<Client>>>> = Arc::default();
    let attempt = {
        let opened = opened.clone();
        async move {
            tokio::fs::create_dir_all(&launch.cwd).await.map_err(|error| error.to_string())?;
            let transport = StdioTransport::new(launch.stdio(), tx);
            let client = Client::new(
                transport,
                rx,
                ClientConfig {
                    server: FOLDER.into(),
                    client_info: ClientInfo { name: "opencode".into(), version: "1".into() },
                    negotiation: None,
                    probe_timeout: None,
                    elicitation: None,
                    root_uri: String::new(),
                    without_roots: true,
                    events: false,
                    skills: false,
                    apps: false,
                },
            );
            *opened.lock() = Some(client.clone());
            client.connect(startup * 2).await.map_err(|error| error.to_string())?;
            client.set_on_close(closed);
            Ok::<_, String>(client)
        }
    };
    match tokio::time::timeout(startup, attempt).await {
        Ok(result) => result,
        Err(_) => {
            // Interrupted while starting: the half-started process goes too.
            let client = opened.lock().take();
            if let Some(client) = client {
                client.close().await;
            }
            Err("Claude did not start within a minute".into())
        }
    }
}

/// The provider of one location (`ClaudeWebSearchProvider.register`).
pub struct ClaudeSearch {
    pub owner: Weak<ClaudeAgent>,
    pub key: String,
}

#[async_trait]
impl SearchProvider for ClaudeSearch {
    fn info(&self) -> ProviderInfo {
        ProviderInfo { id: PROVIDER_ID.into(), name: "Claude Agent".into() }
    }

    async fn execute(&self, query: &str) -> Result<Vec<SearchResult>, ProviderError> {
        let owner = self.owner.upgrade().ok_or_else(|| ProviderError::new("Claude Agent is unavailable at this location"))?;
        let io = RealIo::new(owner.plugins.clone());
        let Some(executable) = io.which() else { return Err(ProviderError::new("Install Claude Code and run `claude auth login` first")) };
        let mut connection = owner.connection(&self.key);
        // Chats move to the next account folder when a plan limit refuses them, and the search follows them there
        let last = sessions::Storage::get(&Kv::new(owner.db.clone()), accounts::LAST).await;
        let dir = owner.config_dirs(&self.key).into_iter().find(|dir| last.as_ref().and_then(Value::as_str) == Some(dir.as_str()));
        if let Some(dir) = dir {
            match connection.iter_mut().find(|(k, _)| k == "CLAUDE_CONFIG_DIR") {
                Some(slot) => slot.1 = dir,
                None => connection.push(("CLAUDE_CONFIG_DIR".into(), dir)),
            }
        }
        let process = io.env();
        let connection = super::without_default_folder(&connection, &process);
        let cwd = oc_util::global::Global::resolve().cache.join(FOLDER);
        global().search(Launch { executable, process, connection, cwd }, query).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_put_claudes_summary_on_the_first_link() {
        let output = json!({ "query": "q", "results": [
            { "tool_use_id": "srv", "content": [{ "title": "A", "url": "https://a" }, { "title": "B", "url": "https://b" }] },
            "  First note.  ",
            "",
            "Second note.",
        ] });
        let found = results(&output).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].title.as_deref(), Some("Summary of all results below, written by Claude (top source: A)"));
        assert_eq!(found[0].content.as_deref(), Some("First note.\n\nSecond note."));
        assert_eq!(found[0].url, "https://a");
        assert_eq!(serde_json::to_value(&found[1]).unwrap(), json!({ "url": "https://b", "title": "B", "time": {} }));
        // Without notes the links are kept as they are; anything else is not a search result.
        let plain = json!({ "results": [{ "content": [{ "title": "A", "url": "https://a" }] }] });
        assert_eq!(results(&plain).unwrap()[0].title.as_deref(), Some("A"));
        assert!(results(&json!({ "results": [{ "content": [{ "title": "A" }] }] })).is_none());
        assert!(results(&json!({ "query": "q" })).is_none());
        assert_eq!(results(&json!({ "results": ["Only a note"] })).unwrap(), vec![]);
    }

    #[test]
    fn the_pool_closes_after_five_idle_minutes_and_waits_a_minute_to_start_and_search() {
        let timing = Timing::default();
        assert_eq!(timing.idle, Duration::from_secs(300));
        assert_eq!(timing.startup, Duration::from_secs(60));
        assert_eq!(timing.search, Duration::from_secs(60));
    }

    #[test]
    fn the_search_process_runs_mcp_serve_without_settings_in_its_own_folder() {
        let launch = Launch {
            executable: "/bin/claude".into(),
            process: BTreeMap::from([("PATH".into(), "/bin".into()), ("CLAUDE_CODE_SIMPLE".into(), "1".into())]),
            connection: vec![("ANTHROPIC_BASE_URL".into(), "https://gateway.example".into())],
            cwd: PathBuf::from("/cache/opencode/claude-websearch"),
        };
        let stdio = launch.stdio();
        assert_eq!(stdio.command, "/bin/claude");
        assert_eq!(stdio.args, ["--setting-sources=", "mcp", "serve"]);
        assert_eq!(stdio.cwd, PathBuf::from("/cache/opencode/claude-websearch"));
        assert!(stdio.isolated);
        assert_eq!(stdio.environment.get("ANTHROPIC_MODEL").map(String::as_str), Some("haiku"));
        assert_eq!(stdio.environment.get("ANTHROPIC_BASE_URL").map(String::as_str), Some("https://gateway.example"));
        assert_eq!(stdio.environment.get("DISABLE_AUTO_COMPACT").map(String::as_str), Some("1"));
        assert!(!stdio.environment.contains_key("CLAUDE_CODE_SIMPLE"));
        // The order of the connection does not split the pool.
        let mut reordered = launch.clone();
        reordered.connection.insert(0, ("CLAUDE_CONFIG_DIR".into(), "/a".into()));
        let mut other = launch.clone();
        other.connection.push(("CLAUDE_CONFIG_DIR".into(), "/a".into()));
        assert_eq!(reordered.key(), other.key());
        assert_ne!(launch.key(), other.key());
    }
}
