//! Resume by replay with `AbortSignal.timeout` (opencode 2.7.0): a run records each turn of its clock that let a
//! timeout pass, and a replay takes the same turns at the same places. So a timeout that fired before a restart fires
//! again where it did, whatever the wall clock says when the script is resumed, and one that had not fired keeps the
//! deadline it was made with. Upstream restores a snapshot of its VM instead, clock included.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use oc_codemode::codemode::{CodeMode, ExecResult, ExecutionLimits};
use oc_codemode::host::{Host, Json, ToolCallError};
use oc_codemode::replay::{Draw, Recorder, Trace};
use oc_codemode::session::{CellOptions, SessionOptions};
use oc_codemode::tool_runtime::{ToolDef, ToolEntry};
use serde_json::json;

/// A host whose tools answer after a delay of their own (`slow` 400 ms, the others 5 ms), keeping every outcome by
/// the order its call was made; replaying, it answers the calls it has an outcome for at once.
#[derive(Default)]
struct Journal {
    calls: Mutex<usize>,
    outcomes: Arc<Mutex<HashMap<usize, Option<Json>>>>,
    replay: Mutex<Option<HashMap<usize, Option<Json>>>>,
    live: Mutex<Vec<String>>,
}

impl Host for Journal {
    fn call(&self, path: &str, _input: Option<Json>) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
        let index = {
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            *calls - 1
        };
        if let Some(answer) = self.replay.lock().unwrap().as_ref().and_then(|r| r.get(&index).cloned()) {
            return Box::pin(async move { Ok(answer) });
        }
        self.live.lock().unwrap().push(path.to_string());
        let delay = if path == "slow" { 400 } else { 5 };
        let value = Some(json!(format!("{path}#{index}")));
        let outcomes = self.outcomes.clone();
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            outcomes.lock().unwrap().insert(index, value.clone());
            Ok(value)
        })
    }
}

fn tools() -> Vec<ToolEntry> {
    ["slow", "fast", "after"].into_iter().map(|name| ToolEntry::Tool(ToolDef::new(name, name, json!({})).with_output(json!({})))).collect()
}

fn value(result: &ExecResult) -> Json {
    match result {
        ExecResult::Success { value, .. } => value.clone(),
        ExecResult::Failure { error, .. } => panic!("{error:?}"),
    }
}

fn limits() -> ExecutionLimits {
    ExecutionLimits { timeout_ms: Some(60_000.0), ..Default::default() }
}

