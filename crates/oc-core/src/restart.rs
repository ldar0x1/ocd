//! Restart recovery (`core/session/execution/restart.ts`, 2.3.0): resume sessions whose execution claim survived a
//! process exit, and settle background jobs that were pending at that time. Shell and image outcomes are admitted
//! first, then subagent rows: a finished row replays its formatted report, a running child only counts its restart
//! attempt. Directly driven children resume like root sessions; recovered subagent jobs start last.
//!
//! The doorbell (2.6.7, #67630): notices admitted during the sweep ring their sessions' doorbells in SQLite, and
//! their pokes wait until every suspended session counted its attempt. Subtrees nobody will drain again (children of
//! a deleted parent, dead Code Mode workers, cancelled subagent children) are abandoned with their claims, doorbells
//! and running job rows; a settled report still owed to an abandoned parent reaches its inbox quietly. Only a sweep
//! that completes pokes every session still ringing without a claim, after silencing doorbells whose work is gone.
//!
//! Shell commands that survived the restart in the process daemon are taken back: a running shell job is watched
//! again (`ShellTool.reattach`), and a foreground shell call the previous server left unsettled is settled as moved
//! to the background (`settleBackgroundedCalls`). A shell job whose command is gone is reported cancelled.
//!
//! Code Mode (2.4.6): with `full_codemode`, a script a planned handoff saved (`codemode_runs`) is resumed by replay
//! (S16): a running script job, or a running execute call whose run has no job row, re-runs as a background job under
//! the run's ID, its call settled as still running, and its result arriving later as a notice. A script that can't be
//! resumed (nothing saved, another build's, or the flag off) is reported interrupted, its saved run discarded and its
//! running call failed with "Interrupted by server restart."; the commands such a call started are stopped. With
//! `full_codemode`, the interruption notice of a script that was still running wakes its idle owner unless the owner
//! is a Code Mode worker. Under `subagent_join` a resumed script's job starts only once surviving subagent jobs are
//! restored and rehydrated (2.6.4, #71470), its call still settled before any session continues its turn.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rusqlite::OptionalExtension;
use serde_json::{json, Value};

use oc_schema::event::SessionEvent;
use oc_schema::message::{AssistantContent, ToolState};
use oc_schema::types::SessionError;
use oc_tools::host::{JobRecovery, JobStatus};

use crate::job::{parse_status, subagent_notice_with, SubagentNotice};
use crate::session::SessionError as Admission;
use crate::runner::Engine;

pub const DEFAULT_MAX_ATTEMPTS: i64 = 10;
pub const RESTART_TEXT: &str =
    "The server restarted while you were working. Continue from where you left off without repeating completed work.";
const RESUME_EXHAUSTED: &str = "Execution was interrupted repeatedly and will not be resumed automatically.";

const CODEMODE_INTERRUPTED: &str = "Interrupted by server restart.";

/// An execute call (`codeModeCall`): running with the run it saved, or completed with the job it moved to.
#[derive(Clone)]
struct CodeModeCall {
    message_id: String,
    call_id: String,
    executed: bool,
    running: bool,
    run_id: String,
}

fn code_mode_call(message_id: &str, part: &AssistantContent) -> Option<CodeModeCall> {
    let AssistantContent::Tool { id, name, executed, state, .. } = part else { return None };
    if name != oc_codemode::execute_tool::NAME {
        return None;
    }
    let (running, run_id) = match state {
        ToolState::Running { data, .. } => (true, data.as_ref()?.get("runID")?.as_str()?),
        ToolState::Completed { metadata, .. } => (false, metadata.as_ref()?.get("jobID")?.as_str()?),
        _ => return None,
    };
    Some(CodeModeCall {
        message_id: message_id.to_string(),
        call_id: id.clone(),
        executed: executed == &Some(true),
        running,
        run_id: run_id.to_string(),
    })
}

/// The execute calls in `messages`, in order.
fn code_mode_calls<'a>(messages: impl IntoIterator<Item = &'a oc_schema::message::Assistant>) -> Vec<CodeModeCall> {
    messages.into_iter().flat_map(|a| a.content.iter().filter_map(|part| code_mode_call(&a.id, part))).collect()
}

/// A script this boot resumes (`ResumableCodeModeScript`): started once the shell sweeps are done.
struct ResumedScript {
    session_id: String,
    call: CodeModeCall,
    /// A job that was in the background keeps its row's notification ID.
    notification_id: Option<String>,
    execute: futures::future::BoxFuture<'static, Result<oc_tools::ToolResult, oc_tools::ToolError>>,
    output: crate::codemode_job::Output,
    worker: bool,
}

/// `resumeCodeModeCall`'s outcome.
enum Resume {
    FlagOff,
    Unavailable,
    Resumed(futures::future::BoxFuture<'static, Result<oc_tools::ToolResult, oc_tools::ToolError>>, crate::codemode_job::Output),
}

/// A persisted `job.background/*` record.
struct Background {
    id: String,
    notification_id: String,
    recovery: JobRecovery,
    status: JobStatus,
    output: Option<String>,
    error: Option<String>,
}

fn background(v: &Value) -> Option<Background> {
    Some(Background {
        id: v.get("id")?.as_str()?.to_string(),
        notification_id: v.get("notificationID")?.as_str()?.to_string(),
        recovery: serde_json::from_value(v.get("recovery")?.clone()).ok()?,
        status: parse_status(v.get("status").and_then(Value::as_str).unwrap_or("cancelled")),
        output: v.get("output").and_then(Value::as_str).map(str::to_string),
        error: v.get("error").and_then(Value::as_str).map(str::to_string),
    })
}

impl Engine {
    /// `SessionStore.listSuspended`: sessions with an unreleased claim, including directly driven children.
    fn list_suspended(&self) -> anyhow::Result<Vec<String>> {
        self.app.db.with(|c| {
            let mut s = c.prepare("SELECT id FROM session_v2 WHERE time_suspended IS NOT NULL")?;
            let r = s.query_map([], |r| r.get(0))?.collect();
            r
        })
    }

    /// `prepareResume`: count the attempt durably; terminalize past the budget, else admit the restart notice.
    async fn prepare_resume(&self, id: &str) -> anyhow::Result<bool> {
        let attempts: Option<i64> = self.app.db.with(|c| {
            c.query_row(
                "UPDATE session_v2 SET resume_attempts = resume_attempts + 1 WHERE id = ? RETURNING resume_attempts",
                [id],
                |r| r.get(0),
            )
            .optional()
        })?;
        let Some(attempts) = attempts else { return Ok(false) };
        if attempts > DEFAULT_MAX_ATTEMPTS {
            let session = id.to_string();
            self.app.bus.commit_with(
                vec![SessionEvent::ExecutionFailed { session_id: session.clone(), error: SessionError::new("aborted", RESUME_EXHAUSTED) }
                    .into()],
                // The release clears the claim, resets the counter and silences the doorbell atomically with the
                // terminal event.
                |c, _, _| {
                    crate::session::Sessions::release(c, &session)?;
                    crate::doorbell::silence(c, &session)?;
                    Ok(())
                },
            )?;
            return Ok(false);
        }
        // Published straight to the session and outside any location, as upstream's boot does, not through its inbox:
        // a Code Mode notice this boot admitted ahead of it would otherwise hold it behind itself.
        crate::bus::without_location(|| {
            self.app.bus.commit_one(SessionEvent::Synthetic {
                session_id: id.to_string(),
                text: RESTART_TEXT.into(),
                description: Some("Continuing after restart".into()),
                metadata: json!({"notice": "restart"}).as_object().cloned(),
            })
        })?;
        Ok(true)
    }

    /// `shellOf(sessionID)`: the shell service once the session's location took back the commands the daemon still
    /// runs for it, with the location's output limits; `None` for a session that is gone, a remote workspace or a
    /// directory that is gone (whose commands are reported like any lost background work).
    async fn shell_of(&self, session_id: &str) -> Option<(usize, usize)> {
        let session = self.app.sessions.get(session_id).ok()?;
        if session.location.workspace_id.is_some() || !std::path::Path::new(&session.location.directory).is_dir() {
            return None;
        }
        // Commands are kept under the location's canonical directory, as the shell tool started them.
        let location = self.location(&session.location.directory).await.ok()?;
        self.shell.recover(&location.directory.to_string_lossy(), None, &session.project_id).await;
        let limits = oc_config::fold::tool_output(&location.entries).map(|t| (t.max_lines, t.max_bytes));
        let (lines, bytes) = limits.unwrap_or_default();
        Some((
            lines.map(|v| v as usize).unwrap_or(oc_tools::tool_output::MAX_LINES),
            bytes.map(|v| v as usize).unwrap_or(oc_tools::tool_output::MAX_BYTES),
        ))
    }

