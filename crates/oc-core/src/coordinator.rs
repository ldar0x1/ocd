//! Per-session busy-period coordinator (`core/src/session/run-coordinator.ts`, 2.6.7).
//! Effect fiber interruption is modelled with a `CancellationToken` passed to `drain`.
//!
//! One execution is a busy period for one key: one task that drains from the first wake until the key would stay
//! idle. The [`Doorbell`] records work that needs a drain; the loop takes it after each drain, and settlement checks
//! it again, so work recorded at any point either joins this busy period or starts the next one. `recheck` marks a
//! poke that arrived while settlement was reading the doorbell, and `interrupt_epoch` an interrupt that silenced it
//! meanwhile: either makes settlement read again.
//!
//! ```text
//!              poke (rung) | run
//!      idle ──────────────────────▶ execution (one task)
//!                                     drain ⟲ doorbell taken after a drain
//!                                     │ exit (settled hook runs)
//!      doorbell quiet ◀───────────────┴───────▶ doorbell rings
//!      idle, waiters get exit                  successor execution,
//!                                              waiters get this exit
//! ```
//!
//! Lock order: the database connection, then the execution map, then an execution. Nothing here touches the
//! database while it holds the map or an execution.

use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use async_trait::async_trait;
use futures::FutureExt;
use indexmap::IndexMap;
use parking_lot::Mutex;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub enum Exit {
    Success,
    Failure(Arc<anyhow::Error>),
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    User,
    Shutdown,
    Inactivity,
}

#[derive(Debug)]
pub enum DrainError {
    Interrupted,
    Failed(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for DrainError {
    fn from(e: E) -> Self {
        DrainError::Failed(e.into())
    }
}

/// Whether the execution a hook runs for is still live: false once an interrupt stopped it (the doorbell then belongs
/// to whoever stopped it). Read it inside the transaction that takes the doorbell.
pub type Live = Arc<dyn Fn() -> bool + Send + Sync>;

/// Where a key's owed drains are recorded (`Doorbell`).
pub trait Doorbell: Send + Sync + 'static {
    fn ring(&self, key: &str);
    fn peek(&self, key: &str) -> bool;
    /// Clears the doorbell for the next drain of a busy period. `live` must be read atomically with the clear: once
    /// it is false the execution is stopping, and the doorbell belongs to whoever stopped it.
    fn take(&self, key: &str, live: &dyn Fn() -> bool) -> bool;
}

/// The in-memory doorbell, for callers without durable state.
#[derive(Default)]
pub struct MemoryDoorbell(Mutex<HashSet<String>>);

impl Doorbell for MemoryDoorbell {
    fn ring(&self, key: &str) {
        self.0.lock().insert(key.to_string());
    }
    fn peek(&self, key: &str) -> bool {
        self.0.lock().contains(key)
    }
    fn take(&self, key: &str, live: &dyn Fn() -> bool) -> bool {
        if !live() {
            return false;
        }
        self.0.lock().remove(key)
    }
}

/// What the started hook decided (`Started`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Started {
    /// It took the doorbell itself.
    Took,
    /// The doorbell went quiet before the execution could take it: the busy period ends without draining or settling.
    Silenced,
    /// Let the coordinator take the doorbell (an unforced start) or just run (a forced one).
    Unhandled,
}

#[async_trait]
pub trait Driver: Send + Sync + 'static {
    /// Runs once when a process-local busy period begins, before its first drain. An unforced start must take the
    /// doorbell: [`Started::Took`], or [`Started::Silenced`] when it no longer rings. Once `live` is false an interrupt
    /// overtook the start, and the doorbell belongs to it: take nothing. `continued`: the first drain picks up a turn
    /// a restart interrupted (#67880).
    async fn started(&self, _key: &str, _force: bool, _live: Live, _continued: bool) -> Started {
        Started::Unhandled
    }
    async fn drain(&self, key: &str, force: bool, continued: bool, cancel: CancellationToken) -> Result<(), DrainError>;
    /// Runs for every exit of an execution that drained, including interruption, after the final drain and before the
    /// execution settles (waiters resolve after it completes).
    async fn settled(&self, key: &str, exit: &Exit, reason: Option<Reason>);
    /// `silenceIdle`: silences the doorbell when nothing is left for it to drain, atomically with that check, and
    /// returns whether it did. Settlement asks after a failed execution before starting a successor.
    fn silence_idle(&self, _key: &str) -> bool {
        false
    }
}