/// Runs `program` once live, recording it, then again from the recording with every tool answer at hand at once.
/// Returns the first run's value and its recording, having checked that the replay reached the same value with
/// nothing run live.
async fn record_and_replay(program: &str) -> (Json, Trace) {
    let host = Arc::new(Journal::default());
    let recorder = Recorder::new();
    let runtime = CodeMode::new(tools(), host.clone(), Vec::new(), limits()).unwrap().with_recorder(recorder.clone());
    let first = value(&runtime.execute(program).await);
    let trace = recorder.freeze();

    let answers = host.outcomes.lock().unwrap().clone();
    let replay = Arc::new(Journal { replay: Mutex::new(Some(answers)), ..Default::default() });
    let recorder = Recorder::replaying(trace.clone());
    let runtime = CodeMode::new(tools(), replay.clone(), Vec::new(), limits()).unwrap().with_recorder(recorder.clone());
    let again = value(&runtime.execute(program).await);
    assert_eq!(again, first, "the replay reached another value");
    assert_eq!(recorder.diverged(), None);
    assert!(replay.live.lock().unwrap().is_empty(), "the replay ran tools live: {:?}", replay.live.lock().unwrap());
    // The replay records what it replays, so a second save holds the same turns.
    assert_eq!(recorder.trace().turns, trace.turns);
    (first, trace)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timeout_that_fired_before_the_restart_fires_at_the_same_place() {
    // The timeout passes while the program waits for `slow`. Replayed, every answer is at hand at once and the wall
    // clock is long past the deadline: a timeout armed again from the wall clock would not have fired by `late`,
    // and one checked against the wall clock would have fired by `early` already.
    let program = r#"
        const seen = []
        const s = AbortSignal.timeout(150)
        s.addEventListener('abort', (event) => seen.push(event.type))
        const a = await tools.fast()
        const early = s.aborted
        const b = await tools.slow()
        const late = s.aborted
        return [a, early, b, late, seen, late ? [s.reason.name, s.reason instanceof DOMException] : null]
    "#;
    let (first, trace) = record_and_replay(program).await;
    assert_eq!(first[3], json!(true), "the timeout passed during the 400 ms wait");
    assert_eq!(first[4], json!(["abort"]));
    assert_eq!(first[5], json!(["TimeoutError", true]));
    assert!(!trace.turns.is_empty(), "the turn that let the timeout pass is recorded");
    assert!(matches!(trace.draws.first(), Some(Draw::Clock { .. })), "the time the timeout was made at is a clock draw");
    // On a machine that is not badly stalled the 5 ms answer comes long before the 150 ms deadline.
    if first[1] == json!(false) {
        assert_eq!(trace.turns.len(), 1);
        assert!(trace.turns[0].idle);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_program_woken_by_its_timeout_alone_replays() {
    // Nothing but the timeout's listener can wake the program: the turn that fires it comes while it waits on
    // nothing else.
    let program = r#"
        const order = []
        const s = AbortSignal.timeout(40)
        await new Promise((resolve) => { s.onabort = () => { order.push('timeout'); resolve() } })
        order.push('woke')
        const a = await tools.fast()
        const any = AbortSignal.any([AbortSignal.timeout(30), new AbortController().signal])
        await new Promise((resolve) => any.addEventListener('abort', resolve))
        return [order, a, s.reason.name, any.reason.name, any.reason === s.reason]
    "#;
    let (first, trace) = record_and_replay(program).await;
    assert_eq!(first, json!([["timeout", "woke"], "fast#0", "TimeoutError", "TimeoutError", false]));
    assert_eq!(trace.turns.len(), 2);
    assert!(trace.turns.iter().all(|turn| turn.idle));
    assert!(trace.turns[0].turn < trace.turns[1].turn && trace.turns[0].now <= trace.turns[1].now);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timeout_seen_in_the_middle_of_a_loop_replays_at_the_same_step() {
    // The loop spins until a turn in the middle of the job lets the timeout pass. How often it spun depends on the
    // machine; the replay spins exactly as often.
    let program = r#"
        const s = AbortSignal.timeout(20)
        let spins = 0
        while (!s.aborted) spins++
        const a = await tools.fast()
        const t = AbortSignal.timeout(20)
        let more = 0
        while (!t.aborted) { more++; Math.random() }
        return [spins, a, more, Date.now() > 0]
    "#;
    let (first, trace) = record_and_replay(program).await;
    assert!(first[0].as_u64().unwrap() > 0 && first[2].as_u64().unwrap() > 0, "{first}");
    assert!(trace.turns.len() >= 2);
    assert!(trace.turns.iter().any(|turn| !turn.idle), "a turn in the middle of a job is recorded as one: {:?}", trace.turns);
    // The second loop drew a random number each time round.
    assert_eq!(trace.draws.iter().filter(|draw| matches!(draw, Draw::Random { .. })).count() as u64, first[2].as_u64().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timeout_that_had_not_fired_keeps_its_deadline() {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as f64;
    let program = r#"
        const s = AbortSignal.timeout(5000)
        const a = await tools.fast()
        const before = s.aborted
        await new Promise((resolve) => s.addEventListener('abort', resolve))
        return [a, before, s.reason.name]
    "#;
    // The run was saved after `fast` answered, ten seconds ago: the timeout was made then, and no turn had let it
    // pass. Its five seconds ran out while the script was down, so resumed it fires as soon as the replay is over,
    // and not before: `before` is read where the recording still holds.
    let trace = Trace { draws: vec![Draw::Clock { value: now - 10_000.0 }], order: vec![0], ..Default::default() };
    let host = Arc::new(Journal { replay: Mutex::new(Some(HashMap::from([(0, Some(json!("fast#0")))]))), ..Default::default() });
    let recorder = Recorder::replaying(trace);
    let runtime = CodeMode::new(tools(), host.clone(), Vec::new(), limits()).unwrap().with_recorder(recorder.clone());
    let started = std::time::Instant::now();
    assert_eq!(value(&runtime.execute(program).await), json!(["fast#0", false, "TimeoutError"]));
    assert!(started.elapsed() < Duration::from_millis(4000), "the timeout was armed again for its whole delay");
    assert_eq!(recorder.diverged(), None);
    // Live again, the turn that fired it is recorded for the next save.
    assert_eq!(recorder.trace().turns.len(), 1);

    // Made 4.8 s before the save with ten seconds to go, it has about 200 ms left, not ten seconds and not none.
    let trace = Trace { draws: vec![Draw::Clock { value: now - 4_800.0 }], order: vec![0], ..Default::default() };
    let host = Arc::new(Journal { replay: Mutex::new(Some(HashMap::from([(0, Some(json!("fast#0")))]))), ..Default::default() });
    let recorder = Recorder::replaying(trace);
    let runtime = CodeMode::new(tools(), host, Vec::new(), limits()).unwrap().with_recorder(recorder.clone());
    let started = std::time::Instant::now();
    assert_eq!(value(&runtime.execute(&program.replace("5000", "5200")).await), json!(["fast#0", false, "TimeoutError"]));
    assert!(started.elapsed() < Duration::from_millis(4000), "the timeout was armed again for its whole delay");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replay_whose_timeout_cannot_fire_where_it_did_diverges() {
    // The recording has a turn at a place this program never reaches while it waits on its timeout's listener.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as f64;
    let trace = Trace {
        draws: vec![Draw::Clock { value: now }],
        order: Vec::new(),
        turns: vec![oc_codemode::replay::Turn { at: 1_000_000, idle: false, now: now + 50.0, turn: 1 }],
        steps: 2_000_000,
    };
    let recorder = Recorder::replaying(trace);
    let runtime = CodeMode::new(tools(), Arc::new(Journal::default()), Vec::new(), limits()).unwrap().with_recorder(recorder.clone());
    let result = runtime.execute("const s = AbortSignal.timeout(10); await new Promise((r) => s.addEventListener('abort', r)); return 1").await;
    match result {
        ExecResult::Failure { error, .. } => {
            assert!(error.message.contains("The resumed script went another way than before the restart"), "{}", error.message)
        }
        other => panic!("{other:?}"),
    }
    assert!(recorder.diverged().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_cell_replays_its_timeouts() {
    let cell = r#"
        const seen = []
        const s = AbortSignal.timeout(150)
        s.addEventListener('abort', () => seen.push('abort'))
        const a = await tools.fast()
        const early = s.aborted
        const b = await tools.slow()
        let spins = 0
        const t = AbortSignal.timeout(20)
        while (!t.aborted) spins++
        kept = s
        return [a, early, b, s.aborted, seen, spins, base]
    "#;
    let host = Arc::new(Journal::default());
    let codemode = CodeMode::new(tools(), host.clone(), Vec::new(), limits()).unwrap();
    let session = codemode.session(SessionOptions::default());
    session.eval("let base = 40; let kept", CellOptions::default()).await;
    let recorder = Recorder::new();
    let options = CellOptions { run_id: Some("cmr_a".into()), recorder: Some(recorder.clone()), ..Default::default() };
    let first = value(&session.eval(cell, options).await);
    let trace = recorder.freeze();
    assert_eq!(first[3], json!(true));
    assert_eq!(first[4], json!(["abort"]));
    assert!(trace.turns.len() >= 2, "{:?}", trace.turns);
    // A later cell sees the signal the first one kept, aborted.
    let later = value(&session.eval("return [kept.aborted, kept.reason.name]", CellOptions::default()).await);
    assert_eq!(later, json!([true, "TimeoutError"]));

    let answers = host.outcomes.lock().unwrap().clone();
    let replay = Arc::new(Journal { replay: Mutex::new(Some(answers)), ..Default::default() });
    let codemode = CodeMode::new(tools(), replay.clone(), Vec::new(), limits()).unwrap();
    let session = codemode.session(SessionOptions::default());
    session.eval("let base = 40; let kept", CellOptions::default()).await;
    let recorder = Recorder::replaying(trace.clone());
    let options = CellOptions { run_id: Some("cmr_a".into()), recorder: Some(recorder.clone()), ..Default::default() };
    assert_eq!(value(&session.eval(cell, options).await), first);
    assert_eq!(recorder.diverged(), None);
    assert!(replay.live.lock().unwrap().is_empty());
    assert_eq!(recorder.trace().turns, trace.turns);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recording_without_timeouts_has_no_turns() {
    let host = Arc::new(Journal::default());
    let recorder = Recorder::new();
    let runtime = CodeMode::new(tools(), host, Vec::new(), limits()).unwrap().with_recorder(recorder.clone());
    // Aborting by hand needs no clock: nothing but the settlement order is recorded.
    let program = "const c = new AbortController(); const a = await tools.fast(); c.abort(); return [a, c.signal.aborted]";
    assert_eq!(value(&runtime.execute(program).await), json!(["fast#0", true]));
    let trace = recorder.freeze();
    assert!(trace.turns.is_empty() && trace.draws.is_empty());
    assert_eq!(trace.order, vec![0]);
    let saved = serde_json::to_value(&trace).unwrap();
    assert!(saved.get("turns").is_none(), "{saved}");
}