    /// `ShellTool.reattach`: watches a command taken over from a previous server as a background job of its session,
    /// and notifies the session when it finishes, as for a command the model ran in the background. A finished
    /// command's notice is admitted before this returns.
    async fn reattach_shell(
        self: &Arc<Self>,
        notices: &Notices,
        session_id: &str,
        info: oc_schema::message::ShellInfo,
        notification_id: Option<String>,
        limits: (usize, usize),
    ) {
        // Reattaching is idempotent per shell (2.6.4, #71479): a shell that already has a job keeps its one watcher.
        if self.app.jobs.get(&info.id).is_some() {
            return;
        }
        let job = oc_tools::tools::shell::job(self.shell.clone(), info.clone(), limits.0, limits.1, None);
        let started = self.app.jobs.start_input(crate::job::StartInput {
            id: info.id.clone(),
            kind: "shell".into(),
            title: Some(info.command.clone()),
            metadata_session: Some(session_id.to_string()),
            // A persistent shell keeps its marker (2.6.4, #71445).
            recovery: Some(JobRecovery::Shell {
                session_id: session_id.into(),
                shell_id: info.id.clone(),
                command: info.command.clone(),
                persistent: (info.metadata.get("persistent").and_then(Value::as_bool) == Some(true)).then_some(true),
            }),
            notification_id,
            background: true,
            run: job.run,
        });
        let finished = self.shell.get(&info.id).is_ok_and(|current| current.status != oc_schema::message::ShellStatus::Running);
        let notify = {
            let app = self.app.clone();
            let mut settled = job.settled;
            let (job_id, shell_id, command, session) = (started.id.clone(), info.id.clone(), info.command.clone(), session_id.to_string());
            async move {
                let job = app.jobs.wait(&job_id).await?;
                if job.status == JobStatus::Running {
                    return None;
                }
                let output = if job.status == JobStatus::Completed {
                    settled.wait_for(Option::is_some).await.ok().and_then(|o| o.clone())
                } else {
                    None
                };
                let note = oc_tools::tools::shell::job_notice(&shell_id, &job, &command, output.as_ref());
                Some((SubagentNotice { id: job.notification_id.clone(), session_id: session, text: note.text, description: command, metadata: note.metadata }, job.notification_id))
            }
        };
        if finished {
            if let Some((notice, notification)) = notify.await {
                // A session deleted while its command ran has no one left to tell.
                match notices.synthetic(&self.app, notice, true).await {
                    Ok(()) | Err(Admission::NotFound(_)) => {
                        if let Some(id) = notification {
                            self.app.jobs.complete_background(&id);
                        }
                    }
                    Err(error) => tracing::warn!(id = %info.id, error = %error, "failed to report a recovered shell command"),
                }
            }
            return;
        }
        let (engine, notices) = (self.clone(), notices.clone());
        tokio::spawn(async move {
            let Some((notice, notification)) = notify.await else { return };
            let session = notice.session_id.clone();
            // Through the sweep's notices, whose poke waits for its last phase.
            match notices.synthetic(&engine.app, notice, true).await {
                Ok(()) | Err(Admission::NotFound(_)) => {}
                Err(error) => {
                    tracing::warn!(sessionID = %session, error = %error, "failed to report a recovered shell command");
                    return;
                }
            }
            if let Some(id) = notification {
                engine.app.jobs.complete_background(&id);
            }
        });
    }

    /// `recoverShellJob`: a shell job the previous server left running is watched again if its command is still
    /// known (running, or finished during the restart); otherwise it is reported as lost.
    async fn recover_shell_job(self: &Arc<Self>, bg: &Background, notices: &Notices, reattached: &mut HashSet<String>) {
        let JobRecovery::Shell { session_id, shell_id, .. } = &bg.recovery else { return };
        if bg.status == JobStatus::Running
            && let Some(limits) = self.shell_of(session_id).await
            && let Ok(info) = self.shell.get(shell_id)
        {
            reattached.insert(info.id.clone());
            self.reattach_shell(notices, session_id, info, Some(bg.notification_id.clone()), limits).await;
            return;
        }
        self.recover_shell(bg).await;
    }

    /// `settleBackgroundedCalls`: a server that stopped (shut down or killed) during a foreground shell call leaves
    /// the call unsettled, its command still running in the daemon. Settle the call as moved to the background and
    /// watch the command.
    async fn settle_backgrounded_calls(self: &Arc<Self>, session_id: &str, notices: &Notices, reattached: &HashSet<String>) -> anyhow::Result<()> {
        let messages = self.app.db.session_messages(session_id)?;
        let since = messages
            .iter()
            .filter(|(_, m)| matches!(m, oc_schema::Message::Compaction(c) if matches!(c.status, oc_schema::message::CompactionStatus::Completed { .. })))
            .map(|(seq, _)| *seq)
            .max();
        let calls: Vec<(String, String, bool)> = messages
            .iter()
            .filter(|(seq, _)| since.is_none_or(|since| *seq >= since))
            .filter_map(|(_, m)| match m {
                oc_schema::Message::Assistant(a) if a.time.completed.is_none() => Some(a),
                _ => None,
            })
            .flat_map(|a| {
                a.content.iter().filter_map(|part| match part {
                    oc_schema::message::AssistantContent::Tool { id, name, executed, state: oc_schema::message::ToolState::Running { .. }, .. }
                        if name == "shell" =>
                    {
                        Some((a.id.clone(), id.clone(), executed == &Some(true)))
                    }
                    _ => None,
                })
            })
            .collect();
        if calls.is_empty() {
            return Ok(());
        }
        let Some(limits) = self.shell_of(session_id).await else { return Ok(()) };
        for (assistant, call, executed) in calls {
            let tool_call = oc_tools::shell::daemon::ToolCall {
                session_id: session_id.into(),
                assistant_message_id: assistant.clone(),
                call_id: call.clone(),
            };
            let Some(info) = self.shell.by_tool_call(&tool_call) else { continue };
            let (content, metadata) = oc_tools::tools::shell::background_tool_result(&info);
            self.app.bus.commit_one(SessionEvent::ToolSuccess {
                session_id: session_id.into(),
                assistant_message_id: assistant,
                id: call,
                content,
                metadata: Some(metadata),
                executed,
                native: None,
            })?;
            // Backgrounded but stopped before the call was settled: its job row was already reattached (and, for a
            // command that already finished, may even be done).
            if reattached.contains(&info.id) {
                continue;
            }
            self.reattach_shell(notices, session_id, info, None, limits).await;
        }
        Ok(())
    }

    async fn recover_shell(&self, bg: &Background) {
        let JobRecovery::Shell { session_id, shell_id, command, .. } = &bg.recovery else { return };
        let state = if bg.status == JobStatus::Running { "cancelled" } else { bg.status.as_str() };
        let text = match (bg.status, state) {
            (JobStatus::Running, _) => "Command cancelled because the server restarted".to_string(),
            (_, "completed") => bg.output.clone().unwrap_or_else(|| "Command completed".into()),
            (_, "error") => bg.error.clone().unwrap_or_else(|| "Command failed".into()),
            _ => "Command cancelled".into(),
        };
        let notice = oc_tools::shell::result::notification(shell_id, Some(&bg.id), command, state, &text, None);
        // Restart notices must not revive idle owners of long-lived shells.
        let _ = self
            .app
            .sessions
            .synthetic(session_id, Some(bg.notification_id.clone()), notice.text, Some(command.clone()), Some(notice.metadata), None, false)
            .await;
        self.app.jobs.complete_background(&bg.notification_id);
    }

    /// `recoverImage`: an image job pending at the restart becomes its `<background-result kind="image">` notice.
    async fn recover_image(&self, bg: &Background) {
        let JobRecovery::Image { session_id, path, model } = &bg.recovery else { return };
        let body = match bg.status {
            JobStatus::Running => format!("Image request for {path} was cancelled because the server restarted."),
            JobStatus::Completed => bg.output.clone().unwrap_or_else(|| format!("Image request finished. Saved image: {path} ({model}).")),
            JobStatus::Error => bg.error.clone().unwrap_or_else(|| format!("Image request failed for {path}.")),
            _ => format!("Image request for {path} was cancelled."),
        };
        let state = if bg.status == JobStatus::Running { "cancelled" } else { bg.status.as_str() };
        let text = oc_tools::tools::image_generate::notice(&bg.id, state, &body);
        let metadata = json!({ "source": "generate_image", "jobID": bg.id, "state": state, "path": path });
        let _ = self
            .app
            .sessions
            .synthetic(session_id, Some(bg.notification_id.clone()), text, Some("Image generation".into()), metadata.as_object().cloned(), None, false)
            .await;
        self.app.jobs.complete_background(&bg.notification_id);
    }