struct Execution {
    done: watch::Sender<Option<Exit>>,
    cancel: CancellationToken,
    stopping: bool,
    /// A stop silenced the doorbell before the start could take it: joiners run again once this settles.
    silenced: bool,
    /// `owner !== undefined`: the task has not finished its drains yet.
    owner_alive: bool,
    reason: Option<Reason>,
    recheck: bool,
    interrupt_epoch: u64,
}

type Exec = Arc<Mutex<Execution>>;

#[derive(Clone)]
pub struct Coordinator {
    inner: Arc<Inner>,
}

struct Inner {
    driver: Arc<dyn Driver>,
    doorbell: Arc<dyn Doorbell>,
    /// The default doorbell, which `interrupt` silences itself; a durable one is silenced by the caller.
    memory: Option<Arc<MemoryDoorbell>>,
    executions: Mutex<IndexMap<String, Exec>>,
}

impl Coordinator {
    /// A coordinator with the in-memory doorbell.
    pub fn new(driver: Arc<dyn Driver>) -> Self {
        let memory = Arc::new(MemoryDoorbell::default());
        Self::build(driver, memory.clone(), Some(memory))
    }

    /// A coordinator recording owed drains in `doorbell` (the session's SQLite doorbell).
    pub fn with_doorbell(driver: Arc<dyn Driver>, doorbell: Arc<dyn Doorbell>) -> Self {
        Self::build(driver, doorbell, None)
    }

    fn build(driver: Arc<dyn Driver>, doorbell: Arc<dyn Doorbell>, memory: Option<Arc<MemoryDoorbell>>) -> Self {
        Coordinator { inner: Arc::new(Inner { driver, doorbell, memory, executions: Mutex::new(IndexMap::new()) }) }
    }

    pub fn active(&self) -> Vec<String> {
        self.inner.executions.lock().keys().cloned().collect()
    }

