//! Resume by replay (ocd's stand-in for upstream's interpreter snapshots, 2.4.6): what a run must record so a later
//! process can re-run its program to the point where it stopped and go on from there.
//!
//! A program is deterministic given what it reads from outside: the outcomes of its host calls (which the embedding
//! application journals itself), the values it draws from the clock and random sources, the order it takes host
//! settlements in, which decides how its jobs interleave, and the turns of the clock behind `AbortSignal.timeout`
//! (2.7.0; see `stdlib::abort`). A [`Recorder`] keeps the last three for one run (or one session cell). Replaying, it
//! answers each draw from the recorded values, lets host settlements through only in the recorded order and has the
//! clock turn where it turned before; once the recording is used up the run carries on live, recording again from
//! there.
//!
//! A replay that cannot follow its recording (a draw of another kind, a settlement it can never reach) has diverged:
//! the recorder keeps the reason and the run ends.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// A value the program drew from a nondeterministic source.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Draw {
    /// `Date.now()`, `new Date()`, `Date()` (and the console's timers).
    Clock { value: f64 },
    /// `Math.random()`.
    Random { value: f64 },
    /// `crypto.getRandomValues` and `crypto.randomUUID`'s bytes.
    Bytes { value: Vec<u8> },
}

impl Draw {
    fn kind(&self) -> &'static str {
        match self {
            Draw::Clock { .. } => "clock",
            Draw::Random { .. } => "random",
            Draw::Bytes { .. } => "bytes",
        }
    }
}

/// A turn of the clock behind `AbortSignal.timeout` that let a deadline pass (2.7.0): the wall-clock time it saw, and
/// where in the program it happened. A program's place is the count of its steps (the interpreter's checks, the jobs
/// it started, the blocking host calls it waited for); a turn comes either in the middle of a job, right after step
/// `at`, or between two jobs (`idle`), when the count stood at `at`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    pub at: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub idle: bool,
    /// Epoch milliseconds.
    pub now: f64,
    /// The turn's number on its runtime's clock, which a session's cells share.
    pub turn: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// What one run recorded: its draws and the order it took host settlements in, each named by its host work's place
/// among the run's host work (0 for the first call that went to the host asynchronously); since 2.7.0 also the turns
/// of its clock, and how many steps it had taken when it was saved.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Trace {
    pub draws: Vec<Draw>,
    pub order: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turns: Vec<Turn>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub steps: u64,
}

impl Trace {
    pub fn is_empty(&self) -> bool {
        self.draws.is_empty() && self.order.is_empty() && self.turns.is_empty()
    }
}

#[derive(Default)]
struct Replay {
    trace: Trace,
    draw: usize,
    order: usize,
    turn: usize,
}

impl Replay {
    fn done(&self) -> bool {
        self.draw >= self.trace.draws.len() && self.order >= self.trace.order.len() && self.turn >= self.trace.turns.len()
    }
}

#[derive(Default)]
struct State {
    /// Everything this run drew and settled, replayed parts included, so a later save holds the whole history.
    recorded: Trace,
    replay: Option<Replay>,
    /// Set when the run was saved: nothing after that point is recorded.
    frozen: bool,
    diverged: Option<String>,
}

/// One run's recording (and, resumed, its replay). Shared between the interpreter thread and the host.
#[derive(Default)]
pub struct Recorder {
    state: Mutex<State>,
    /// The steps the run has taken, as it last said: what a save keeps as the place it was saved at.
    steps: AtomicU64,
}

impl Recorder {
    /// A recorder for a fresh run.
    pub fn new() -> Arc<Recorder> {
        Arc::new(Recorder::default())
    }

    /// A recorder that replays `trace` first.
    pub fn replaying(trace: Trace) -> Arc<Recorder> {
        let replay = (!trace.is_empty()).then_some(Replay { trace, draw: 0, order: 0, turn: 0 });
        Arc::new(Recorder { state: Mutex::new(State { replay, ..Default::default() }), steps: AtomicU64::new(0) })
    }

    /// Whether the recording it replays has turns of the clock.
    pub fn has_turns(&self) -> bool {
        self.state.lock().unwrap().replay.as_ref().is_some_and(|r| !r.trace.turns.is_empty())
    }

    /// The run says how many steps it has taken.
    pub fn publish(&self, steps: u64) {
        self.steps.store(steps, Ordering::Relaxed);
    }

    /// The steps the run last said it had taken.
    pub fn steps(&self) -> u64 {
        self.steps.load(Ordering::Relaxed)
    }

    /// The clock turned by itself at this place of the run.
    pub fn record_turn(&self, turn: Turn) {
        let mut state = self.state.lock().unwrap();
        if !state.frozen {
            state.recorded.turns.push(turn);
        }
    }