    /// `recoverVideoJob`: the video service keeps polling a running video itself, here or in another server, so the
    /// tool's wait, copy and notice just continue. Without the session's location, or once the job settled, it becomes
    /// its `<background-result kind="video">` notice.
    async fn recover_video(self: &Arc<Self>, bg: &Background) {
        let JobRecovery::Video { session_id, path, video_id } = &bg.recovery else { return };
        // Why a still-running job could not be recovered, reported instead of guessing a cause (2.6.4, #71647).
        let session = self.app.sessions.get(session_id).ok();
        let failure = match &session {
            None => "its session no longer exists",
            Some(session) if !std::path::Path::new(&session.location.directory).is_dir() => "its project folder no longer exists",
            Some(session) if session.location.workspace_id.is_some() => "an unexpected recovery error",
            Some(_) => "",
        };
        if bg.status == JobStatus::Running && failure.is_empty() {
            self.track_video(oc_tools::host::VideoTrack {
                session_id: session_id.clone(),
                video_id: video_id.clone(),
                path: path.clone(),
                title: None,
                notification_id: Some(bg.notification_id.clone()),
            });
            return;
        }
        let body = match bg.status {
            JobStatus::Running => {
                format!("Video request for {path} couldn't be saved after the server restarted: {failure}.")
            }
            JobStatus::Completed => bg.output.clone().unwrap_or_else(|| format!("Video request finished. Saved video: {path}.")),
            JobStatus::Error => bg.error.clone().unwrap_or_else(|| format!("Video request failed for {path}.")),
            _ => format!("Video request for {path} was cancelled."),
        };
        let state = if bg.status == JobStatus::Running { "cancelled" } else { bg.status.as_str() };
        let text = oc_tools::tools::video_generate::notice(&bg.id, state, &body);
        let metadata = json!({ "source": oc_tools::tools::video_generate::NAME, "jobID": bg.id, "state": state, "path": path });
        // Restart notices must not revive idle owners of background tools.
        let _ = self
            .app
            .sessions
            .synthetic(session_id, Some(bg.notification_id.clone()), text, Some("Video generation".into()), metadata.as_object().cloned(), None, false)
            .await;
        self.app.jobs.complete_background(&bg.notification_id);
    }

    /// `recoverCodeModeJob` / `failJob` (2.4.6): no boot resumes a script here, so its saved run is discarded through
    /// the execute call's cancel and the job reported (`CodeModeJob.notice`): one still running as interrupted by the
    /// restart, a settled one with its result. Once the notice is in, a call still running is failed, so a second
    /// crash cannot report it again. Returns the call it settled.
    async fn recover_codemode(self: &Arc<Self>, bg: &Background, notices: &Notices) -> (Option<String>, Option<ResumedScript>) {
        let JobRecovery::Codemode { session_id, .. } = &bg.recovery else { return (None, None) };
        let session = self.app.sessions.get(session_id).ok();
        let found = session.as_ref().and_then(|_| self.code_mode_call_for_run(session_id, &bg.id));
        // A running job whose run a handoff saved resumes (S16); any other is reported.
        if bg.status == JobStatus::Running
            && let (Some(session), Some(call)) = (&session, found.as_ref())
            && let Resume::Resumed(execute, output) = self.resume_code_mode_call(session_id, call).await
        {
            let worker = crate::codemode_agents::is_worker_session(session);
            let call = call.clone();
            return (None, Some(ResumedScript { session_id: session_id.clone(), call, notification_id: Some(bg.notification_id.clone()), execute, output, worker }));
        }
        // A run left in this process can't be; the snapshot goes when its header names this run and session.
        crate::codemode_runs::cancel(&self.app.global.cache, &bg.id, session_id);
        let (description, text, metadata) = crate::codemode_job::notice(&bg.id, bg.status, bg.output.as_deref(), bg.error.as_deref());
        // A running job this boot cannot resume has no execution left to report it, so its interruption notice wakes
        // an idle non-worker like the job's own delivery would (2.4.6, #68382). A worker is never revived, and with
        // the flag off the notice stays admit-only like every restart notice of a background tool.
        let resume = bg.status == JobStatus::Running
            && session.as_ref().is_some_and(|session| !crate::codemode_agents::is_worker_session(session))
            && self.full_codemode_for(session_id).await;
        let notice = SubagentNotice {
            id: Some(bg.notification_id.clone()),
            session_id: session_id.clone(),
            text,
            description,
            metadata,
        };
        // Admitted outside any location, as upstream's boot sweep admits it.
        let delivered = match crate::bus::without_location_async(notices.synthetic(&self.app, notice, resume)).await {
            // A deleted owner is owed nothing: the row is acknowledged.
            Ok(_) | Err(Admission::NotFound(_)) => {
                self.app.jobs.complete_background(&bg.notification_id);
                true
            }
            // Another item owns the ID, or the admission failed: the row stays for the next boot.
            Err(error) => {
                tracing::warn!(notificationID = %bg.notification_id, sessionID = %session_id, error = %error, "failed to admit a recovered Code Mode notice");
                false
            }
        };
        // The call counts as settled either way, so the shell sweep stops the commands it started instead of sparing
        // them for a job that will never wait on them.
        let Some(call) = found else { return (None, None) };
        if delivered && call.running {
            self.fail_code_mode_call(session_id, &call);
        }
        (Some(call.call_id), None)
    }

    /// `resumeCodeModeCall` (2.4.6, S16): builds the session's execute tool the way a turn does and has it re-run the
    /// call's saved run. Flag off and an unavailable run are distinct: the first is a restart that doesn't resume Code
    /// Mode, the second a run that can't be (nothing saved, another build's, or no full Code Mode at the session).
    async fn resume_code_mode_call(self: &Arc<Self>, session_id: &str, call: &CodeModeCall) -> Resume {
        if !self.full_codemode_for(session_id).await {
            return Resume::FlagOff;
        }
        let Some(state) = crate::codemode_runs::read_saved(&self.app.global.cache, &call.run_id, session_id) else { return Resume::Unavailable };
        match self.resume_codemode(session_id, &call.message_id, &call.call_id, &call.run_id, state).await {
            Ok(Some((execute, output))) => Resume::Resumed(execute, output),
            Ok(None) => Resume::Unavailable,
            Err(error) => {
                tracing::debug!(sessionID = session_id, runID = %call.run_id, error = %error, "Code Mode run cannot resume from its session");
                Resume::Unavailable
            }
        }
    }

    /// `CodeModeJob.resume`: starts a resumed script as a background job under its run's ID and settles its call as
    /// still running (`backgrounded`) before its result can be delivered, so the session's continued turn sees it
    /// moved on rather than finding it still running and settling it interrupted.
    fn start_resumed(self: &Arc<Self>, script: ResumedScript, settled: bool) {
        let ResumedScript { session_id, call, notification_id, execute, output, worker } = script;
        let this = self.clone();
        let (run_id, session) = (call.run_id.clone(), session_id.clone());
        let started = move || {
            if !settled {
                this.settle_resumed_call(&session_id, &call);
            }
        };
        crate::codemode_job::resume(self.app.clone(), run_id, session, notification_id, output, execute, worker, started);
    }

    /// Settles a resumed script's running call as moved to the background job of its run.
    fn settle_resumed_call(&self, session_id: &str, call: &CodeModeCall) {
        if !call.running {
            return;
        }
        let mut metadata = oc_schema::Metadata::new();
        metadata.insert("jobID".into(), json!(call.run_id));
        let settled = crate::bus::without_location(|| {
            self.app.bus.commit_one(SessionEvent::ToolSuccess {
                session_id: session_id.to_string(),
                assistant_message_id: call.message_id.clone(),
                id: call.call_id.clone(),
                content: vec![oc_schema::ToolContent::Text { text: crate::codemode_job::backgrounded(&call.run_id) }],
                metadata: Some(metadata),
                executed: call.executed,
                native: None,
            })
        });
        if let Err(error) = settled {
            tracing::warn!(sessionID = %session_id, callID = %call.call_id, error = %error, "failed to settle a resumed Code Mode call");
        }
    }

    /// `codeModeCallForRun`: the execute call of a run, by the run its running part saved or the job its completed
    /// part moved to, including one a compaction has hidden.
    fn code_mode_call_for_run(&self, session_id: &str, run_id: &str) -> Option<CodeModeCall> {
        let messages = self.app.db.session_messages(session_id).ok()?;
        let assistants = messages.iter().filter_map(|(_, m)| match m {
            oc_schema::Message::Assistant(a) => Some(a.as_ref()),
            _ => None,
        });
        code_mode_calls(assistants).into_iter().find(|call| call.run_id == run_id)
    }

    /// `failCodeModeCall`: settles a running execute part whose run no boot will wait on again.
    fn fail_code_mode_call(&self, session_id: &str, call: &CodeModeCall) {
        // Published outside any location, as upstream's boot sweep publishes it.
        let failed = crate::bus::without_location(|| self.app.bus.commit_one(SessionEvent::ToolFailed {
            session_id: session_id.into(),
            assistant_message_id: call.message_id.clone(),
            id: call.call_id.clone(),
            error: SessionError::new("aborted", CODEMODE_INTERRUPTED),
            content: None,
            metadata: None,
            executed: call.executed,
            native: None,
        }));
        if let Err(error) = failed {
            tracing::warn!(sessionID = session_id, callID = %call.call_id, error = %error, "failed to settle an interrupted Code Mode call");
        }
    }

