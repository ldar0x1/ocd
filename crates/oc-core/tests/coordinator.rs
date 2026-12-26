//! session-run-coordinator.test.ts (2.6.7): the busy-period coordinator over its in-memory doorbell, plus the
//! durable-doorbell hooks (a silenced start, `silenceIdle` after a failure).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use futures::future::BoxFuture;
use futures::FutureExt;
use oc_core::coordinator::*;
use parking_lot::Mutex;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// A one-shot latch (`Deferred<void>`).
#[derive(Clone)]
struct Deferred(Arc<watch::Sender<bool>>);

impl Deferred {
    fn new() -> Self {
        Deferred(Arc::new(watch::channel(false).0))
    }
    fn succeed(&self) {
        self.0.send_replace(true);
    }
    async fn wait(&self) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|done| *done).await;
    }
}

type DrainFn = Arc<dyn Fn(String, bool, CancellationToken) -> BoxFuture<'static, Result<(), DrainError>> + Send + Sync>;
type SettledFn = Arc<dyn Fn(String, Exit, Option<Reason>) -> BoxFuture<'static, ()> + Send + Sync>;

/// A driver built from closures, like `SessionRunCoordinator.make({drain, started, settled})`.
struct F {
    drain: DrainFn,
    settled: Option<SettledFn>,
    starts: AtomicUsize,
    silence_idle: Option<Arc<dyn Fn(&str) -> bool + Send + Sync>>,
}

#[async_trait]
impl Driver for F {
    async fn started(&self, _key: &str, _force: bool, _live: Live, _continued: bool) -> Started {
        self.starts.fetch_add(1, Ordering::SeqCst);
        Started::Unhandled
    }
    async fn drain(&self, key: &str, force: bool, _continued: bool, cancel: CancellationToken) -> Result<(), DrainError> {
        (self.drain)(key.to_string(), force, cancel).await
    }
    async fn settled(&self, key: &str, exit: &Exit, reason: Option<Reason>) {
        if let Some(settled) = &self.settled {
            settled(key.to_string(), exit.clone(), reason).await;
        }
    }
    fn silence_idle(&self, key: &str) -> bool {
        self.silence_idle.as_ref().is_some_and(|f| f(key))
    }
}

fn driver(drain: impl Fn(String, bool, CancellationToken) -> BoxFuture<'static, Result<(), DrainError>> + Send + Sync + 'static) -> F {
    F { drain: Arc::new(drain), settled: None, starts: AtomicUsize::new(0), silence_idle: None }
}

fn settled_by(mut f: F, settled: impl Fn(String, Exit, Option<Reason>) -> BoxFuture<'static, ()> + Send + Sync + 'static) -> F {
    f.settled = Some(Arc::new(settled));
    f
}

/// Waits for the cancellation, runs `cleanup`, then reports the interruption (`Effect.never` with `onInterrupt`).
async fn until_cancelled(cancel: CancellationToken, cleanup: impl std::future::Future<Output = ()>) -> Result<(), DrainError> {
    cancel.cancelled().await;
    cleanup.await;
    Err(DrainError::Interrupted)
}

async fn within<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), f).await.expect("settles in time")
}