    /// The turn the recording has at step `at` (between two jobs when `idle`), if that is what comes next in it.
    pub fn take_turn(&self, at: u64, idle: bool) -> Option<Turn> {
        let mut state = self.state.lock().unwrap();
        let replay = state.replay.as_mut()?;
        let next = replay.trace.turns.get(replay.turn).filter(|turn| turn.at == at && turn.idle == idle)?.clone();
        replay.turn += 1;
        if !state.frozen {
            state.recorded.turns.push(next.clone());
        }
        Some(next)
    }

    /// Whether the clock may turn by itself at step `at` of the run (between two jobs when `idle`): always in a run
    /// that replays nothing, and otherwise once the recording is used up and, in the middle of a job, the run is
    /// past the place it was saved at. Up to there the clock turns only where the recording says it did.
    pub fn live(&self, at: u64, idle: bool) -> bool {
        match self.state.lock().unwrap().replay.as_ref() {
            None => true,
            Some(replay) => replay.done() && (idle || at > replay.trace.steps),
        }
    }

    /// Whether the run still replays recorded draws or settlements.
    pub fn replaying_now(&self) -> bool {
        self.state.lock().unwrap().replay.as_ref().is_some_and(|r| !r.done())
    }

    /// A draw: the recorded one while replaying, else `live()` (recorded unless the run was saved).
    pub fn draw(&self, live: impl FnOnce() -> Draw) -> Draw {
        let mut state = self.state.lock().unwrap();
        if let Some(replay) = state.replay.as_mut()
            && replay.draw < replay.trace.draws.len()
        {
            let recorded = replay.trace.draws[replay.draw].clone();
            let wanted = live();
            if recorded.kind() != wanted.kind() || matches!((&recorded, &wanted), (Draw::Bytes { value: a }, Draw::Bytes { value: b }) if a.len() != b.len())
            {
                let reason = format!("the program drew {} where its recording has {}", wanted.kind(), recorded.kind());
                state.diverged.get_or_insert(reason);
                return wanted;
            }
            replay.draw += 1;
            if !state.frozen {
                state.recorded.draws.push(recorded.clone());
            }
            return recorded;
        }
        let value = live();
        if !state.frozen {
            state.recorded.draws.push(value.clone());
        }
        value
    }

    /// Whether the settlement of host work `index` may be taken now: while replaying, only the next recorded one;
    /// host work the recording never settled waits until the replay is over.
    pub fn may_settle(&self, index: u64) -> bool {
        let state = self.state.lock().unwrap();
        match state.replay.as_ref() {
            Some(replay) if replay.order < replay.trace.order.len() => replay.trace.order[replay.order] == index,
            _ => true,
        }
    }

    /// The program took the settlement of host work `index`.
    pub fn settled(&self, index: u64) {
        let mut state = self.state.lock().unwrap();
        if let Some(replay) = state.replay.as_mut()
            && replay.order < replay.trace.order.len()
            && replay.trace.order[replay.order] == index
        {
            replay.order += 1;
        }
        if !state.frozen {
            state.recorded.order.push(index);
        }
    }

    /// Whether replay still waits for recorded settlements.
    pub fn awaits_settlement(&self) -> bool {
        self.state.lock().unwrap().replay.as_ref().is_some_and(|r| r.order < r.trace.order.len())
    }

    /// Stops recording and gives what was recorded (the run is being saved).
    pub fn freeze(&self) -> Trace {
        let mut state = self.state.lock().unwrap();
        state.frozen = true;
        state.recorded.steps = self.steps();
        state.recorded.clone()
    }

    /// Records again after a save that did not go through.
    pub fn thaw(&self) {
        self.state.lock().unwrap().frozen = false;
    }

    /// What was recorded so far.
    pub fn trace(&self) -> Trace {
        let mut trace = self.state.lock().unwrap().recorded.clone();
        trace.steps = self.steps();
        trace
    }

    /// The replay went another way than its recording: the run can't be continued.
    pub fn diverge(&self, reason: impl Into<String>) {
        self.state.lock().unwrap().diverged.get_or_insert(reason.into());
    }

    pub fn diverged(&self) -> Option<String> {
        self.state.lock().unwrap().diverged.clone()
    }
}

/// The diagnostic a run ends with when its replay diverged.
pub fn diverged_message(reason: &str) -> String {
    format!("The resumed script went another way than before the restart: {reason}.")
}

/// The recorder of the run (or session cell) whose job is running on this thread, if it records.
pub(crate) fn current() -> Option<Arc<Recorder>> {
    let rt = crate::interp::current_rt()?;
    let tag = crate::interp::runner::tag();
    rt.recorders.borrow().get(&tag).cloned()
}