    /// Whether `full_codemode` is on at a session's location.
    async fn full_codemode_for(&self, session_id: &str) -> bool {
        let Ok(session) = self.app.sessions.get(session_id) else { return false };
        if session.location.workspace_id.is_some() {
            return false;
        }
        match self.location(&session.location.directory).await {
            Ok(location) => crate::runner::full_codemode(&location.entries),
            Err(_) => false,
        }
    }

    /// `recoverCodeModeCalls` (2.4.5, 2.4.6): a running execute call whose run has no job row (a foreground script, whose
    /// row is written only once it moves to the background) still names its run. With `full_codemode` on, a run a
    /// handoff saved resumes as a new background job with the run's ID (S16); any other is discarded, the session told
    /// and the call failed. With the flag off it is discarded silently, as a restart did before. A dead Code Mode
    /// worker's call is failed without a notice, which would wake it for a turn nobody waits on (`cleanupDeadWorker`,
    /// 2.4.6 #68401). Returns the calls it settled, and the scripts it resumes.
    async fn recover_code_mode_calls(
        self: &Arc<Self>,
        session_id: &str,
        notices: &Notices,
        pending: &HashSet<String>,
        dead: bool,
        resumed: &mut Vec<ResumedScript>,
    ) -> anyhow::Result<Vec<String>> {
        let Ok(session) = self.app.sessions.get(session_id) else {
            return Ok(Vec::new());
        };
        let messages = self.app.db.session_messages(session_id)?;
        let incomplete = messages.iter().filter_map(|(_, m)| match m {
            oc_schema::Message::Assistant(a) if a.time.completed.is_none() => Some(a.as_ref()),
            _ => None,
        });
        // A turn can run several execute calls at once; each running call is a script to report.
        let mut calls: indexmap::IndexMap<String, CodeModeCall> = indexmap::IndexMap::new();
        for call in code_mode_calls(incomplete).into_iter().filter(|c| c.running && !pending.contains(&c.run_id)) {
            calls.insert(call.run_id.clone(), call);
        }
        if calls.is_empty() {
            return Ok(Vec::new());
        }
        let full = self.full_codemode_for(session_id).await;
        let worker = crate::codemode_agents::is_worker_session(&session);
        let mut settled = Vec::new();
        for call in calls.into_values() {
            if self.app.jobs.get(&call.run_id).is_some_and(|j| j.status == JobStatus::Running) {
                continue;
            }
            if !dead && full && let Resume::Resumed(execute, output) = self.resume_code_mode_call(session_id, &call).await {
                resumed.push(ResumedScript { session_id: session_id.to_string(), call, notification_id: None, execute, output, worker });
                continue;
            }
            crate::codemode_runs::cancel(&self.app.global.cache, &call.run_id, session_id);
            if dead {
                self.fail_code_mode_call(session_id, &call);
                settled.push(call.call_id);
                continue;
            }
            if !full {
                continue;
            }
            // The notice ID is the run's own, so a later boot that still sees the part cannot admit a second one.
            let (description, text, metadata) = crate::codemode_job::notice(&call.run_id, JobStatus::Running, None, None);
            let notice = SubagentNotice {
                id: Some(crate::codemode_job::notice_id(&call.run_id)),
                session_id: session_id.to_string(),
                text,
                description,
                metadata,
            };
            // A worker's owner waits on its result, so its notice stays admit-only instead of waking a worker nobody
            // asked for (2.4.6).
            let delivered = match crate::bus::without_location_async(notices.synthetic(&self.app, notice, !worker)).await {
                Ok(()) | Err(Admission::NotFound(_)) | Err(Admission::PromptConflict(_)) => true,
                Err(error) => {
                    tracing::warn!(sessionID = session_id, runID = %call.run_id, error = %error, "failed to deliver a Code Mode interruption notice");
                    false
                }
            };
            // A failed notice leaves the running part for the next boot to retry.
            if delivered {
                self.fail_code_mode_call(session_id, &call);
                settled.push(call.call_id);
            }
        }
        Ok(settled)
    }

    /// `settleCodeModeShells` (2.4.5, `full_codemode` only): running commands a Code Mode script started record the
    /// execute call as `metadata.callID`. When that call will not resume (its part is no longer running, or this boot
    /// settled it), nobody waits on the command: it is stopped. A plain shell call records its own ID, which no
    /// execute part has, so it is left to shell recovery.
    async fn settle_code_mode_shells(
        &self,
        session_id: &str,
        settled: &HashSet<String>,
        protected: &HashSet<String>,
        dead: bool,
    ) -> anyhow::Result<()> {
        if !self.full_codemode_for(session_id).await || self.shell_of(session_id).await.is_none() {
            return Ok(());
        }
        let running: Vec<(String, String)> = self
            .shell
            .list()
            .into_iter()
            .filter(|info| info.metadata.get("sessionID").and_then(Value::as_str) == Some(session_id))
            // A persistent shell outlives its starting call (2.6.4, #71445); only a dead worker's cleanup stops it.
            .filter(|info| dead || info.metadata.get("persistent").and_then(Value::as_bool) != Some(true))
            .filter_map(|info| Some((info.id.clone(), info.metadata.get("callID")?.as_str()?.to_string())))
            .collect();
        if running.is_empty() {
            return Ok(());
        }
        let messages = self.app.db.session_messages(session_id)?;
        let calls: std::collections::HashMap<String, bool> = messages
            .iter()
            .filter_map(|(_, m)| match m {
                oc_schema::Message::Assistant(a) => Some(a),
                _ => None,
            })
            .flat_map(|a| {
                a.content.iter().filter_map(|part| match part {
                    AssistantContent::Tool { id, name, state, .. } if name == oc_codemode::execute_tool::NAME => {
                        Some((id.clone(), matches!(state, ToolState::Running { .. })))
                    }
                    _ => None,
                })
            })
            .collect();
        for (shell_id, call_id) in running {
            match calls.get(&call_id) {
                // No execute part: a plain shell call, or one whose part is gone.
                None => continue,
                // A script this boot resumes still waits on the commands its call started.
                Some(_) if protected.contains(&call_id) => continue,
                // A running part may still be waited on, unless this boot settled it.
                Some(true) if !settled.contains(&call_id) => continue,
                Some(_) => {
                    let _ = self.shell.stop(&shell_id, oc_schema::message::ShellStatus::Killed);
                }
            }
        }
        Ok(())
    }

    /// `deliverSubagentSafe`: replay a formatted report. A deleted parent acknowledges the row; a conflicting
    /// notification ID keeps it for the next boot; any other failure is logged and keeps it too.
    async fn deliver_subagent_safe(
        &self,
        notices: &Notices,
        resume: bool,
        bg_nid: &str,
        recovery: &JobRecovery,
        status: JobStatus,
        output: Option<String>,
        error: Option<String>,
    ) {
        let JobRecovery::Subagent { parent_session_id, child_session_id, outstanding, .. } = recovery else { return };
        // A report with a still-running list replays it only while `subagent_join` is off for the child (2.6.4).
        let join = outstanding.as_ref().is_some_and(|o| !o.is_empty()) && self.subagent_join_of(child_session_id).await;
        let Some(notice) = subagent_notice_with(status, output, error, Some(bg_nid.to_string()), recovery, join) else { return };
        match notices.synthetic(&self.app, notice, resume).await {
            Ok(()) => self.app.jobs.complete_background(bg_nid),
            Err(Admission::NotFound(_)) => self.app.jobs.complete_background(bg_nid),
            Err(Admission::PromptConflict(_)) => tracing::warn!(
                notificationID = bg_nid,
                parentSessionID = parent_session_id.as_str(),
                childSessionID = child_session_id.as_str(),
                "Failed to admit recovered subagent notification due to ID conflict"
            ),
            Err(e) => {
                if self.app.sessions.get(parent_session_id).is_err() {
                    self.app.jobs.complete_background(bg_nid);
                } else {
                    tracing::warn!(
                        notificationID = bg_nid,
                        parentSessionID = parent_session_id.as_str(),
                        childSessionID = child_session_id.as_str(),
                        error = %e,
                        "Unexpected failure delivering recovered subagent notification"
                    );
                }
            }
        }
    }