async fn tick() {
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn joins_concurrent_resumes_for_one_key() {
    let gate = Deferred::new();
    let runs = Arc::new(AtomicUsize::new(0));
    let (g, r) = (gate.clone(), runs.clone());
    let c = Coordinator::new(Arc::new(driver(move |_, _, _| {
        r.fetch_add(1, Ordering::SeqCst);
        let g = g.clone();
        async move {
            g.wait().await;
            Ok(())
        }
        .boxed()
    })));
    let first = tokio::spawn({
        let c = c.clone();
        async move { c.run("session").await }
    });
    tick().await;
    let second = tokio::spawn({
        let c = c.clone();
        async move { c.run("session").await }
    });
    tick().await;
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    gate.succeed();
    within(first).await.unwrap();
    within(second).await.unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn joins_a_wake_started_execution_without_forcing_a_successor() {
    let (started, gate) = (Deferred::new(), Deferred::new());
    let forces = Arc::new(Mutex::new(Vec::new()));
    let (s, g, f) = (started.clone(), gate.clone(), forces.clone());
    let c = Coordinator::new(Arc::new(driver(move |_, force, _| {
        f.lock().push(force);
        let (s, g) = (s.clone(), g.clone());
        async move {
            s.succeed();
            g.wait().await;
            Ok(())
        }
        .boxed()
    })));
    c.wake("session");
    within(started.wait()).await;
    let resumed = tokio::spawn({
        let c = c.clone();
        async move { c.run("session").await }
    });
    tick().await;
    gate.succeed();
    within(resumed).await.unwrap();
    assert_eq!(*forces.lock(), [false]);
}

#[tokio::test]
async fn starts_execution_when_woken_while_idle() {
    let drained = Deferred::new();
    let d = drained.clone();
    let c = Coordinator::new(Arc::new(driver(move |_, _, _| {
        d.succeed();
        async { Ok(()) }.boxed()
    })));
    c.wake("session");
    within(drained.wait()).await;
}

#[tokio::test]
async fn a_poke_starts_nothing_while_the_doorbell_is_quiet() {
    let drains = Arc::new(AtomicUsize::new(0));
    let d = drains.clone();
    let c = Coordinator::new(Arc::new(driver(move |_, _, _| {
        d.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }.boxed()
    })));
    c.poke("session");
    tick().await;
    assert!(!c.is_active("session"));
    assert_eq!(drains.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn snapshots_only_active_executions() {
    let (first_started, second_started, first_gate, second_gate) = (Deferred::new(), Deferred::new(), Deferred::new(), Deferred::new());
    let gates = (first_started.clone(), second_started.clone(), first_gate.clone(), second_gate.clone());
    let c = Coordinator::new(Arc::new(driver(move |key, _, _| {
        let (started, gate) = if key == "first" { (gates.0.clone(), gates.2.clone()) } else { (gates.1.clone(), gates.3.clone()) };
        async move {
            started.succeed();
            gate.wait().await;
            Ok(())
        }
        .boxed()
    })));
    assert!(c.active().is_empty());
    assert!(!c.is_active("first"));
    let first = tokio::spawn({
        let c = c.clone();
        async move { c.run("first").await }
    });
    within(first_started.wait()).await;
    assert_eq!(c.active(), ["first"]);
    assert!(c.is_active("first"));
    assert!(!c.is_active("second"));
    let second = tokio::spawn({
        let c = c.clone();
        async move { c.run("second").await }
    });
    within(second_started.wait()).await;
    assert_eq!(c.active(), ["first", "second"]);
    first_gate.succeed();
    within(first).await.unwrap();
    assert_eq!(c.active(), ["second"]);
    assert!(!c.is_active("first"));
    second_gate.succeed();
    within(second).await.unwrap();
    assert!(c.active().is_empty());
}

#[tokio::test]
async fn cleans_active_executions_after_failure_and_defect() {
    let settled = Arc::new(AtomicUsize::new(0));
    let s = settled.clone();
    let c = Coordinator::new(Arc::new(settled_by(
        driver(|key, _, _| {
            async move {
                if key == "failure" {
                    return Err(DrainError::Failed(anyhow::anyhow!("failed")));
                }
                tokio::task::yield_now().await;
                panic!("defect");
            }
            .boxed()
        }),
        move |_, _, _| {
            s.fetch_add(1, Ordering::SeqCst);
            async {}.boxed()
        },
    )));
    assert!(matches!(within(c.run("failure")).await, Exit::Failure(e) if e.to_string() == "failed"));
    assert!(c.active().is_empty());
    assert!(matches!(within(c.run("defect")).await, Exit::Failure(e) if e.to_string() == "defect"));
    assert!(c.active().is_empty());
    assert_eq!(settled.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn coalesces_wakes_received_during_active_execution() {
    let (first_started, first_gate, second_started) = (Deferred::new(), Deferred::new(), Deferred::new());
    let runs = Arc::new(AtomicUsize::new(0));
    let (fs, fg, ss, r) = (first_started.clone(), first_gate.clone(), second_started.clone(), runs.clone());
    let c = Coordinator::new(Arc::new(driver(move |_, _, _| {
        let run = r.fetch_add(1, Ordering::SeqCst) + 1;
        let (fs, fg, ss) = (fs.clone(), fg.clone(), ss.clone());
        async move {
            if run == 1 {
                fs.succeed();
                fg.wait().await;
            } else {
                ss.succeed();
            }
            Ok(())
        }
        .boxed()
    })));
    let resumed = tokio::spawn({
        let c = c.clone();
        async move { c.run("session").await }
    });
    within(first_started.wait()).await;
    c.wake("session");
    c.wake("session");
    c.wake("session");
    first_gate.succeed();
    within(second_started.wait()).await;
    within(resumed).await.unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn runs_again_when_woken_during_the_follow_up() {
    let (first_gate, second_started, second_gate, third_started) = (Deferred::new(), Deferred::new(), Deferred::new(), Deferred::new());
    let runs = Arc::new(AtomicUsize::new(0));
    let (fg, ss, sg, ts, r) = (first_gate.clone(), second_started.clone(), second_gate.clone(), third_started.clone(), runs.clone());
    let c = Coordinator::new(Arc::new(driver(move |_, _, _| {
        let run = r.fetch_add(1, Ordering::SeqCst) + 1;
        let (fg, ss, sg, ts) = (fg.clone(), ss.clone(), sg.clone(), ts.clone());
        async move {
            match run {
                1 => fg.wait().await,
                2 => {
                    ss.succeed();
                    sg.wait().await;
                }
                _ => ts.succeed(),
            }
            Ok(())
        }
        .boxed()
    })));
    let resumed = tokio::spawn({
        let c = c.clone();
        async move { c.run("session").await }
    });
    tick().await;
    c.wake("session");
    first_gate.succeed();
    within(second_started.wait()).await;
    c.wake("session");
    second_gate.succeed();
    within(third_started.wait()).await;
    within(resumed).await.unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn does_nothing_when_interrupted_while_idle() {
    let reasons = Arc::new(Mutex::new(Vec::new()));
    let r = reasons.clone();
    let c = Coordinator::new(Arc::new(settled_by(driver(|_, _, _| async { Ok(()) }.boxed()), move |_, _, reason| {
        r.lock().push(reason);
        async {}.boxed()
    })));
    assert!(!c.interrupt("session", Some(Reason::User)));
    within(c.run("session")).await;
    assert_eq!(*reasons.lock(), [None]);
}

#[tokio::test]
async fn does_not_attach_a_late_interrupt_reason_after_terminal_settlement_starts() {
    let (settling, release) = (Deferred::new(), Deferred::new());
    let reasons = Arc::new(Mutex::new(Vec::new()));
    let (s, rl, r) = (settling.clone(), release.clone(), reasons.clone());
    let first = Arc::new(AtomicBool::new(true));
    let c = Coordinator::new(Arc::new(settled_by(driver(|_, _, _| async { Ok(()) }.boxed()), move |_, _, reason| {
        let (s, rl, r) = (s.clone(), rl.clone(), r.clone());
        let hold = first.swap(false, Ordering::SeqCst);
        async move {
            if hold {
                s.succeed();
                rl.wait().await;
            }
            r.lock().push(reason);
        }
        .boxed()
    })));
    let run = tokio::spawn({
        let c = c.clone();
        async move { c.run("session").await }
    });
    within(settling.wait()).await;
    assert!(!c.interrupt("session", Some(Reason::User)));
    release.succeed();
    within(run).await.unwrap();
    within(c.run("session")).await;
    assert_eq!(*reasons.lock(), [None, None]);
}

#[tokio::test]
async fn a_settlement_window_wake_starts_a_fresh_execution() {
    let (settling, release) = (Deferred::new(), Deferred::new());
    let forces = Arc::new(Mutex::new(Vec::new()));
    let f = forces.clone();
    let (s, rl) = (settling.clone(), release.clone());
    let first = Arc::new(AtomicBool::new(true));
    let c = Coordinator::new(Arc::new(settled_by(
        driver(move |_, force, _| {
            f.lock().push(force);
            async { Ok(()) }.boxed()
        }),
        move |_, _, _| {
            let (s, rl) = (s.clone(), rl.clone());
            let hold = first.swap(false, Ordering::SeqCst);
            async move {
                if hold {
                    s.succeed();
                    rl.wait().await;
                }
            }
            .boxed()
        },
    )));
    c.wake("session");
    within(settling.wait()).await;
    c.wake("session");
    release.succeed();
    within(c.await_idle("session")).await;
    assert_eq!(*forces.lock(), [false, false]);
}

/// 2.4.6 (#68568): a resume during terminal settlement runs fresh instead of joining the settled execution.
#[tokio::test]
async fn a_resume_during_terminal_settlement_runs_fresh() {
    let (settling, release) = (Deferred::new(), Deferred::new());
    let forces = Arc::new(Mutex::new(Vec::new()));
    let settled = Arc::new(AtomicUsize::new(0));
    let (f, st, s, rl) = (forces.clone(), settled.clone(), settling.clone(), release.clone());
    let c = Coordinator::new(Arc::new(settled_by(
        driver(move |_, force, _| {
            f.lock().push(force);
            async { Ok(()) }.boxed()
        }),
        move |_, _, _| {
            let first = st.fetch_add(1, Ordering::SeqCst) == 0;
            let (s, rl) = (s.clone(), rl.clone());
            async move {
                if first {
                    s.succeed();
                    rl.wait().await;
                }
            }
            .boxed()
        },
    )));
    c.wake("session");
    within(settling.wait()).await;
    let resumed = tokio::spawn({
        let c = c.clone();
        async move { c.run("session").await }
    });
    tick().await;
    release.succeed();
    assert!(matches!(within(resumed).await.unwrap(), Exit::Success));
    assert_eq!(*forces.lock(), [false, true]);
    assert_eq!(settled.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn interrupts_active_execution_and_clears_its_pending_wake() {
    let (started, interrupted) = (Deferred::new(), Deferred::new());
    let runs = Arc::new(AtomicUsize::new(0));
    let reasons = Arc::new(Mutex::new(Vec::new()));
    let (s, i, r, rs) = (started.clone(), interrupted.clone(), runs.clone(), reasons.clone());
    let c = Coordinator::new(Arc::new(settled_by(
        driver(move |_, _, cancel| {
            r.fetch_add(1, Ordering::SeqCst);
            let (s, i) = (s.clone(), i.clone());
            async move {
                s.succeed();
                until_cancelled(cancel, async move { i.succeed() }).await
            }
            .boxed()
        }),
        move |_, _, reason| {
            rs.lock().push(reason);
            async {}.boxed()
        },
    )));
    let first = tokio::spawn({
        let c = c.clone();
        async move { c.run("session").await }
    });
    within(started.wait()).await;
    let second = tokio::spawn({
        let c = c.clone();
        async move { c.run("session").await }
    });
    let idle = tokio::spawn({
        let c = c.clone();
        async move { c.await_idle("session").await }
    });
    tick().await;
    c.wake("session");
    assert!(c.interrupt("session", Some(Reason::User)));
    within(interrupted.wait()).await;
    assert!(matches!(within(first).await.unwrap(), Exit::Interrupted));
    assert!(matches!(within(second).await.unwrap(), Exit::Interrupted));
    within(idle).await.unwrap();
    assert!(c.active().is_empty());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(*reasons.lock(), [Some(Reason::User)]);
}

#[tokio::test]
async fn runs_a_wake_registered_during_interruption_cleanup() {
    let (first_started, cleanup_started, cleanup_gate, second_started) = (Deferred::new(), Deferred::new(), Deferred::new(), Deferred::new());
    let runs = Arc::new(AtomicUsize::new(0));
    let gates = (first_started.clone(), cleanup_started.clone(), cleanup_gate.clone(), second_started.clone());
    let r = runs.clone();
    let d = Arc::new(driver(move |_, _, cancel| {
        let run = r.fetch_add(1, Ordering::SeqCst) + 1;
        let (fs, cs, cg, ss) = gates.clone();
        async move {
            if run == 1 {
                fs.succeed();
                return until_cancelled(cancel, async move {
                    cs.succeed();
                    cg.wait().await;
                })
                .await;
            }
            ss.succeed();
            Ok(())
        }
        .boxed()
    }));
    let c = Coordinator::new(d.clone());
    c.wake("session");
    within(first_started.wait()).await;
    assert!(c.interrupt("session", None));
    within(cleanup_started.wait()).await;
    c.wake("session");
    cleanup_gate.succeed();
    within(second_started.wait()).await;
    within(c.await_idle("session")).await;
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    assert_eq!(d.starts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn starts_a_resume_registered_during_interruption_cleanup() {
    let (first_started, cleanup_started, cleanup_gate, second_started) = (Deferred::new(), Deferred::new(), Deferred::new(), Deferred::new());
    let forces = Arc::new(Mutex::new(Vec::new()));
    let gates = (first_started.clone(), cleanup_started.clone(), cleanup_gate.clone(), second_started.clone());
    let f = forces.clone();
    let c = Coordinator::new(Arc::new(driver(move |_, force, cancel| {
        let first = {
            let mut f = f.lock();
            f.push(force);
            f.len() == 1
        };
        let (fs, cs, cg, ss) = gates.clone();
        async move {
            if first {
                fs.succeed();
                return until_cancelled(cancel, async move {
                    cs.succeed();
                    cg.wait().await;
                })
                .await;
            }
            ss.succeed();
            Ok(())
        }
        .boxed()
    })));
    c.wake("session");
    within(first_started.wait()).await;
    assert!(c.interrupt("session", None));
    within(cleanup_started.wait()).await;
    let resumed = tokio::spawn({
        let c = c.clone();
        async move { c.run("session").await }
    });
    tick().await;
    cleanup_gate.succeed();
    within(resumed).await.unwrap();
    within(second_started.wait()).await;
    assert_eq!(*forces.lock(), [false, true]);
}

#[tokio::test]
async fn starts_one_follow_up_when_a_wake_races_with_failure() {
    let (gate, second_started) = (Deferred::new(), Deferred::new());
    let runs = Arc::new(AtomicUsize::new(0));
    let (g, ss, r) = (gate.clone(), second_started.clone(), runs.clone());
    let c = Coordinator::new(Arc::new(driver(move |_, _, _| {
        let run = r.fetch_add(1, Ordering::SeqCst) + 1;
        let (g, ss) = (g.clone(), ss.clone());
        async move {
            if run == 1 {
                g.wait().await;
                return Err(DrainError::Failed(anyhow::anyhow!("failed")));
            }
            ss.succeed();
            Ok(())
        }
        .boxed()
    })));
    let resumed = tokio::spawn({
        let c = c.clone();
        async move { c.run("session").await }
    });
    tick().await;
    c.wake("session");
    gate.succeed();
    assert!(matches!(within(resumed).await.unwrap(), Exit::Failure(e) if e.to_string() == "failed"));
    within(second_started.wait()).await;
    within(c.await_idle("session")).await;
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn does_not_cancel_execution_when_a_joined_waiter_is_interrupted() {
    let gate = Deferred::new();
    let runs = Arc::new(AtomicUsize::new(0));
    let (g, r) = (gate.clone(), runs.clone());
    let c = Coordinator::new(Arc::new(driver(move |_, _, _| {
        r.fetch_add(1, Ordering::SeqCst);
        let g = g.clone();
        async move {
            g.wait().await;
            Ok(())
        }
        .boxed()
    })));
    let first = tokio::spawn({
        let c = c.clone();
        async move { c.run("session").await }
    });
    tick().await;
    let second = tokio::spawn({
        let c = c.clone();
        async move { c.run("session").await }
    });
    tick().await;
    second.abort();
    gate.succeed();
    assert!(matches!(within(first).await.unwrap(), Exit::Success));
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn runs_different_keys_concurrently() {
    let (gate, both) = (Deferred::new(), Deferred::new());
    let active = Arc::new(AtomicUsize::new(0));
    let (g, b, a) = (gate.clone(), both.clone(), active.clone());
    let c = Coordinator::new(Arc::new(driver(move |_, _, _| {
        if a.fetch_add(1, Ordering::SeqCst) + 1 == 2 {
            b.succeed();
        }
        let g = g.clone();
        async move {
            g.wait().await;
            Ok(())
        }
        .boxed()
    })));
    let first = tokio::spawn({
        let c = c.clone();
        async move { c.run("first").await }
    });
    let second = tokio::spawn({
        let c = c.clone();
        async move { c.run("second").await }
    });
    within(both.wait()).await;
    gate.succeed();
    within(first).await.unwrap();
    within(second).await.unwrap();
}

#[tokio::test]
async fn settles_once_per_execution_across_coalesced_drains() {
    let (started, gate, idle) = (Deferred::new(), Deferred::new(), Deferred::new());
    let drains = Arc::new(AtomicUsize::new(0));
    let settled = Arc::new(Mutex::new(Vec::new()));
    let (s, g, i, d, st) = (started.clone(), gate.clone(), idle.clone(), drains.clone(), settled.clone());
    let f = Arc::new(settled_by(
        driver(move |_, _, _| {
            let run = d.fetch_add(1, Ordering::SeqCst) + 1;
            let (s, g) = (s.clone(), g.clone());
            async move {
                if run == 1 {
                    s.succeed();
                    g.wait().await;
                }
                Ok(())
            }
            .boxed()
        }),
        move |_, exit, _| {
            st.lock().push(matches!(exit, Exit::Success));
            i.succeed();
            async {}.boxed()
        },
    ));
    let c = Coordinator::new(f.clone());
    c.wake("session");
    within(started.wait()).await;
    c.wake("session");
    gate.succeed();
    within(idle.wait()).await;
    within(c.await_idle("session")).await;
    assert_eq!(drains.load(Ordering::SeqCst), 2);
    assert_eq!(f.starts.load(Ordering::SeqCst), 1);
    assert_eq!(*settled.lock(), [true]);
}

#[tokio::test]
async fn settles_interrupted_executions_before_waiters_resolve() {
    let started = Deferred::new();
    let settled = Arc::new(Mutex::new(Vec::new()));
    let (s, st) = (started.clone(), settled.clone());
    let c = Coordinator::new(Arc::new(settled_by(
        driver(move |_, _, cancel| {
            let s = s.clone();
            async move {
                s.succeed();
                until_cancelled(cancel, async {}).await
            }
            .boxed()
        }),
        move |_, exit, _| {
            st.lock().push(matches!(exit, Exit::Interrupted));
            async {}.boxed()
        },
    )));
    c.wake("session");
    within(started.wait()).await;
    c.interrupt("session", None);
    within(c.await_idle("session")).await;
    assert_eq!(*settled.lock(), [true]);
    assert!(c.active().is_empty());
}

#[tokio::test]
async fn acknowledges_interruption_before_cleanup_settles() {
    let (started, cleanup_started, cleanup_gate) = (Deferred::new(), Deferred::new(), Deferred::new());
    let settled = Arc::new(Mutex::new(Vec::new()));
    let gates = (started.clone(), cleanup_started.clone(), cleanup_gate.clone());
    let st = settled.clone();
    let c = Coordinator::new(Arc::new(settled_by(
        driver(move |_, _, cancel| {
            let (s, cs, cg) = gates.clone();
            async move {
                s.succeed();
                until_cancelled(cancel, async move {
                    cs.succeed();
                    cg.wait().await;
                })
                .await
            }
            .boxed()
        }),
        move |_, _, reason| {
            st.lock().push(reason);
            async {}.boxed()
        },
    )));
    c.wake("session");
    within(started.wait()).await;
    // Interrupt returns while the cleanup gate is still closed: acceptance, not settlement.
    assert!(c.interrupt("session", Some(Reason::User)));
    assert!(settled.lock().is_empty());
    assert_eq!(c.active(), ["session"]);
    assert!(c.is_active("session"));
    // Repeating the interrupt during cleanup stays an immediate no-op.
    assert!(!c.interrupt("session", Some(Reason::User)));
    within(cleanup_started.wait()).await;
    cleanup_gate.succeed();
    within(c.await_idle("session")).await;
    assert_eq!(*settled.lock(), [Some(Reason::User)]);
    assert!(!c.is_active("session"));
}

#[tokio::test]
async fn an_interrupt_during_terminal_settlement_claims_the_recorded_wake() {
    let (settling, release) = (Deferred::new(), Deferred::new());
    let drains = Arc::new(AtomicUsize::new(0));
    let (s, rl, d) = (settling.clone(), release.clone(), drains.clone());
    let c = Coordinator::new(Arc::new(settled_by(
        driver(move |_, _, _| {
            d.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }.boxed()
        }),
        move |_, _, _| {
            let (s, rl) = (s.clone(), rl.clone());
            async move {
                s.succeed();
                rl.wait().await;
            }
            .boxed()
        },
    )));
    c.wake("session");
    within(settling.wait()).await;
    assert!(c.is_active("session"));
    // The drains are over; this wake lands on the settling execution's doorbell.
    c.wake("session");
    // The interrupt claims it: settle must not start a successor for the dead intent.
    c.interrupt("session", None);
    release.succeed();
    within(c.await_idle("session")).await;
    assert_eq!(drains.load(Ordering::SeqCst), 1);
    assert!(!c.is_active("session"));
}

#[tokio::test]
async fn trampolines_synchronous_self_waking_execution() {
    const LIMIT: usize = 20_000;
    let completed = Deferred::new();
    let runs = Arc::new(AtomicUsize::new(0));
    let coordinator: Arc<OnceLock<Coordinator>> = Arc::default();
    let (done, r, me) = (completed.clone(), runs.clone(), coordinator.clone());
    let c = Coordinator::new(Arc::new(driver(move |key, _, _| {
        let run = r.fetch_add(1, Ordering::SeqCst) + 1;
        if run < LIMIT {
            me.get().unwrap().wake(&key);
        } else {
            done.succeed();
        }
        async { Ok(()) }.boxed()
    })));
    let _ = coordinator.set(c.clone());
    c.wake("session");
    tokio::time::timeout(Duration::from_secs(120), completed.wait()).await.expect("all runs finish");
    assert_eq!(runs.load(Ordering::SeqCst), LIMIT);
}

/// A drain that panics settles as a failed execution (upstream: a dying drain fiber) instead of leaving the session
/// active forever without a terminal event.
#[tokio::test]
async fn panicking_drain_settles_as_failure() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let l = log.clone();
    let c = Coordinator::new(Arc::new(settled_by(
        driver(|_, _, _| {
            async {
                tokio::task::yield_now().await;
                panic!("index out of bounds");
            }
            .boxed()
        }),
        move |key, exit, _| {
            let what = match exit {
                Exit::Failure(e) => format!("failed: {e}"),
                other => format!("{other:?}"),
            };
            l.lock().push(format!("settled {key} {what}"));
            async {}.boxed()
        },
    )));
    let exit = within(c.run("s")).await;
    assert!(matches!(exit, Exit::Failure(_)));
    assert!(!c.is_active("s"));
    assert_eq!(*log.lock(), ["settled s failed: index out of bounds"]);
}

/// A start whose doorbell went quiet before it could take it (a stop silenced it) drains nothing and settles nothing;
/// a resume that joined it runs fresh, forced.
#[tokio::test]
async fn a_silenced_start_drains_nothing_and_a_joiner_runs_fresh() {
    let forces = Arc::new(Mutex::new(Vec::new()));
    let settled = Arc::new(AtomicUsize::new(0));
    let (f, st) = (forces.clone(), settled.clone());
    let doorbell = Arc::new(MemoryDoorbell::default());
    let c = Coordinator::with_doorbell(
        Arc::new(settled_by(
            driver(move |_, force, _| {
                f.lock().push(force);
                async { Ok(()) }.boxed()
            }),
            move |_, _, _| {
                st.fetch_add(1, Ordering::SeqCst);
                async {}.boxed()
            },
        )),
        doorbell.clone(),
    );
    c.wake("session");
    // The execution is registered but has not started; the doorbell goes quiet before it can take it.
    assert!(doorbell.take("session", &|| true));
    assert!(matches!(within(c.run("session")).await, Exit::Success));
    within(c.await_idle("session")).await;
    assert_eq!(*forces.lock(), [true]);
    assert_eq!(settled.load(Ordering::SeqCst), 1);
}

/// After a failed drain, settlement asks `silenceIdle` before starting a successor: a doorbell with nothing left to
/// drain is silenced, so no empty turn follows the failure.
#[tokio::test]
async fn a_failed_execution_silences_an_idle_doorbell_instead_of_starting_a_successor() {
    let (gate, rang) = (Deferred::new(), Deferred::new());
    let drains = Arc::new(AtomicUsize::new(0));
    let coordinator: Arc<OnceLock<Coordinator>> = Arc::default();
    let (g, r, d, me) = (gate.clone(), rang.clone(), drains.clone(), coordinator.clone());
    let doorbell = Arc::new(MemoryDoorbell::default());
    let mut f = driver(move |key, _, _| {
        d.fetch_add(1, Ordering::SeqCst);
        // Work arrives while this drain runs, then the drain fails having taken it.
        me.get().unwrap().wake(&key);
        let (g, r) = (g.clone(), r.clone());
        async move {
            r.succeed();
            g.wait().await;
            Err(DrainError::Failed(anyhow::anyhow!("failed")))
        }
        .boxed()
    });
    let silenced = Arc::new(AtomicUsize::new(0));
    let (bell, s) = (doorbell.clone(), silenced.clone());
    f.silence_idle = Some(Arc::new(move |key: &str| {
        s.fetch_add(1, Ordering::SeqCst);
        bell.take(key, &|| true)
    }));
    let c = Coordinator::with_doorbell(Arc::new(f), doorbell.clone());
    let _ = coordinator.set(c.clone());
    let run = tokio::spawn({
        let c = c.clone();
        async move { c.run("session").await }
    });
    within(rang.wait()).await;
    gate.succeed();
    assert!(matches!(within(run).await.unwrap(), Exit::Failure(_)));
    within(c.await_idle("session")).await;
    assert_eq!(drains.load(Ordering::SeqCst), 1);
    assert_eq!(silenced.load(Ordering::SeqCst), 1);
    assert!(!doorbell.peek("session"));
}