/// `Date.now()` and the other clock reads.
pub(crate) fn clock(live: impl FnOnce() -> f64) -> f64 {
    match current() {
        None => live(),
        Some(recorder) => match recorder.draw(|| Draw::Clock { value: live() }) {
            Draw::Clock { value } => value,
            _ => f64::NAN,
        },
    }
}

/// `Math.random()`.
pub(crate) fn random(live: impl FnOnce() -> f64) -> f64 {
    match current() {
        None => live(),
        Some(recorder) => match recorder.draw(|| Draw::Random { value: live() }) {
            Draw::Random { value } => value,
            _ => 0.0,
        },
    }
}

/// Random bytes (`crypto`).
pub(crate) fn bytes(live: impl FnOnce() -> Vec<u8>) -> Vec<u8> {
    match current() {
        None => live(),
        Some(recorder) => match recorder.draw(|| Draw::Bytes { value: live() }) {
            Draw::Bytes { value } => value,
            _ => Vec::new(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_then_replays_draws_and_order() {
        let recorder = Recorder::new();
        assert_eq!(recorder.draw(|| Draw::Clock { value: 5.0 }), Draw::Clock { value: 5.0 });
        assert!(recorder.may_settle(3));
        recorder.settled(3);
        recorder.settled(1);
        let trace = recorder.freeze();
        assert_eq!(trace, Trace { draws: vec![Draw::Clock { value: 5.0 }], order: vec![3, 1], ..Default::default() });
        // Nothing after the save is recorded.
        recorder.draw(|| Draw::Random { value: 0.5 });
        assert_eq!(recorder.trace(), trace);

        let replay = Recorder::replaying(trace.clone());
        assert!(replay.replaying_now());
        assert_eq!(replay.draw(|| Draw::Clock { value: 99.0 }), Draw::Clock { value: 5.0 });
        assert!(!replay.may_settle(1));
        assert!(replay.may_settle(3));
        replay.settled(3);
        assert!(replay.may_settle(1));
        replay.settled(1);
        assert!(!replay.replaying_now());
        // Live again, and the history holds both parts.
        assert_eq!(replay.draw(|| Draw::Random { value: 0.25 }), Draw::Random { value: 0.25 });
        assert_eq!(replay.trace().draws.len(), 2);
        assert_eq!(replay.trace().order, vec![3, 1]);
        assert!(replay.diverged().is_none());

        let other = Recorder::replaying(trace);
        other.draw(|| Draw::Random { value: 1.0 });
        assert_eq!(other.diverged().as_deref(), Some("the program drew random where its recording has clock"));
    }

    #[test]
    fn replays_the_turns_of_the_clock_where_they_were() {
        let recorder = Recorder::new();
        assert!(recorder.live(0, false));
        recorder.record_turn(Turn { at: 512, idle: false, now: 1000.0, turn: 1 });
        recorder.record_turn(Turn { at: 700, idle: true, now: 1040.0, turn: 2 });
        recorder.publish(900);
        let trace = recorder.freeze();
        assert_eq!(trace.steps, 900);
        // Nothing after the save is recorded.
        recorder.record_turn(Turn { at: 901, idle: true, now: 2000.0, turn: 3 });
        assert_eq!(recorder.trace().turns.len(), 2);
        // A recording without turns keeps the shape it had before 2.7.0.
        let plain = serde_json::to_value(Trace { draws: Vec::new(), order: vec![1], ..Default::default() }).unwrap();
        assert_eq!(plain, serde_json::json!({ "draws": [], "order": [1] }));
        assert_eq!(serde_json::from_value::<Trace>(plain).unwrap().turns, Vec::new());

        let replay = Recorder::replaying(serde_json::from_value(serde_json::to_value(&trace).unwrap()).unwrap());
        assert!(replay.has_turns() && replay.replaying_now());
        // The clock doesn't turn by itself while the recording has turns left, nor at another place than theirs.
        assert!(!replay.live(256, false));
        assert!(replay.take_turn(256, false).is_none());
        assert!(replay.take_turn(512, true).is_none());
        assert_eq!(replay.take_turn(512, false).map(|t| t.now), Some(1000.0));
        assert!(replay.take_turn(700, false).is_none());
        assert_eq!(replay.take_turn(700, true).map(|t| t.turn), Some(2));
        assert!(!replay.replaying_now());
        // Used up: live between jobs, and in the middle of one only past the place the run was saved at.
        assert!(replay.live(700, true));
        assert!(!replay.live(768, false));
        assert!(!replay.live(900, false));
        assert!(replay.live(1024, false));
        assert_eq!(replay.trace().turns.len(), 2);
    }
}