    /// `recoverSubagent`: replay a finished row, terminalize a child past its budget, or count its attempt and report
    /// it as resumable (it starts only after every suspended session counted its own).
    async fn recover_subagent(&self, bg: &Background, notices: &Notices, resume: bool, suspended_claims: &HashSet<String>) -> Recovered {
        let JobRecovery::Subagent { parent_session_id, child_session_id, .. } = &bg.recovery else { return Recovered::None };
        let parent_of_child: Option<Option<String>> = self
            .app
            .db
            .with(|c| c.query_row("SELECT parent_id FROM session_v2 WHERE id = ?", [child_session_id], |r| r.get(0)).optional())
            .ok()
            .flatten();
        let parent_exists = self.app.sessions.get(parent_session_id).is_ok();
        if parent_of_child.flatten().as_deref() != Some(parent_session_id.as_str()) || !parent_exists {
            self.app.jobs.complete_background(&bg.notification_id);
            return Recovered::None;
        }
        if bg.status != JobStatus::Running {
            // The outbox row already holds the formatted result; replay it without touching the child.
            self.deliver_subagent_safe(notices, resume, &bg.notification_id, &bg.recovery, bg.status, bg.output.clone(), bg.error.clone()).await;
            return Recovered::None;
        }
        if self.app.coordinator().is_active(child_session_id) {
            return Recovered::None;
        }
        // An unclaimed running row is a held child whose turn already settled and released its claim: it is
        // rehydrated as held below, but only while `subagent_join` is on for it, so flag-off restarts recover as before.
        if !suspended_claims.contains(child_session_id) && self.subagent_join_of(child_session_id).await {
            return Recovered::Held;
        }
        // An exhausted child is terminalized directly on the bus, outside the coordinator, so no report settles it.
        if !self.prepare_resume(child_session_id).await.unwrap_or(false) {
            self.deliver_subagent_safe(notices, resume, &bg.notification_id, &bg.recovery, JobStatus::Error, None, Some(RESUME_EXHAUSTED.into()))
                .await;
            return Recovered::None;
        }
        Recovered::Resume
    }

    /// `subagentJoinFor`: `subagent_join` at the session's location (off for a session that is gone).
    async fn subagent_join_of(&self, session_id: &str) -> bool {
        match self.app.sessions.get(session_id) {
            Ok(session) => self.subagent_join_for(&session, false).await,
            Err(_) => false,
        }
    }

    /// `resumeSuspendedSessions` (called at managed server boot). Returns how many sessions it resumed.
    ///
    /// Phase 1 abandons the subtrees nobody will drain again (children of a deleted parent) before recovery can touch
    /// them. Phases 2 and 3 recover jobs, Code Mode scripts, the dead Code Mode trees (Phase 1b abandons them once the
    /// resumed scripts have kept the `agent()` children they still wait on) and the claimed sessions; notices admitted
    /// meanwhile ring their doorbells, but their pokes wait. Phase 4, only once the earlier phases completed, gives
    /// every session still ringing without a claim its drain, after silencing doorbells whose work is already gone
    /// (2.6.7, #67630).
    pub async fn resume_suspended(self: &Arc<Self>) -> anyhow::Result<usize> {
        // Older binaries sharing the database still mark restarts with `wake_on_restart`: move their marks into
        // doorbells before recovering anything (2.6.7).
        crate::doorbell::transfer_wake_on_restart(&self.app.db)?;
        let coordinator = self.app.coordinator();
        let active: HashSet<String> = coordinator.active().into_iter().collect();
        let all_pending: Vec<Background> = self.app.jobs.pending_background().iter().filter_map(background).collect();
        // Cancelled unsettled subagent children stop for good: their claim and doorbell are abandoned below, so their
        // unsettled calls are neither recovered nor settled as live work first. A stale cancelled row is superseded
        // when a newer running row names the same child.
        let mut cancelled = HashSet::new();
        for (index, bg) in all_pending.iter().enumerate() {
            let (JobStatus::Cancelled, JobRecovery::Subagent { child_session_id, .. }, None) = (bg.status, &bg.recovery, &bg.error) else {
                continue;
            };
            if active.contains(child_session_id) {
                continue;
            }
            let superseded = all_pending[index + 1..].iter().any(|other| {
                other.status == JobStatus::Running
                    && matches!(&other.recovery, JobRecovery::Subagent { child_session_id: child, .. } if child == child_session_id)
            });
            if !superseded {
                cancelled.insert(child_session_id.clone());
            }
        }
        // Dead Code Mode workers (closed, or unclosed with no script left to drive them) and their descendants: their
        // jobs are dropped, the commands they left running stopped, their claims released, and orphaned workers
        // marked closed (2.4.5). Classified before recovering and cleaned only afterwards: recovery takes over the
        // scripts it can, and what it could not resume is what the dead-worker sweep settles.
        let mut dead = DeadWorkers::default();
        let mut pending = Vec::new();
        let mut dead_pending = Vec::new();
        for bg in all_pending {
            let (owner, child) = match &bg.recovery {
                JobRecovery::Subagent { parent_session_id, child_session_id, .. } => (parent_session_id.clone(), Some(child_session_id.clone())),
                other => (recovery_session(other).unwrap_or_default(), None),
            };
            let is_dead = dead.check(&self.app, &active, &owner) || child.is_some_and(|c| dead.check(&self.app, &active, &c));
            if is_dead { dead_pending.push(bg) } else { pending.push(bg) }
        }
        // Suspended sessions a dead worker owns: none of their calls can resume, so Code Mode recovery skips them and
        // the dead-worker sweep cleans them.
        let mut dead_sessions = indexmap::IndexMap::new();
        for id in self.list_suspended()? {
            if !active.contains(&id) && dead.check(&self.app, &active, &id) {
                if let Ok(Some(session)) = self.app.db.session_get(&id) {
                    dead_sessions.insert(id, session);
                }
            }
        }
        // Phase 1: abandon the subtrees under a deleted parent before recovery can touch them. Dead `agent()`
        // children wait for Code Mode recovery, where the kept ones are known.
        let keep: HashSet<String> = active.iter().cloned().chain(crate::codemode_agents::open_worker_ids()).collect();
        let abandoned: HashSet<String> =
            self.app.db.transaction(|c| Ok(crate::session::Sessions::abandon_subtrees(c, None, &keep)?))?.into_iter().collect();
        if !abandoned.is_empty() {
            self.drop_abandoned_rows(&mut pending, &mut dead_pending);
        }
        // Claimed sessions wait for recovery's accounting, including sessions that exhaust their budget. Dead workers
        // are left out: their calls are cleaned, never resumed. Running subagent children join once Code Mode adoption
        // and the dead-tree sweep have made their claims and job rows final.
        let suspended: HashSet<String> =
            self.list_suspended()?.into_iter().filter(|id| !active.contains(id) && !dead_sessions.contains_key(id)).collect();
        let notices = Notices { defer: Arc::new(AtomicBool::new(true)) };
        let mut sweep = Sweep {
            active,
            keep,
            pending,
            dead_pending,
            dead,
            dead_sessions,
            abandoned,
            suspended,
            cancelled,
            unaccounted: HashSet::new(),
        };
        let result = self.sweep(&mut sweep, &notices).await;
        // Phase 4: only after the earlier phases complete normally, every doorbell left ringing without a claim gets
        // its drain, after clearing stale doorbells whose work is already gone. A failed sweep leaves the doorbells
        // for the next boot.
        if result.is_ok() {
            notices.defer.store(false, Ordering::SeqCst);
            let ringing = self.app.db.with(|c| crate::doorbell::list_ringing(c, false)).unwrap_or_else(|error| {
                tracing::warn!(%error, "failed to list ringing doorbells");
                Vec::new()
            });
            for id in ringing.into_iter().filter(|id| !sweep.unaccounted.contains(id)) {
                self.poke_owner(&id);
            }
        }
        result
    }

