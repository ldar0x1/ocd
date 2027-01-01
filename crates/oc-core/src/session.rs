//! Session service (`core/src/session.ts`, `core/src/session/session.ts`): durable mutations.
//! Execution (`wake`/`interrupt`) is delegated to the coordinator held by the runtime.

use std::path::Path;

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Map, Value};

use oc_schema::event::{Delivery, SessionEvent};
use oc_schema::types::*;

use crate::bus::Bus;
use crate::inbox::{self, InboxRow, Locks};

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("Session not found: {0}")]
    NotFound(String),
    #[error("Prompt message ID conflicts with an existing durable record: {0}")]
    PromptConflict(String),
    /// `Session.ClosedError` (2.4.5): a closed Code Mode worker, or one being torn down, takes no new input.
    #[error("Session is closed and read-only: {0}")]
    Closed(String),
    /// `Session.FolderNotFoundError` (2.6.4, #70244): a child can't start in a parent's folder that is gone.
    #[error("Session folder {0} no longer exists. Move this session to an existing folder with session.move or recreate it, then retry.")]
    FolderNotFound(String),
    #[error("{0}")]
    Other(anyhow::Error),
}

impl From<anyhow::Error> for SessionError {
    /// An admission whose session was removed concurrently fails with `Session.NotFoundError` (2.6.7, #73163).
    fn from(e: anyhow::Error) -> Self {
        let missing = e.chain().find_map(|c| match c.downcast_ref::<oc_storage::projector::ProjectError>() {
            Some(oc_storage::projector::ProjectError::SessionNotFound(id)) => Some(id.clone()),
            _ => None,
        });
        match missing {
            Some(id) => SessionError::NotFound(id),
            None => SessionError::Other(e),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CreateInput {
    pub id: Option<String>,
    pub parent_id: Option<String>,
    pub location: Option<LocationRef>,
    pub title: Option<String>,
    pub agent: Option<String>,
    pub model: Option<ModelRef>,
    pub metadata: Option<Metadata>,
    pub permissions: Option<Ruleset>,
}

#[derive(Debug, Clone, Default)]
pub struct PromptInput {
    pub id: Option<String>,
    pub text: String,
    pub files: Option<Vec<FileAttachment>>,
    pub agents: Option<Vec<AgentAttachment>>,
    pub skills: Option<Vec<SkillAttachment>>,
    pub metadata: Option<Metadata>,
    pub delivery: Option<Delivery>,
    /// `resume: false` admits the prompt without ringing the session's doorbell (the caller runs it through
    /// `resume`); otherwise the admission rings it and the caller pokes the session.
    pub resume: Option<bool>,
}

#[derive(Clone)]
pub struct Sessions {
    pub bus: Bus,
    pub locks: Locks,
    pub version: String,
    /// Title generations in flight per session, each marked once a rename commits meanwhile (#68122).
    renames: std::sync::Arc<parking_lot::Mutex<std::collections::HashMap<String, Vec<std::sync::Weak<std::sync::atomic::AtomicBool>>>>>,
    /// The built-in `session.prompt` hook that needs the engine (set when it installs), run as a prompt is prepared.
    prepare: std::sync::Arc<std::sync::OnceLock<PromptHook>>,
}

/// A built-in `session.prompt` hook: called with the session's ID before the prompt is admitted.
pub type PromptHook = std::sync::Arc<dyn Fn(String) -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

/// A title generation's watch on its session's renames ([`Sessions::watch_renames`]).
pub struct RenameWatch(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl RenameWatch {
    /// Whether the session was renamed since the watch started.
    pub fn renamed(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// `path.resolve(base, rel)` (lexical).
pub fn relative_join(base: &Path, rel: &str) -> std::path::PathBuf {
    oc_util::variable::normalize(&base.join(rel))
}

pub fn relative(base: &Path, target: &Path) -> String {
    let mut b = base.components().peekable();
    let mut t = target.components().peekable();
    while let (Some(x), Some(y)) = (b.peek(), t.peek()) {
        if x != y {
            break;
        }
        b.next();
        t.next();
    }
    let mut parts: Vec<String> = b.map(|_| "..".to_string()).collect();
    parts.extend(t.map(|c| c.as_os_str().to_string_lossy().into_owned()));
    parts.join("/")
}

impl Sessions {
    pub fn new(bus: Bus, version: impl Into<String>) -> Self {
        Sessions { bus, locks: Locks::default(), version: version.into(), renames: Default::default(), prepare: Default::default() }
    }

    /// Installs the built-in `session.prompt` hook that needs the engine (once).
    pub fn set_prompt_hook(&self, hook: PromptHook) {
        let _ = self.prepare.set(hook);
    }

    pub fn get(&self, id: &str) -> Result<SessionInfo, SessionError> {
        self.bus.db().session_get(id)?.ok_or_else(|| SessionError::NotFound(id.into()))
    }

    pub async fn create(&self, input: CreateInput) -> Result<SessionInfo, SessionError> {
        let id = input.id.clone().unwrap_or_else(oc_schema::id::session);
        if let Some(existing) = self.bus.db().session_get(&id)? {
            return Ok(existing);
        }
        let parent = match &input.parent_id {
            Some(p) => Some(self.get(p)?),
            None => None,
        };
        // Removed outside opencode, so the parent still points at it. A workspace's folder can't be checked from
        // here, and an unreachable environment doesn't count as missing.
        if let Some(parent) = &parent
            && parent.location.workspace_id.is_none()
            && !Path::new(&parent.location.directory).exists()
        {
            return Err(SessionError::FolderNotFound(parent.location.directory.clone()));
        }
        // A new root session stores its directory canonically, so `/p/` and `/p` list together.
        let location = parent
            .as_ref()
            .map(|p| p.location.clone())
            .or(input.location.clone().map(|l| LocationRef { directory: crate::location::canonical_directory(&l.directory), ..l }))
            .ok_or_else(|| anyhow::anyhow!("Session.create requires either location or an existing parentID"))?;
        // A workspace's directory is not this host's: its project comes from what the database remembers (2.7.0).
        let project = crate::project::resolve_location(&self.bus, &location).await?;
        let subpath = relative(&project.directory, Path::new(&location.directory));
        let event = SessionEvent::Created {
            session_id: id.clone(),
            project_id: project.id.clone(),
            location: location.clone(),
            subpath: Some(subpath),
            parent_id: input.parent_id.clone(),
            slug: oc_storage::session::slug(),
            title: input.title.clone(),
            agent: input.agent.clone(),
            model: input.model.clone(),
            metadata: input.metadata.clone().or_else(|| parent.as_ref().and_then(|p| p.metadata.clone())),
            permissions: input.permissions.clone().or_else(|| parent.as_ref().and_then(|p| p.permissions.clone())),
            version: self.version.clone(),
        };
        match self.bus.commit_one(event) {
            Ok(_) => {}
            Err(e) => {
                if let Some(existing) = self.bus.db().session_get(&id)? {
                    return Ok(existing);
                }
                return Err(e.into());
            }
        }
        self.get(&id)
    }

    /// Existing inbox row or already-promoted message with this id (`reconcile`).
    fn reconcile(&self, session: &str, id: &str, kind: &str) -> Result<Option<Value>, SessionError> {
        let row: Option<(String, String, String, String, i64)> = self.bus.db().with(|c| {
            c.query_row(
                "SELECT session_id, type, payload, delivery, time_created FROM session_inbox WHERE id = ?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
        })?;
        if let Some((sid, k, payload, delivery, created)) = row {
            if sid != session || k != kind {
                return Err(SessionError::PromptConflict(id.into()));
            }
            let mut payload = serde_json::from_str::<Value>(&payload).unwrap_or(Value::Null);
            self.bus.db().with(|c| oc_storage::stored::hydrate_inbox(c, &mut [&mut payload]))?;
            return Ok(Some(json!({
                "id": id, "sessionID": sid, "time": {"created": created}, "type": k,
                "payload": payload, "delivery": delivery,
            })));
        }
        let msg: Option<(String, String, String, i64)> = self.bus.db().with(|c| {
            c.query_row(
                "SELECT session_id, type, data, time_created FROM session_message WHERE id = ?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
        })?;
        if let Some((sid, k, data, created)) = msg {
            if sid != session || k != kind {
                return Err(SessionError::PromptConflict(id.into()));
            }
            let mut rows = [(id.to_string(), k.clone(), data)];
            self.bus.db().with(|c| oc_storage::stored::restore(c, &mut rows))?;
            let [(_, _, data)] = rows;
            let mut payload: Map<String, Value> = serde_json::from_str(&data).unwrap_or_default();
            payload.remove("time");
            return Ok(Some(json!({
                "id": id, "sessionID": sid, "time": {"created": created}, "type": k,
                "payload": payload, "delivery": "steer",
            })));
        }
        Ok(None)
    }

    /// Commit a staged revert before new input (`SessionRevert.commit`).
    pub fn commit_revert(&self, session: &SessionInfo) -> anyhow::Result<()> {
        if let Some(revert) = &session.revert {
            self.bus.commit_one(SessionEvent::RevertCommitted {
                session_id: session.id.clone(),
                to: revert.message_id.clone(),
            })?;
        }
        Ok(())
    }

    /// `requireOpen`: a closed Code Mode worker, or one being torn down, refuses prompts, skills, shell commands,
    /// compaction and resumes.
    pub fn require_open(session: &SessionInfo) -> Result<(), SessionError> {
        if crate::codemode_agents::closed(session) {
            return Err(SessionError::Closed(session.id.clone()));
        }
        Ok(())
    }

    /// Admit a prepared user prompt; returns the inbox `User` record JSON. Unless `resume` is false, the admission
    /// rings the session's doorbell in its commit, and the caller pokes the session; a reconciled retry rings nothing.
    /// Attachment/skill preparation happens before this call.
    pub async fn prompt(&self, session_id: &str, input: PromptInput) -> Result<Value, SessionError> {
        let session = self.get(session_id)?;
        Self::require_open(&session)?;
        let id = input.id.clone().unwrap_or_else(oc_schema::id::message);
        if let Some(existing) = self.reconcile(session_id, &id, "user")? {
            return Ok(existing);
        }
        // `SessionPrompt.prepare`: a new prompt runs the `prompt` hooks before a staged revert commits and it is
        // admitted (the OpenAI plugin syncs Persistent mode there, so the prompt's first step sees it).
        if let Some(hook) = self.prepare.get() {
            hook(session_id.to_string()).await;
        }
        self.commit_revert(&session)?;
        let mut payload = Map::new();
        payload.insert("text".into(), json!(input.text));
        if let Some(a) = input.agents.as_ref().filter(|a| !a.is_empty()) {
            payload.insert("agents".into(), serde_json::to_value(a).unwrap());
        }
        if let Some(f) = input.files.as_ref().filter(|f| !f.is_empty()) {
            payload.insert("files".into(), serde_json::to_value(f).unwrap());
        }
        if let Some(s) = input.skills.as_ref().filter(|s| !s.is_empty()) {
            payload.insert("skills".into(), serde_json::to_value(s).unwrap());
        }
        if let Some(m) = &input.metadata {
            payload.insert("metadata".into(), Value::Object(m.clone()));
        }
        let delivery = input.delivery.unwrap_or(Delivery::Steer);
        let wake = input.resume != Some(false);
        inbox::admit(&self.bus, &self.locks, session_id, &id, "user", Value::Object(payload), delivery, wake).await?;
        Ok(self.inbox_item(session_id, &id)?.map(|r| r.to_api()).unwrap_or(Value::Null))
    }

    /// `Session.synthetic`: admits a synthetic notice; with `wake` (`resume` not false) the admission rings the
    /// session's doorbell in its commit, and the caller pokes the session when [`Sessions::pokeable`] says so. A
    /// reconciled duplicate rings nothing.
    #[allow(clippy::too_many_arguments)]
    pub async fn synthetic(
        &self,
        session_id: &str,
        id: Option<String>,
        text: String,
        description: Option<String>,
        metadata: Option<Metadata>,
        delivery: Option<Delivery>,
        wake: bool,
    ) -> Result<Value, SessionError> {
        self.get(session_id)?;
        let id = id.unwrap_or_else(oc_schema::id::message);
        if let Some(existing) = self.reconcile(session_id, &id, "synthetic")? {
            return Ok(existing);
        }
        let mut payload = Map::new();
        payload.insert("text".into(), json!(text));
        if let Some(d) = description {
            payload.insert("description".into(), json!(d));
        }
        if let Some(m) = metadata {
            payload.insert("metadata".into(), Value::Object(m));
        }
        inbox::admit(&self.bus, &self.locks, session_id, &id, "synthetic", Value::Object(payload), delivery.unwrap_or(Delivery::Steer), wake)
            .await?;
        Ok(self.inbox_item(session_id, &id)?.map(|r| r.to_api()).unwrap_or(Value::Null))
    }

    /// Whether an admission that rang the session's doorbell should poke it: the session exists and has no staged
    /// revert (a reverted session's doorbell stays muted until the revert clears).
    pub fn pokeable(&self, session_id: &str) -> bool {
        self.get(session_id).is_ok_and(|session| session.revert.is_none())
    }

    pub async fn compact(&self, session_id: &str, delivery: Option<Delivery>) -> Result<Value, SessionError> {
        let session = self.get(session_id)?;
        Self::require_open(&session)?;
        self.commit_revert(&session)?;
        let id = oc_schema::id::message();
        // Every accepted compaction request rings the doorbell (`admitCompaction`).
        inbox::admit(&self.bus, &self.locks, session_id, &id, "compaction", json!({}), delivery.unwrap_or(Delivery::Steer), true).await?;
        Ok(self.inbox_item(session_id, &id)?.map(|r| r.to_api()).unwrap_or(Value::Null))
    }

    fn inbox_item(&self, session_id: &str, id: &str) -> anyhow::Result<Option<InboxRow>> {
        Ok(inbox::list(&self.bus, session_id)?.into_iter().find(|r| r.id == id))
    }

    pub fn rename(&self, session_id: &str, title: &str) -> Result<(), SessionError> {
        self.get(session_id)?;
        let mut renames = self.renames.lock();
        self.bus.commit_one(SessionEvent::Renamed { session_id: session_id.into(), title: title.into() })?;
        // A rename marks the title generations in flight stale, even one that keeps the same text.
        if let Some(watches) = renames.get_mut(session_id) {
            watches.retain(|w| match w.upgrade() {
                Some(w) => {
                    w.store(true, std::sync::atomic::Ordering::SeqCst);
                    true
                }
                None => false,
            });
            if watches.is_empty() {
                renames.remove(session_id);
            }
        }
        Ok(())
    }

    /// Starts watching the session for renames, for a title generation in flight (`SessionTitle.generate`).
    pub fn watch_renames(&self, session_id: &str) -> RenameWatch {
        let watch = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut renames = self.renames.lock();
        let watches = renames.entry(session_id.to_string()).or_default();
        watches.retain(|w| w.strong_count() > 0);
        watches.push(std::sync::Arc::downgrade(&watch));
        RenameWatch(watch)
    }

    /// A generated title: renames the session unless a rename committed since `watch` started, its title is no
    /// longer `expected`, or it already reads `title`. Checked and committed together, so a rename can't land between
    /// them. Returns whether it renamed.
    pub fn rename_generated(&self, session_id: &str, title: &str, expected: Option<&str>, watch: &RenameWatch) -> Result<bool, SessionError> {
        let renames = self.renames.lock();
        let current = self.get(session_id)?;
        if watch.renamed() || current.title.as_deref() != expected || current.title.as_deref() == Some(title) {
            return Ok(false);
        }
        self.bus.commit_one(SessionEvent::Renamed { session_id: session_id.into(), title: title.into() })?;
        drop(renames);
        Ok(true)
    }

    /// `Session.archive`: publishes `session.archived` unless the session is already archived.
    pub fn archive(&self, session_id: &str) -> Result<(), SessionError> {
        let s = self.get(session_id)?;
        if s.time.archived.is_some() {
            return Ok(());
        }
        self.bus.commit_one(SessionEvent::Archived { session_id: session_id.into() })?;
        Ok(())
    }

    /// `Session.unarchive`: publishes `session.unarchived` unless the session is not archived.
    pub fn unarchive(&self, session_id: &str) -> Result<(), SessionError> {
        let s = self.get(session_id)?;
        if s.time.archived.is_none() {
            return Ok(());
        }
        self.bus.commit_one(SessionEvent::Unarchived { session_id: session_id.into() })?;
        Ok(())
    }

    pub fn set_metadata(&self, session_id: &str, metadata: Metadata) -> Result<(), SessionError> {
        self.get(session_id)?;
        self.bus.commit_one(SessionEvent::MetadataUpdated { session_id: session_id.into(), metadata })?;
        Ok(())
    }

    pub fn set_permissions(&self, session_id: &str, permissions: Ruleset) -> Result<(), SessionError> {
        self.get(session_id)?;
        self.bus.commit_one(SessionEvent::Permissions { session_id: session_id.into(), permissions })?;
        Ok(())
    }

    pub fn switch_agent(&self, session_id: &str, agent: &str) -> Result<(), SessionError> {
        let s = self.get(session_id)?;
        // Without a stored agent the session runs as its location's default, which its last step records (2.4.1).
        let current = match &s.agent {
            Some(stored) => Some(stored.clone()),
            None => self
                .bus
                .db()
                .with(|c| Ok(crate::subagent_report::last_assistant_after(c, session_id, None)))
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|m| match m {
                    oc_schema::Message::Assistant(a) => Some(a.agent),
                    _ => None,
                }),
        };
        if current.as_deref() == Some(agent) {
            return Ok(());
        }
        self.bus.commit_one(SessionEvent::AgentSelected {
            session_id: session_id.into(),
            agent: agent.into(),
            previous: s.agent.clone(),
        })?;
        Ok(())
    }

    pub fn switch_model(&self, session_id: &str, model: ModelRef) -> Result<(), SessionError> {
        let s = self.get(session_id)?;
        let same = s.model.as_ref().is_some_and(|m| {
            m.provider_id == model.provider_id
                && m.id == model.id
                && m.variant.as_deref().unwrap_or("default") == model.variant.as_deref().unwrap_or("default")
        });
        if same {
            return Ok(());
        }
        self.bus.commit_one(SessionEvent::ModelSelected { session_id: session_id.into(), model, previous: s.model.clone() })?;
        Ok(())
    }

    pub fn view(&self, session_id: &str, idle: u64) -> Result<(), SessionError> {
        let s = self.get(session_id)?;
        let Some(t) = s.time.idle else { return Ok(()) };
        if idle > t || s.time.viewed.is_some_and(|v| v >= idle) {
            return Ok(());
        }
        self.bus.commit_one(SessionEvent::Viewed { session_id: session_id.into(), idle })?;
        Ok(())
    }

    /// Execution claim (`store.claim` / `release`), run inside the event commit.
    pub fn claim(c: &rusqlite::Connection, session: &str) -> rusqlite::Result<()> {
        c.execute(
            "UPDATE session_v2 SET time_suspended = ? WHERE id = ? AND time_suspended IS NULL",
            params![oc_schema::id::now_ms() as i64, session],
        )?;
        Ok(())
    }

    /// `store.release`: releases the claim and resets resume accounting; terminal events call this on commit. The
    /// doorbell is left alone: work recorded during settlement still needs a successor (2.6.7).
    pub fn release(c: &rusqlite::Connection, session: &str) -> rusqlite::Result<()> {
        c.execute("UPDATE session_v2 SET time_suspended = NULL, resume_attempts = 0 WHERE id = ?", [session])?;
        Ok(())
    }

    /// `store.abandonSubtrees` (2.6.7): abandons every session nobody will drain again, with its whole subtree:
    /// children whose parent was deleted and, given the Code Mode `marker` key, every Code Mode worker (`agent()` and
    /// `agent.start()` children, idle or not, marked by the key whose `childID` names the session itself), whose
    /// script died with the previous process. Sessions in `keep`, and their subtrees, are left alone. Clears their
    /// claims, resume accounting and doorbells and deletes the still-running job rows they own or are, so no job
    /// resume revives them; settled reports stay for the caller to deliver without waking anyone. Returns the
    /// abandoned sessions that had state to clear or job rows of their own.
    pub fn abandon_subtrees(c: &rusqlite::Connection, marker: Option<&str>, keep: &std::collections::HashSet<String>) -> rusqlite::Result<Vec<String>> {
        // One JSON parameter, so a large `keep` never meets SQLite's bind-variable limit.
        let keep = serde_json::to_string(&keep.iter().collect::<Vec<_>>()).unwrap_or_else(|_| "[]".into());
        let marker_root = if marker.is_some() {
            "OR ((CASE WHEN json_valid(s.metadata) THEN json_extract(s.metadata, ?2) END) = s.id \
               AND (CASE WHEN json_valid(s.metadata) THEN json_type(s.metadata, ?3) END) IN ('true', 'false'))"
        } else {
            ""
        };
        let tree = format!(
            "WITH RECURSIVE dead_tree(id) AS ( \
               SELECT s.id FROM session_v2 AS s \
               WHERE NOT EXISTS (SELECT 1 FROM json_each(?1) AS k WHERE k.value = s.id) \
                 AND ((s.parent_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM session_v2 AS p WHERE p.id = s.parent_id)) \
                   {marker_root}) \
               UNION \
               SELECT child.id FROM session_v2 AS child JOIN dead_tree ON child.parent_id = dead_tree.id \
               WHERE NOT EXISTS (SELECT 1 FROM json_each(?1) AS k WHERE k.value = child.id) \
             ) "
        );
        let paths = marker.map(|marker| (format!("$.{marker}.childID"), format!("$.{marker}.structured")));
        let bind = |s: &mut rusqlite::Statement<'_>| -> rusqlite::Result<()> {
            s.raw_bind_parameter(1, &keep)?;
            if let Some((child, structured)) = &paths {
                s.raw_bind_parameter(2, child)?;
                s.raw_bind_parameter(3, structured)?;
            }
            Ok(())
        };
        // Only sessions with state to clear or reports owed to them count as abandoned: a long-finished `agent()`
        // child is left untouched.
        let mut select = c.prepare(&format!(
            "{tree} SELECT s.id FROM session_v2 AS s WHERE s.id IN (SELECT id FROM dead_tree) \
               AND (s.time_suspended IS NOT NULL OR s.resume_attempts <> 0 OR s.doorbell = 1 \
                 OR s.id IN (SELECT session_id FROM job) OR s.id IN (SELECT child_session_id FROM job))"
        ))?;
        bind(&mut select)?;
        let mut abandoned = Vec::new();
        let mut rows = select.raw_query();
        while let Some(row) = rows.next()? {
            abandoned.push(row.get(0)?);
        }
        drop(rows);
        let mut update = c.prepare(&format!(
            "{tree} UPDATE session_v2 SET time_suspended = NULL, resume_attempts = 0, doorbell = 0 \
             WHERE id IN (SELECT id FROM dead_tree) AND (time_suspended IS NOT NULL OR resume_attempts <> 0 OR doorbell = 1)"
        ))?;
        bind(&mut update)?;
        update.raw_execute()?;
        let mut delete = c.prepare(&format!(
            "{tree} DELETE FROM job WHERE status = 'running' \
               AND (session_id IN (SELECT id FROM dead_tree) OR child_session_id IN (SELECT id FROM dead_tree))"
        ))?;
        bind(&mut delete)?;
        delete.raw_execute()?;
        Ok(abandoned)
    }
}

// ---------- fork / delete (`core/src/session.ts:319-377`) ----------

/// The publish metadata of `session.forked`: `{ sideThread: true }` for a side fork, none otherwise.
pub fn side_publish_metadata(side: bool) -> Option<Metadata> {
    side.then(|| {
        let mut metadata = Metadata::new();
        metadata.insert(crate::side::PUBLISH_KEY.into(), Value::Bool(true));
        metadata
    })
}

#[derive(Debug, thiserror::Error)]
pub enum ForkError {
    #[error("Session has no messages to fork")]
    Empty,
    #[error("Message not found: {0}")]
    MessageNotFound(String),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl Sessions {
    /// Fork `session_id` before `before` (exclusive) or through its latest message.
    pub fn fork(&self, session_id: &str, before: Option<&str>) -> Result<SessionInfo, ForkError> {
        self.fork_with(session_id, before, false)
    }

    /// `Session.fork(input, side)`: a side fork says so in its publish metadata (`{ sideThread: true }`), which the
    /// projector turns into the stored mark and the shorter copy; its caller admits the side-thread notice instead
    /// of running the fork hooks.
    pub fn fork_with(&self, session_id: &str, before: Option<&str>, side: bool) -> Result<SessionInfo, ForkError> {
        self.get(session_id)?;
        let msgs = self.bus.db().session_messages(session_id)?;
        let boundary = match before {
            Some(id) => {
                if !msgs.iter().any(|(_, m)| m.id() == id) {
                    return Err(ForkError::MessageNotFound(id.into()));
                }
                ForkBoundary { kind: ForkBoundaryType::Before, message_id: id.into() }
            }
            None => {
                let Some((_, last)) = msgs.last() else { return Err(ForkError::Empty) };
                ForkBoundary { kind: ForkBoundaryType::Through, message_id: last.id().into() }
            }
        };
        // The projector seeds the fork from the parent's instruction state at the boundary when it can; these newest
        // values are its fallback (2.5.1, #69000).
        let instructions = crate::instruction_state::current(&self.bus, session_id)?;
        let entries: Vec<oc_schema::event::InstructionEntryValue> = self.bus.db().with(|c| {
            let mut s = c.prepare("SELECT key, value, removed FROM instruction_entry WHERE session_id = ? ORDER BY key")?;
            let r = s
                .query_map([session_id], |r| {
                    let v: Option<String> = r.get(1)?;
                    Ok(oc_schema::event::InstructionEntryValue {
                        key: r.get(0)?,
                        value: v.and_then(|v| serde_json::from_str(&v).ok()),
                        removed: r.get(2)?,
                    })
                })?
                .collect();
            r
        })?;
        let id = oc_schema::id::session();
        let event = SessionEvent::Forked {
            session_id: id.clone(),
            parent_id: session_id.into(),
            boundary,
            instructions,
            instruction_entries: (!entries.is_empty()).then_some(entries),
        };
        self.bus.commit(vec![crate::bus::Durable1 { event, metadata: side_publish_metadata(side), id: None }])?;
        Ok(self.get(&id)?)
    }

    /// `Session.sideParent`: the session a `/btw` side thread was opened beside; `None` for any other session.
    pub fn side_parent(&self, session_id: &str) -> Option<String> {
        self.bus.db().session_side_parent(session_id).ok().flatten()
    }

    /// Whether the session is a `/btw` side thread (`!!session.fork && sideParent(id) !== undefined`).
    pub fn is_side(&self, session: &SessionInfo) -> bool {
        session.fork.is_some() && self.side_parent(&session.id).is_some()
    }

    /// `Session.listSides`: the session's `/btw` side threads, newest first.
    pub fn list_sides(&self, session_id: &str) -> Result<Vec<SessionInfo>, SessionError> {
        self.get(session_id)?;
        Ok(self.bus.db().session_sides(session_id)?)
    }

    /// `Session.createSide` up to its prompt: a side fork renamed to the question on one line, with the side-thread
    /// notice admitted without resuming. The caller prompts the thread with the question (its prompt hooks run in
    /// the thread's location) and reads the thread again.
    pub async fn open_side(&self, session_id: &str, question: &str) -> Result<SessionInfo, ForkError> {
        let thread = self.fork_with(session_id, None, true)?;
        self.start_side(&thread.id, question).await?;
        Ok(thread)
    }

    /// What `Session.createSide` does to a fresh side fork before prompting it: the title (the question on one
    /// line) and the side-thread notice, admitted without resuming.
    pub async fn start_side(&self, thread_id: &str, question: &str) -> Result<(), SessionError> {
        self.rename(thread_id, &crate::side::title(question))?;
        let mut metadata = Metadata::new();
        metadata.insert("notice".into(), json!(crate::side::NOTICE_KIND));
        self.synthetic(
            thread_id,
            None,
            crate::side::NOTICE.to_string(),
            Some(crate::side::NOTICE_DESCRIPTION.to_string()),
            Some(metadata),
            None,
            false,
        )
        .await?;
        Ok(())
    }

    /// Delete a session, its children and its `/btw` side threads (callers interrupt execution first).
    pub fn remove(&self, session_id: &str) -> Result<(), SessionError> {
        self.get(session_id)?;
        let mut children: Vec<String> = self.bus.db().with(|c| {
            let mut s = c.prepare("SELECT id FROM session_v2 WHERE parent_id = ?")?;
            let r = s.query_map([session_id], |r| r.get(0))?.collect();
            r
        })?;
        children.extend(self.bus.db().session_sides(session_id)?.into_iter().map(|side| side.id));
        for child in children {
            let _ = self.remove(&child);
        }
        self.bus.commit_one(SessionEvent::Deleted { session_id: session_id.into() })?;
        self.bus.db().with(|c| {
            c.execute("DELETE FROM event WHERE aggregate_id = ?", [session_id])?;
            c.execute("DELETE FROM event_sequence WHERE aggregate_id = ?", [session_id])
        })?;
        Ok(())
    }

    pub fn revert_clear(&self, session_id: &str) -> Result<(), SessionError> {
        self.get(session_id)?;
        self.bus.commit_one(SessionEvent::RevertCleared { session_id: session_id.into() })?;
        Ok(())
    }

    pub fn revert_commit_now(&self, session_id: &str) -> Result<(), SessionError> {
        let s = self.get(session_id)?;
        self.commit_revert(&s)?;
        Ok(())
    }
}