    /// Keys genuinely draining: owned and not stopping. Settlement windows are excluded.
    pub fn draining(&self) -> Vec<String> {
        self.inner
            .executions
            .lock()
            .iter()
            .filter(|(_, e)| {
                let e = e.lock();
                e.owner_alive && !e.stopping
            })
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// `activeNonStopping`: keys not being stopped, settlement windows included until their settled hook is done.
    pub fn active_non_stopping(&self) -> Vec<String> {
        self.inner.executions.lock().iter().filter(|(_, e)| !e.lock().stopping).map(|(k, _)| k.clone()).collect()
    }

    pub fn is_active(&self, key: &str) -> bool {
        self.inner.executions.lock().contains_key(key)
    }

    /// Why the key's execution is being stopped, once [`Coordinator::interrupt`] stopped it; `None` while it runs, for
    /// teardown, and once it settled (`interruption`, 2.3.0). The step reads it to let tools stop on their own.
    pub fn interruption(&self, key: &str) -> Option<Reason> {
        let exec = self.inner.executions.lock().get(key).cloned()?;
        let reason = exec.lock().reason;
        reason
    }

    fn new_execution() -> Exec {
        let (tx, _) = watch::channel(None);
        Arc::new(Mutex::new(Execution {
            done: tx,
            cancel: CancellationToken::new(),
            stopping: false,
            silenced: false,
            owner_alive: true,
            reason: None,
            recheck: false,
            interrupt_epoch: 0,
        }))
    }

    /// Registers a new execution for `key` in `map` (the caller holds its lock) and starts its task.
    fn start_locked(&self, map: &mut IndexMap<String, Exec>, key: &str, force: bool, continued: bool) -> Exec {
        let exec = Self::new_execution();
        map.insert(key.to_string(), exec.clone());
        let this = self.clone();
        let key = key.to_string();
        let e = exec.clone();
        tokio::spawn(async move {
            // The leading yield lets the caller see the execution registered before it can settle. Drains start one
            // tick after wake; callers observe progress through events or run.
            tokio::task::yield_now().await;
            let driver = this.inner.driver.clone();
            let live: Live = {
                let e = e.clone();
                Arc::new(move || !e.lock().stopping)
            };
            // An interrupt that lands before the first drain still waits for the started hook, so the settled hook
            // always sees the busy period it terminates.
            let began = match driver.started(&key, force, live.clone(), continued).await {
                Started::Silenced => false,
                Started::Took => true,
                Started::Unhandled => force || this.inner.doorbell.take(&key, &*live),
            };
            if !began {
                // Silenced by an interrupt: let it land so waiters see the interrupt exit. Otherwise a stop silenced
                // the doorbell, so joiners re-enter run after this execution settles.
                let exit = {
                    let mut g = e.lock();
                    if g.stopping {
                        Exit::Interrupted
                    } else {
                        g.silenced = true;
                        Exit::Success
                    }
                };
                this.settle(&key, &e, exit);
                return;
            }
            let cancel = e.lock().cancel.clone();
            let mut force = force;
            let mut continued = continued;
            let exit = loop {
                let result = if cancel.is_cancelled() {
                    Err(DrainError::Interrupted)
                } else {
                    // A panic is a defect of this execution (upstream: a drain fiber that dies settles as a failed
                    // execution); without this the task would unwind past `settled`, leaving the session active
                    // forever with no terminal event.
                    match AssertUnwindSafe(driver.drain(&key, force, continued, cancel.clone())).catch_unwind().await {
                        Ok(result) => result,
                        Err(payload) => {
                            let message = crate::step::panic_message(payload);
                            tracing::error!(sessionID = %key, panic = %message, "session drain panicked");
                            Err(DrainError::Failed(anyhow::anyhow!(message)))
                        }
                    }
                };
                match result {
                    Ok(()) => {
                        if e.lock().stopping {
                            break Exit::Interrupted;
                        }
                        let next = this.inner.doorbell.take(&key, &*live);
                        // A doorbell taken just before a stop belongs to the stopped intent.
                        if e.lock().stopping {
                            break Exit::Interrupted;
                        }
                        if !next {
                            break Exit::Success;
                        }
                        force = false;
                        continued = false;
                    }
                    Err(DrainError::Interrupted) => break Exit::Interrupted,
                    Err(DrainError::Failed(err)) => {
                        break if cancel.is_cancelled() { Exit::Interrupted } else { Exit::Failure(Arc::new(err)) };
                    }
                }
                // Yield between drains, so drains that complete at once cannot starve the runtime.
                tokio::task::yield_now().await;
            };
            let reason = {
                let mut g = e.lock();
                g.owner_alive = false;
                g.reason
            };
            driver.settled(&key, &exit, reason).await;
            this.settle(&key, &e, exit);
        });
        exec
    }

    /// Rereads the doorbell for settlement until no poke or interrupt raced the read (`check`).
    fn check(&self, key: &str, exec: &Exec, failed: bool) -> bool {
        loop {
            let epoch = {
                let mut g = exec.lock();
                g.recheck = false;
                g.interrupt_epoch
            };
            let next = self.inner.doorbell.peek(key);
            {
                let g = exec.lock();
                if g.interrupt_epoch != epoch || (!next && g.recheck) {
                    continue;
                }
            }
            // A failed or defective drain may already have taken the work its doorbell rang for: with nothing left to
            // drain, a successor would only publish an empty turn over the failure.
            if !next || !failed || !self.inner.driver.silence_idle(key) {
                return next;
            }
        }
    }

    /// A doorbell that survives the execution loop (rung after the loop decided to end, or during failure or
    /// interruption cleanup) starts a fresh execution for the remaining work. Teardown leaves the doorbell to the next
    /// process.
    fn settle(&self, key: &str, exec: &Exec, exit: Exit) {
        let (teardown, failed) = {
            let mut g = exec.lock();
            g.owner_alive = false;
            (matches!(exit, Exit::Interrupted) && !g.stopping, matches!(exit, Exit::Failure(_)))
        };
        loop {
            let next = !teardown && self.check(key, exec, failed);
            // Decide and update the map under its lock, so a poke cannot slip between deciding there is no successor
            // and removing the execution.
            let mut map = self.inner.executions.lock();
            if !teardown && exec.lock().recheck {
                continue;
            }
            if next {
                self.start_locked(&mut map, key, false, false);
            } else if map.get(key).is_some_and(|x| Arc::ptr_eq(x, exec)) {
                map.shift_remove(key);
            }
            drop(map);
            let _ = exec.lock().done.send_replace(Some(exit));
            return;
        }
    }

    async fn wait(exec: &Exec) -> Exit {
        let mut rx = exec.lock().done.subscribe();
        loop {
            if let Some(exit) = rx.borrow().clone() {
                return exit;
            }
            if rx.changed().await.is_err() {
                return Exit::Interrupted;
            }
        }
    }

    /// `run`: start while idle, or join the active execution.
    pub async fn run(&self, key: &str) -> Exit {
        self.run_with(key, false).await
    }

    /// `run(key, {continued: true})`: like [`Coordinator::run`], but an execution it starts enters inside the turn a
    /// restart interrupted instead of at fresh work, so prompts queued meanwhile wait for that turn to end.
    pub async fn run_continued(&self, key: &str) -> Exit {
        self.run_with(key, true).await
    }

    async fn run_with(&self, key: &str, continued: bool) -> Exit {
        loop {
            let existing = {
                let mut map = self.inner.executions.lock();
                match map.get(key).cloned() {
                    Some(exec) => Ok(exec),
                    None => Err(self.start_locked(&mut map, key, true, continued)),
                }
            };
            let exec = match existing {
                Ok(exec) => exec,
                Err(started) => return Self::wait(&started).await,
            };
            // A stopping execution refuses joiners, and so does one whose drains already ended (2.4.6, #68568): its
            // settled hook has decided and reported its outcome without this caller's work. Wait it out, then run
            // fresh, joining the successor a late doorbell starts. One a stop silenced before it drained ran nothing.
            let refuses = {
                let g = exec.lock();
                g.stopping || !g.owner_alive
            };
            let exit = Self::wait(&exec).await;
            if refuses || exec.lock().silenced {
                continue;
            }
            return exit;
        }
    }

    /// Waits for the key's execution in progress, if any, and says how it ended; starts nothing (a Code Mode
    /// `agent()` wait joining its child's background-woken turn under `subagent_join`).
    pub async fn join(&self, key: &str) -> Option<Exit> {
        let exec = self.inner.executions.lock().get(key).cloned()?;
        Some(Self::wait(&exec).await)
    }

    /// `wake`: rings the doorbell, then pokes the key. Callers whose admission already rang the doorbell in its own
    /// transaction poke instead, so a stop that raced the admission stays silent.
    pub fn wake(&self, key: &str) {
        self.inner.doorbell.ring(key);
        self.poke(key);
    }

    /// `poke`: checks the doorbell without ringing it. An idle key whose doorbell rings starts an execution; an
    /// active one checks again before it settles.
    pub fn poke(&self, key: &str) {
        if let Some(exec) = self.inner.executions.lock().get(key) {
            exec.lock().recheck = true;
            return;
        }
        let ringing = self.inner.doorbell.peek(key);
        let mut map = self.inner.executions.lock();
        match map.get(key) {
            Some(exec) => exec.lock().recheck = true,
            None if ringing => {
                self.start_locked(&mut map, key, false, false);
            }
            None => {}
        }
    }

    /// `interrupt`: stops the active execution. Idle or already stopping keys are not interrupted again, though the
    /// in-memory doorbell is still silenced. Returns once the interruption is accepted, not when cleanup settles (see
    /// [`Coordinator::await_idle`]); whether an active execution was interrupted. Callers silence a durable doorbell
    /// themselves, atomically with this call.
    pub fn interrupt(&self, key: &str, reason: Option<Reason>) -> bool {
        // Wakes recorded so far belong to the interrupted intent, even when idle or already stopping. Wakes arriving
        // during cleanup are new admissions and restart normally at settle.
        if let Some(memory) = &self.inner.memory {
            memory.0.lock().remove(key);
        }
        let Some(exec) = self.inner.executions.lock().get(key).cloned() else { return false };
        let mut g = exec.lock();
        // Makes a settlement reading the doorbell read it again after this silencing.
        g.interrupt_epoch += 1;
        // Already stopping, or the settlement window: the task's drains are over but the settled hook has not
        // finished. The terminal outcome is already decided, so no reason attaches.
        if g.stopping || !g.owner_alive {
            return false;
        }
        g.stopping = true;
        g.reason = reason;
        g.cancel.cancel();
        true
    }

    /// `awaitIdle`: resolves once no execution is active for the key; starts nothing.
    pub async fn await_idle(&self, key: &str) {
        loop {
            let Some(exec) = self.inner.executions.lock().get(key).cloned() else { return };
            Self::wait(&exec).await;
        }
    }
}