    /// Phases 2 and 3 of the sweep.
    async fn sweep(self: &Arc<Self>, s: &mut Sweep, notices: &Notices) -> anyhow::Result<usize> {
        let coordinator = self.app.coordinator();
        let recoverable = |bg: &Background| !self.app.jobs.get(&bg.id).is_some_and(|j| j.status == JobStatus::Running);
        // Execute calls this boot settled, whose Code Mode commands are then stopped.
        let mut settled_calls: HashSet<String> = HashSet::new();
        // The scripts this boot resumes, started once the shell sweeps are done (S16).
        let mut scripts: Vec<ResumedScript> = Vec::new();
        let mut pending_ids: HashSet<String> = s.pending.iter().map(|b| b.id.clone()).collect();
        // Code Mode resume runs before the dead-worker and shell sweeps: a script this boot takes over still owns the
        // calls and commands it started, while one that cannot resume is reported and discarded here. Scripts are
        // collected, not started yet, so an `agent()` child is classified and cleaned up before a resumed script can
        // wait on it again.
        let jobs: Vec<&Background> = s.pending.iter().filter(|b| matches!(b.recovery, JobRecovery::Codemode { .. })).collect();
        for bg in jobs {
            self.recover_codemode_job(bg, &s.cancelled, notices, &mut settled_calls, &mut scripts).await;
        }
        // A foreground execute leaves no job row, so its running call is recovered from the run it saved.
        let suspended: Vec<String> = s.suspended.iter().cloned().collect();
        self.recover_code_mode_sessions(&suspended, &s.cancelled, notices, &pending_ids, &mut settled_calls, &mut scripts).await;

        // A durable `agent()` child has nobody else to run it: only the wait of the exact run that started it
        // reconnects to it. Such a child keeps its claim and marker so that wait can resume it, while an
        // `agent.start()` worker, and a child whose own run did not resume, stays dead. A kept child was classified
        // dead only because no surviving run was known to wait on it yet: it is recovered as an ordinary suspended
        // session, round by round, since a child's resumed script can keep `agent()` children of its own.
        let mut kept: HashSet<String> = HashSet::new();
        loop {
            let runs: std::collections::HashMap<String, String> =
                scripts.iter().map(|script| (script.call.run_id.clone(), script.session_id.clone())).collect();
            let kept_child = |session: &oc_schema::types::SessionInfo| kept_agent_child(session, &runs);
            let mut candidate: indexmap::IndexMap<String, oc_schema::types::SessionInfo> = s.dead_sessions.clone();
            for session in &s.dead.orphaned {
                candidate.entry(session.id.clone()).or_insert_with(|| session.clone());
            }
            // A descendant's own background jobs may be the only row naming it in the dead sweep.
            for bg in &s.dead_pending {
                let owner = job_owner(&bg.recovery);
                if candidate.contains_key(&owner) {
                    continue;
                }
                if let Ok(Some(session)) = self.app.db.session_get(&owner) {
                    candidate.insert(owner, session);
                }
            }
            // A durable `agent()` child never writes a job row for itself. A crash between its admission (or a report's
            // acknowledgement) and its claim leaves it ringing without a claim, so its doorbell is the only row naming it.
            for id in self.app.db.with(|c| crate::doorbell::list_ringing(c, true))? {
                if kept.contains(&id) || candidate.contains_key(&id) {
                    continue;
                }
                if let Ok(Some(session)) = self.app.db.session_get(&id) {
                    candidate.insert(id, session);
                }
            }
            let mut adopted: Vec<oc_schema::types::SessionInfo> = Vec::new();
            for session in candidate.values() {
                if kept.contains(&session.id) {
                    continue;
                }
                if kept_child(session) {
                    adopted.push(session.clone());
                    continue;
                }
                if crate::codemode_agents::session_marker(&session.id, session.metadata.as_ref()).is_some() {
                    continue;
                }
                // A non-marker subagent descendant under a kept `agent()` child belongs to that child's live tree, so
                // it is adopted too. The walk never crosses another Code Mode boundary: a dead worker or an unresumed
                // `agent()` child owns nothing live.
                let mut current = session.parent_id.clone();
                let mut seen = HashSet::new();
                while let Some(id) = current.take() {
                    if !seen.insert(id.clone()) {
                        break;
                    }
                    let Some(parent) = candidate.get(&id).cloned().or_else(|| self.app.db.session_get(&id).ok().flatten()) else { break };
                    if kept_child(&parent) {
                        adopted.push(session.clone());
                        break;
                    }
                    if crate::codemode_agents::session_marker(&parent.id, parent.metadata.as_ref()).is_some()
                        && !crate::codemode_agents::is_open_worker(&parent.id)
                    {
                        break;
                    }
                    current = parent.parent_id;
                }
            }
            if adopted.is_empty() {
                break;
            }
            let ids: Vec<String> = adopted.iter().map(|session| session.id.clone()).collect();
            for id in &ids {
                // No longer a dead worker: it resumes as a living session and the dead-worker sweep leaves it alone.
                kept.insert(id.clone());
                s.dead_sessions.shift_remove(id);
                s.dead.orphaned.retain(|session| &session.id != id);
                s.suspended.insert(id.clone());
            }
            self.recover_code_mode_sessions(&ids, &s.cancelled, notices, &pending_ids, &mut settled_calls, &mut scripts).await;
            let mut moved = Vec::new();
            let mut index = s.dead_pending.len();
            while index > 0 {
                index -= 1;
                let bg = &s.dead_pending[index];
                if !ids.contains(&job_owner(&bg.recovery)) {
                    continue;
                }
                if let JobRecovery::Subagent { child_session_id, .. } = &bg.recovery
                    && s.dead.check(&self.app, &s.active, child_session_id)
                    && !kept.contains(child_session_id)
                {
                    continue;
                }
                let bg = s.dead_pending.remove(index);
                pending_ids.insert(bg.id.clone());
                moved.push(bg.id.clone());
                s.pending.push(bg);
            }
            let jobs: Vec<&Background> =
                s.pending.iter().filter(|b| moved.contains(&b.id) && matches!(b.recovery, JobRecovery::Codemode { .. })).collect();
            for bg in jobs {
                self.recover_codemode_job(bg, &s.cancelled, notices, &mut settled_calls, &mut scripts).await;
            }
        }
        // Phase 1b: abandon the dead Code Mode subtrees now that resumed scripts have kept their living `agent()`
        // children. Kept children and active trees are left alone.
        let keep: HashSet<String> = s.keep.iter().cloned().chain(kept.iter().cloned()).collect();
        let marker = crate::codemode_agents::METADATA_KEY;
        s.abandoned.extend(self.app.db.transaction(|c| Ok(crate::session::Sessions::abandon_subtrees(c, Some(marker), &keep)?))?);
        // Every session whose Code Mode job this sweep classified, before the rows are filtered again.
        let mut codemode_sessions: Vec<String> = Vec::new();
        for bg in &s.pending {
            if let JobRecovery::Codemode { session_id, .. } = &bg.recovery
                && !codemode_sessions.contains(session_id)
            {
                codemode_sessions.push(session_id.clone());
            }
        }
        // Abandoning can delete a running job row a dead tree owns: the rows left are filtered again, and the claims
        // it cleared read again, before deriving the children's accounting.
        self.drop_abandoned_rows(&mut s.pending, &mut s.dead_pending);
        let suspended_claims: HashSet<String> = self.list_suspended()?.into_iter().collect();
        // Adoption and the dead-tree sweep have settled which subagent children this boot owns.
        let mut children: HashSet<String> = HashSet::new();
        for bg in &s.pending {
            let JobRecovery::Subagent { child_session_id, .. } = &bg.recovery else { continue };
            if bg.status != JobStatus::Running {
                continue;
            }
            // A held child (no claim, `subagent_join` on) is neither resumed nor suspended.
            if !suspended_claims.contains(child_session_id) && self.subagent_join_of(child_session_id).await {
                continue;
            }
            children.insert(child_session_id.clone());
        }
        // A cancel persisted before its child could release the claim (a crash in between) leaves the claim, and maybe
        // the doorbell, behind. Settlement writes an error to the outbox atomically with release, so such an older
        // report can coexist with a new claim. Only the cancelled child stops for good (2.6.7): its own children are
        // still owed.
        for bg in &s.pending {
            if let (JobStatus::Cancelled, JobRecovery::Subagent { child_session_id, .. }, None) = (bg.status, &bg.recovery, &bg.error)
                && !s.active.contains(child_session_id)
                && !children.contains(child_session_id)
            {
                self.app.db.with(|c| crate::doorbell::abandon(c, child_session_id))?;
                self.cleanup_dead_worker(notices, child_session_id).await;
                s.suspended.remove(child_session_id);
            }
        }
        scripts.retain(|script| !s.cancelled.contains(&script.session_id));
        for child in &children {
            if s.active.contains(child) || s.dead_sessions.contains_key(child) {
                continue;
            }
            s.suspended.insert(child.clone());
            if !suspended_claims.contains(child) {
                s.unaccounted.insert(child.clone());
            }
        }
        // Dead-worker cleanup now that recovery has taken over what it could. A dead worker is never told its script
        // was interrupted: the notice would wake it for a turn nobody waits on, so only its part is settled, which the
        // next boot cannot report again (2.4.6, #68401).
        for bg in std::mem::take(&mut s.dead_pending) {
            match &bg.recovery {
                // A settled report for an abandoned parent is still owed to that parent's inbox, quietly: its
                // admission records it without ringing or waking the parent (2.6.7).
                JobRecovery::Subagent { .. } if bg.status != JobStatus::Running => {
                    self.deliver_subagent_safe(notices, false, &bg.notification_id, &bg.recovery, bg.status, bg.output.clone(), bg.error.clone())
                        .await;
                    continue;
                }
                JobRecovery::Shell { shell_id, .. } if bg.status == JobStatus::Running => {
                    let _ = self.shell.stop(shell_id, oc_schema::message::ShellStatus::Killed);
                }
                // The worker's script job names the run its saved call left behind, even when the call's part was
                // already settled at shutdown.
                JobRecovery::Codemode { session_id, .. } => {
                    crate::codemode_runs::cancel(&self.app.global.cache, &bg.id, session_id);
                    if let Some(call) = self.code_mode_call_for_run(session_id, &bg.id).filter(|call| call.running) {
                        self.fail_code_mode_call(session_id, &call);
                    }
                }
                _ => {}
            }
            self.app.jobs.complete_background(&bg.notification_id);
        }
        // What remains in the dead maps is what no resumed script waits on. Only an orphaned worker gets the closed
        // marker: a non-worker descendant of a dead worker tree must not be stamped as one. Their claims and doorbells
        // were already cleared by the abandon.
        let mut cleaned: HashSet<String> = HashSet::new();
        let mut abandoned: Vec<String> = s.abandoned.iter().cloned().collect();
        abandoned.sort();
        for id in abandoned {
            self.cleanup_dead_worker(notices, &id).await;
            cleaned.insert(id);
        }
        let dead: Vec<String> = s.dead_sessions.keys().cloned().chain(s.dead.orphaned.iter().map(|session| session.id.clone())).collect();
        for id in dead {
            if cleaned.insert(id.clone()) {
                self.cleanup_dead_worker(notices, &id).await;
            }
        }
        for session in std::mem::take(&mut s.dead.orphaned) {
            let mut metadata = session.metadata.clone().unwrap_or_default();
            metadata.insert(
                crate::codemode_agents::METADATA_KEY.into(),
                json!({ "childID": session.id, "structured": false, "closed": true }),
            );
            let _ = self.app.sessions.set_metadata(&session.id, metadata);
        }
        // Shell, image and video jobs resume after the Code Mode sweep; recovered children start later still, so their
        // first resume cannot fail on an unsettled shell call of their own.
        let mut reattached = HashSet::new();
        for bg in s.pending.iter().filter(|b| !matches!(b.recovery, JobRecovery::Subagent { .. } | JobRecovery::Codemode { .. })) {
            if !recoverable(bg) {
                continue;
            }
            match &bg.recovery {
                JobRecovery::Shell { .. } => self.recover_shell_job(bg, notices, &mut reattached).await,
                JobRecovery::Image { .. } => self.recover_image(bg).await,
                JobRecovery::Video { .. } => self.recover_video(bg).await,
                _ => {}
            }
        }
        let suspended: Vec<String> = s.suspended.iter().cloned().collect();
        for session in &suspended {
            if let Err(error) = self.settle_backgrounded_calls(session, notices, &reattached).await {
                tracing::warn!(sessionID = %session, error = %error, "failed to settle backgrounded shell calls");
            }
        }
        // The Code Mode shell sweep sees each call's final status; a session that is not suspended can still own
        // the commands of a script job that ended.
        let protected: HashSet<String> = scripts.iter().map(|script| script.call.call_id.clone()).collect();
        for session in suspended.iter().chain(codemode_sessions.iter().filter(|s| !suspended.contains(s))) {
            if let Err(error) = self.settle_code_mode_shells(session, &settled_calls, &protected, false).await {
                tracing::warn!(sessionID = %session, error = %error, "failed to settle orphaned Code Mode shells");
            }
        }
        // Resumed scripts start after the shell sweeps and before subagents and direct resumes, deepest children first
        // (recovery appends a kept child's script after its parent's), so a kept child's call is settled before its
        // parent's wait resumes that child. Under `subagent_join` a resumed script's waits read the surviving subagent
        // jobs, so its job starts only once those are restored and rehydrated (2.6.4, #71470); its call is settled
        // here all the same. Started when dropped, so a sweep that fails part way still runs the scripts whose calls
        // it settled.
        struct StartLater(Arc<Engine>, Vec<ResumedScript>);
        impl Drop for StartLater {
            fn drop(&mut self) {
                for script in std::mem::take(&mut self.1).into_iter().rev() {
                    self.0.start_resumed(script, true);
                }
            }
        }
        let mut join_scripts = StartLater(self.clone(), Vec::new());
        let mut normal = Vec::new();
        for script in scripts {
            if self.subagent_join_of(&script.session_id).await {
                self.settle_resumed_call(&script.session_id, &script.call);
                join_scripts.1.push(script);
            } else {
                normal.push(script);
            }
        }
        for script in normal.into_iter().rev() {
            self.start_resumed(script, false);
        }
        let mut resumable = Vec::new();
        let mut held = Vec::new();
        for bg in s.pending.iter().filter(|b| matches!(b.recovery, JobRecovery::Subagent { .. })) {
            let JobRecovery::Subagent { parent_session_id, child_session_id, .. } = &bg.recovery else { continue };
            if !recoverable(bg) {
                s.unaccounted.remove(child_session_id);
                continue;
            }
            // A report for an abandoned parent is delivered quietly.
            let resume = !s.abandoned.contains(parent_session_id);
            match self.recover_subagent(bg, notices, resume, &suspended_claims).await {
                Recovered::Resume => resumable.push(bg),
                Recovered::Held => held.push(bg),
                Recovered::None => {
                    s.unaccounted.remove(child_session_id);
                }
            }
        }
        // A directly driven child can also settle and wake its parent. Count every claimed execution before starting
        // any of them, leaving running jobs to their subagent job.
        let resumed: HashSet<String> = coordinator.active().into_iter().collect();
        let mut direct = Vec::new();
        for id in self.list_suspended()? {
            if resumed.contains(&id) || children.contains(&id) {
                continue;
            }
            // A Code Mode child is never resumed here. An `agent.start()` worker has nobody awaiting it after a
            // restart, and a durable `agent()` child is resumed by the wait of the script whose run this boot took
            // over, which needs the child's claim and marker: only a child without a resumed script is abandoned
            // (every other worker already was).
            if let Ok(session) = self.app.sessions.get(&id)
                && crate::codemode_agents::session_marker(&session.id, session.metadata.as_ref()).is_some()
                && !crate::codemode_agents::is_open_worker(&session.id)
            {
                if !kept.contains(&id) {
                    self.app.db.with(|c| crate::doorbell::abandon(c, &id))?;
                }
                continue;
            }
            if self.prepare_resume(&id).await? {
                direct.push(id);
            }
        }
        let count = direct.len() + resumable.len();
        for id in direct {
            let c = coordinator.clone();
            // It continues the turn the restart interrupted: queued prompts wait for that turn to end (#67880). The
            // session stays claimed, so the last phase's doorbell sweep leaves it to this resume.
            tokio::spawn(async move {
                c.run_continued(&id).await;
            });
        }
        // Start children only now: their reports wake parents, whose restart budget must already be charged.
        for bg in resumable {
            crate::job::start_subagent(&self.app, bg.recovery.clone(), Some(bg.notification_id.clone()), true);
            if let JobRecovery::Subagent { child_session_id, .. } = &bg.recovery {
                s.unaccounted.remove(child_session_id);
            }
        }
        // Unclaimed running rows come back as held jobs with their notification IDs (2.6.4, #71464). Their turns
        // already settled: once every tool is recovered, each rings and is poked if prompts of its own wait, reports if
        // nothing blocks it anymore, or stays held.
        for bg in &held {
            let JobRecovery::Subagent { child_session_id, after_seq, .. } = &bg.recovery else { continue };
            if self.app.jobs.get(&bg.id).is_some_and(|job| job.status == JobStatus::Running) {
                continue;
            }
            self.app.subagent_report.restore_held(child_session_id, *after_seq);
            crate::job::rehydrate_subagent(&self.app, bg.recovery.clone(), bg.notification_id.clone());
        }
        drop(join_scripts);
        // Pokes wait for the last phase; a recheck that waits for its session to go idle pokes once that phase began.
        let defer = notices.defer.clone();
        let options = crate::subagent_report::Recheck { restart: true, poke: Some(Arc::new(move || !defer.load(Ordering::SeqCst))) };
        for bg in &held {
            if let JobRecovery::Subagent { child_session_id, .. } = &bg.recovery {
                self.app.subagent_report.recheck(child_session_id.clone(), options.clone()).await;
            }
        }
        Ok(count)
    }

    /// Code Mode recovery of one script job (`recoverCodeModeJobs`): a cancelled subagent child's run is discarded and
    /// its running call failed; a job this process already runs keeps its watcher; any other is resumed or reported.
    async fn recover_codemode_job(
        self: &Arc<Self>,
        bg: &Background,
        cancelled: &HashSet<String>,
        notices: &Notices,
        settled_calls: &mut HashSet<String>,
        scripts: &mut Vec<ResumedScript>,
    ) {
        let JobRecovery::Codemode { session_id, .. } = &bg.recovery else { return };
        if cancelled.contains(session_id) {
            crate::codemode_runs::cancel(&self.app.global.cache, &bg.id, session_id);
            if let Some(call) = self.code_mode_call_for_run(session_id, &bg.id).filter(|call| call.running) {
                self.fail_code_mode_call(session_id, &call);
            }
            self.app.jobs.complete_background(&bg.notification_id);
            return;
        }
        if self.app.jobs.get(&bg.id).is_some_and(|j| j.status == JobStatus::Running) {
            return;
        }
        let (settled, resumed) = self.recover_codemode(bg, notices).await;
        settled_calls.extend(settled);
        scripts.extend(resumed);
    }

    /// `recoverCodeModeSession`: the running execute calls of sessions that are not cancelled subagent children.
    async fn recover_code_mode_sessions(
        self: &Arc<Self>,
        sessions: &[String],
        cancelled: &HashSet<String>,
        notices: &Notices,
        pending_ids: &HashSet<String>,
        settled_calls: &mut HashSet<String>,
        scripts: &mut Vec<ResumedScript>,
    ) {
        for session in sessions.iter().filter(|session| !cancelled.contains(*session)) {
            match self.recover_code_mode_calls(session, notices, pending_ids, false, scripts).await {
                Ok(calls) => settled_calls.extend(calls),
                Err(error) => tracing::warn!(sessionID = %session, error = %error, "failed to recover Code Mode calls"),
            }
        }
    }

    /// `cleanupDeadWorker`: ends the work a dead session left, its saved execute runs (discarded, their parts failed
    /// without a notice, so the session stays asleep), its running shell calls and its Code Mode shells.
    async fn cleanup_dead_worker(self: &Arc<Self>, notices: &Notices, session_id: &str) {
        if let Err(error) = self.recover_code_mode_calls(session_id, notices, &HashSet::new(), true, &mut Vec::new()).await {
            tracing::warn!(sessionID = %session_id, error = %error, "failed to discard a dead session's Code Mode calls");
        }
        let calls: Vec<(String, String)> = self
            .app
            .db
            .session_messages(session_id)
            .unwrap_or_default()
            .iter()
            .filter_map(|(_, m)| match m {
                oc_schema::Message::Assistant(a) if a.time.completed.is_none() => Some(a),
                _ => None,
            })
            .flat_map(|a| {
                a.content.iter().filter_map(|part| match part {
                    AssistantContent::Tool { id, name, state: ToolState::Running { .. }, .. } if name == "shell" => Some((a.id.clone(), id.clone())),
                    _ => None,
                })
            })
            .collect();
        if !calls.is_empty() && self.shell_of(session_id).await.is_some() {
            for (assistant, call) in calls {
                let tool_call = oc_tools::shell::daemon::ToolCall { session_id: session_id.into(), assistant_message_id: assistant, call_id: call };
                if let Some(info) = self.shell.by_tool_call(&tool_call) {
                    let _ = self.shell.stop(&info.id, oc_schema::message::ShellStatus::Killed);
                }
            }
        }
        if let Err(error) = self.settle_code_mode_shells(session_id, &HashSet::new(), &HashSet::new(), true).await {
            tracing::warn!(sessionID = %session_id, error = %error, "failed to stop a dead session's Code Mode shells");
        }
    }

    /// Drops the pending rows an abandon deleted: a running row gone from the table moves to the dead sweep.
    fn drop_abandoned_rows(&self, pending: &mut Vec<Background>, dead_pending: &mut Vec<Background>) {
        let remaining: HashSet<String> =
            self.app.jobs.pending_background().iter().filter_map(background).map(|bg| bg.notification_id).collect();
        for bg in std::mem::take(pending) {
            if remaining.contains(&bg.notification_id) {
                pending.push(bg);
            } else if bg.status == JobStatus::Running {
                dead_pending.push(bg);
            }
        }
    }

    /// Pokes a session that still exists and has no staged revert, after clearing a stale doorbell whose work is
    /// already gone (`silenceIdle`, then `poke`).
    fn poke_owner(&self, id: &str) {
        if !self.app.sessions.pokeable(id) {
            return;
        }
        let silenced = crate::doorbell::silence_idle(&self.app.db, id).unwrap_or_else(|error| {
            tracing::warn!(sessionID = id, %error, "failed to silence an idle doorbell");
            false
        });
        if !silenced {
            self.app.coordinator().poke(id);
        }
    }
}

/// `isDeadWorkerTree`: whether a session is, or sits under, a closed Code Mode worker or one no live script drives.
/// Unclosed ones found that way are collected to be marked closed.
#[derive(Default)]
struct DeadWorkers {
    cache: std::collections::HashMap<String, bool>,
    orphaned: Vec<oc_schema::types::SessionInfo>,
}

impl DeadWorkers {
    fn check(&mut self, app: &crate::app::App, active: &HashSet<String>, id: &str) -> bool {
        let mut path = Vec::new();
        let mut seen = HashSet::new();
        let mut current = Some(id.to_string());
        let mut dead = false;
        while let Some(id) = current.take() {
            if let Some(cached) = self.cache.get(&id) {
                dead = *cached;
                break;
            }
            if !seen.insert(id.clone()) {
                break;
            }
            path.push(id.clone());
            let Ok(Some(session)) = app.db.session_get(&id) else { break };
            if let Some(marker) = crate::codemode_agents::session_marker(&session.id, session.metadata.as_ref()) {
                if marker.closed == Some(true) {
                    dead = true;
                    break;
                }
                if !active.contains(&session.id) && !crate::codemode_agents::is_open_worker(&session.id) {
                    if !self.orphaned.iter().any(|s| s.id == session.id) {
                        self.orphaned.push(session);
                    }
                    dead = true;
                    break;
                }
            }
            current = session.parent_id;
        }
        for id in path {
            self.cache.insert(id, dead);
        }
        dead
    }
}

/// The session a non-subagent job belongs to.
fn recovery_session(recovery: &JobRecovery) -> Option<String> {
    serde_json::to_value(recovery).ok()?.get("sessionID")?.as_str().map(String::from)
}

/// Restart notices (`SessionSynthetic.make(store, inbox, deferredPoke)`): one with `resume` rings its session's
/// doorbell as it is admitted, and pokes it only once the sweep's last phase began; until then the pokes wait, so a
/// tool finishing mid-sweep cannot start its owner before its resume was counted (2.6.7).
#[derive(Clone)]
struct Notices {
    /// Pokes wait while set; cleared only when the sweep completed.
    defer: Arc<AtomicBool>,
}

/// The sweep's state between its phases.
struct Sweep {
    active: HashSet<String>,
    /// Active sessions and the workers this process holds open: their subtrees are never abandoned.
    keep: HashSet<String>,
    pending: Vec<Background>,
    dead_pending: Vec<Background>,
    dead: DeadWorkers,
    /// Suspended sessions a dead worker tree owns.
    dead_sessions: indexmap::IndexMap<String, oc_schema::types::SessionInfo>,
    /// Sessions the abandons cleared.
    abandoned: HashSet<String>,
    /// Claimed sessions (and running children) waiting for recovery's accounting.
    suspended: HashSet<String>,
    /// Cancelled subagent children, stopped for good.
    cancelled: HashSet<String>,
    /// Running children without a claim that no recovery accounted for yet: the last phase leaves their doorbells.
    unaccounted: HashSet<String>,
}

/// The session a job belongs to: a subagent row's parent, any other job's session.
fn job_owner(recovery: &JobRecovery) -> String {
    match recovery {
        JobRecovery::Subagent { parent_session_id, .. } => parent_session_id.clone(),
        other => recovery_session(other).unwrap_or_default(),
    }
}

/// `keptAgentChild`: a durable `agent()` child whose own run this boot resumed in its parent.
fn kept_agent_child(session: &oc_schema::types::SessionInfo, runs: &std::collections::HashMap<String, String>) -> bool {
    let Some(marker) = crate::codemode_agents::session_marker(&session.id, session.metadata.as_ref()) else { return false };
    marker.kind.as_deref() == Some("agent")
        && marker.closed != Some(true)
        && marker.run_id.as_ref().zip(session.parent_id.as_ref()).is_some_and(|(run, parent)| runs.get(run) == Some(parent))
}

/// `recoverSubagent`'s answer.
enum Recovered {
    Resume,
    Held,
    None,
}

impl Notices {
    /// Admits a notice; with `resume`, its admission rings the session's doorbell, and the session is poked at once
    /// when pokes no longer wait (never a reverted one). A notice that asks for no wake stays in the inbox: a
    /// torn-down or worker session is not revived.
    async fn synthetic(&self, app: &crate::app::App, notice: SubagentNotice, resume: bool) -> Result<(), Admission> {
        let session = notice.session_id.clone();
        app.sessions.synthetic(&session, notice.id, notice.text, Some(notice.description), Some(notice.metadata), None, resume).await?;
        if resume
            && !self.defer.load(Ordering::SeqCst)
            && app.sessions.pokeable(&session)
            && let Some(coordinator) = app.coordinator.get()
        {
            coordinator.poke(&session);
        }
        Ok(())
    }
}
