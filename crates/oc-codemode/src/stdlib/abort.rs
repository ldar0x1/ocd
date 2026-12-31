//! `DOMException`, `AbortController` and `AbortSignal` (opencode 2.7.0: psychoscript 0.22.0's `runtime/errors.js`,
//! `stdlib/abort.js` and its `dispatchAbort` prelude), and the clock behind `AbortSignal.timeout`.
//!
//! A program has no timers of its own; `AbortSignal.timeout(ms)` is the one thing that follows the wall clock. A
//! timeout signal does not abort when its time passes but at the next *turn* after it: when the program has run for a
//! millisecond without stopping, when it wakes from waiting on host work, and when it waits on nothing but a signal
//! that has a listener. Between turns nothing changes, so a program never sees a signal abort in the middle of a
//! step. A signal nothing listens to aborts when the program next looks at it after such a turn.
//!
//! ocd resumes a script by running it again from its recording (see `replay`), where upstream restores a snapshot of
//! the VM. So every turn that let a timeout pass is recorded with the wall-clock time it saw and the place in the
//! program where it happened, and a resumed run takes the same turns at the same places: a timeout that fired
//! before the restart fires again at the same step, whatever the clock says now. A timeout that had not fired keeps
//! its deadline (the time it was made is recorded as a clock draw), so it fires once the resumed run goes on live.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::host::{HostSignal, HostValue};
use crate::interp::callback::is_supported_callback;
use crate::interp::coerce::{coerce_to_string, to_primitive, to_primitive_string, Hint};
use crate::interp::errors::{locate, type_error, JsResult, Thrown};
use crate::interp::eval::{call_value, materialize_at};
use crate::interp::function::{arg, constructor, methods, method, prototype_from, receiver, requires_new, NResult, NativeFn};
use crate::interp::globals::{create_traced_error, normalize_error};
use crate::interp::{describe_value, iteration, Rt, Site};
use crate::object::{define, define_accessor, define_data, get, get_str, Attributes, Obj, ObjKind, HIDDEN, READONLY};
use crate::value::{PropKey, Sym, Value};

// ---------------------------------------------------------------------------------------------------------------
// DOMException

/// The legacy `code` of each DOMException name and the constant that holds it.
const CODES: [(&str, u8, &str); 25] = [
    ("IndexSizeError", 1, "INDEX_SIZE_ERR"),
    ("DOMStringSizeError", 2, "DOMSTRING_SIZE_ERR"),
    ("HierarchyRequestError", 3, "HIERARCHY_REQUEST_ERR"),
    ("WrongDocumentError", 4, "WRONG_DOCUMENT_ERR"),
    ("InvalidCharacterError", 5, "INVALID_CHARACTER_ERR"),
    ("NoDataAllowedError", 6, "NO_DATA_ALLOWED_ERR"),
    ("NoModificationAllowedError", 7, "NO_MODIFICATION_ALLOWED_ERR"),
    ("NotFoundError", 8, "NOT_FOUND_ERR"),
    ("NotSupportedError", 9, "NOT_SUPPORTED_ERR"),
    ("InUseAttributeError", 10, "INUSE_ATTRIBUTE_ERR"),
    ("InvalidStateError", 11, "INVALID_STATE_ERR"),
    ("SyntaxError", 12, "SYNTAX_ERR"),
    ("InvalidModificationError", 13, "INVALID_MODIFICATION_ERR"),
    ("NamespaceError", 14, "NAMESPACE_ERR"),
    ("InvalidAccessError", 15, "INVALID_ACCESS_ERR"),
    ("ValidationError", 16, "VALIDATION_ERR"),
    ("TypeMismatchError", 17, "TYPE_MISMATCH_ERR"),
    ("SecurityError", 18, "SECURITY_ERR"),
    ("NetworkError", 19, "NETWORK_ERR"),
    ("AbortError", 20, "ABORT_ERR"),
    ("URLMismatchError", 21, "URL_MISMATCH_ERR"),
    ("QuotaExceededError", 22, "QUOTA_EXCEEDED_ERR"),
    ("TimeoutError", 23, "TIMEOUT_ERR"),
    ("InvalidNodeTypeError", 24, "INVALID_NODE_TYPE_ERR"),
    ("DataCloneError", 25, "DATA_CLONE_ERR"),
];

/// Whether `o` is a DOMException: an Error object with `DOMException.prototype` in its chain.
pub fn is_dom_exception(rt: &Rt, o: &Obj) -> bool {
    if !o.is_error() {
        return false;
    }
    let mut current = o.proto();
    while let Some(p) = current {
        if Obj::ptr_eq(&p, &rt.builtins.dom_exception) {
            return true;
        }
        current = p.proto();
    }
    false
}

/// A `DOMException` (`instanceof DOMException` and `instanceof Error`): an error whose `name` is its own.
pub fn create_dom_exception(proto: &Obj, message: &str, name: &str, trace: String) -> Obj {
    let value = create_traced_error(proto, Some(message), trace);
    define(&value, "name", Value::str(name), HIDDEN);
    value
}

/// `AbortError: The operation was aborted.`, with the stack of where it is made.
fn abort_error(rt: &Rt) -> Obj {
    create_dom_exception(&rt.builtins.dom_exception, "The operation was aborted.", "AbortError", crate::interp::stack::trace())
}

/// `TimeoutError: The operation timed out.`: no program code made it, so its stack has no frames.
fn timeout_error(rt: &Rt) -> Obj {
    create_dom_exception(&rt.builtins.dom_exception, "The operation timed out.", "TimeoutError", String::new())
}

/// The WebIDL `DOMException(message = "", name = "Error")` constructor; it inherits from `Error`.
pub fn dom_exception_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let prototype = b.dom_exception.clone();
    let fallback = prototype.clone();
    let ctor = constructor(
        &b.function,
        &prototype,
        "DOMException",
        0,
        NativeFn {
            call: requires_new("DOMException"),
            construct: Some(Rc::new(move |rt, site, args, new_target| {
                let proto = prototype_from(&new_target, &fallback);
                let rt = rt.clone();
                NResult::future(async move {
                    let message = match arg(&args, 0) {
                        Value::Undefined => String::new(),
                        m => to_primitive_string(&rt, &m, site).await?.to_rust(),
                    };
                    let name = match arg(&args, 1) {
                        Value::Undefined => "Error".to_string(),
                        n => to_primitive_string(&rt, &n, site).await?.to_rust(),
                    };
                    Ok(Value::Object(create_dom_exception(&proto, &message, &name, crate::interp::stack::trace())))
                })
            })),
            callback: true,
        },
    );
    if let Ok(Value::Object(error_ctor)) = get(b.error(crate::interp::errors::ErrorType::Error), &PropKey::str("constructor")) {
        ctor.set_proto(Some(error_ctor));
    }
    define_accessor(
        &prototype,
        "code",
        Some(Rc::new(|this: &Value| {
            let rt = crate::interp::rt();
            match this {
                Value::Object(o) if is_dom_exception(&rt, o) => {
                    let name = crate::object::peek(o, &PropKey::str("name"));
                    let code = match &name {
                        Value::String(s) => {
                            let name = s.to_rust();
                            CODES.iter().find(|(n, _, _)| *n == name).map(|(_, code, _)| *code).unwrap_or(0)
                        }
                        _ => 0,
                    };
                    Ok(Value::Number(code as f64))
                }
                other => Err(type_error(format!(
                    "get DOMException.prototype.code called on incompatible receiver {}.",
                    describe_value(other)
                ))),
            }
        })),
        None,
    );
    define(&prototype, Sym::ToStringTag, Value::str("DOMException"), READONLY);
    let constant = Attributes { writable: false, enumerable: true, configurable: false };
    for (_, code, name) in CODES {
        define(&ctor, name, Value::Number(code as f64), constant);
        define(&prototype, name, Value::Number(code as f64), constant);
    }
    Value::Object(ctor)
}

// ---------------------------------------------------------------------------------------------------------------
// Signals

/// One `abort` listener of a signal.
pub struct Listener {
    pub id: u64,
    /// The function, or the object whose `handleEvent` is called; `onabort`'s is replaced in place.
    pub listener: RefCell<Value>,
    pub once: bool,
    pub capture: bool,
    /// The entry behind the signal's `onabort`.
    pub onabort: bool,
    pub removed: Cell<bool>,
    /// The signal of `addEventListener`'s `signal` option: once it aborts the listener is gone.
    pub signal: Option<Obj>,
}

/// An `AbortSignal`'s state (upstream `AbortSignalObj`).
pub struct SignalData {
    pub aborted: Cell<bool>,
    pub reason: RefCell<Value>,
    pub onabort: RefCell<Value>,
    pub listeners: RefCell<Vec<Rc<Listener>>>,
    next_listener: Cell<u64>,
    /// The signals an `AbortSignal.any` composite follows, and the composites that follow this one.
    pub sources: RefCell<Vec<Obj>>,
    pub dependents: RefCell<Vec<Obj>>,
    /// Listeners elsewhere that were added with `{ signal: this }`: the signal they are on and their id.
    pub removals: RefCell<Vec<(Obj, u64)>>,
    /// `AbortSignal.timeout`: its deadline in epoch milliseconds, the first turn it may fire at, and the session
    /// cell that made it.
    pub timeout_at: Cell<Option<f64>>,
    pub ready_turn: Cell<u64>,
    pub cell_tag: Cell<u32>,
    /// Among the timers the clock fires by itself (it has a listener, or crossed to the host).
    pub watched: Cell<bool>,
    /// The host's side of it, once it crossed.
    pub host: RefCell<Option<HostSignal>>,
}

impl SignalData {
    fn new() -> SignalData {
        SignalData {
            aborted: Cell::new(false),
            reason: RefCell::new(Value::Undefined),
            onabort: RefCell::new(Value::Null),
            listeners: RefCell::new(Vec::new()),
            next_listener: Cell::new(0),
            sources: RefCell::new(Vec::new()),
            dependents: RefCell::new(Vec::new()),
            removals: RefCell::new(Vec::new()),
            timeout_at: Cell::new(None),
            ready_turn: Cell::new(0),
            cell_tag: Cell::new(0),
            watched: Cell::new(false),
            host: RefCell::new(None),
        }
    }

    /// Takes everything that refers to other objects, so cycles between signals are released.
    pub fn teardown(&self) -> Box<dyn std::any::Any> {
        Box::new((
            std::mem::take(&mut *self.reason.borrow_mut()),
            std::mem::replace(&mut *self.onabort.borrow_mut(), Value::Null),
            std::mem::take(&mut *self.listeners.borrow_mut()),
            std::mem::take(&mut *self.sources.borrow_mut()),
            std::mem::take(&mut *self.dependents.borrow_mut()),
            std::mem::take(&mut *self.removals.borrow_mut()),
        ))
    }

    /// What a saved session keeps of it.
    pub(crate) fn saved(&self) -> SavedSignal {
        SavedSignal {
            aborted: self.aborted.get(),
            reason: self.reason.borrow().clone(),
            onabort: self.onabort.borrow().clone(),
            listeners: self.listeners.borrow().iter().filter(|entry| !entry.removed.get()).cloned().collect(),
            next_listener: self.next_listener.get(),
            sources: self.sources.borrow().clone(),
            dependents: self.dependents.borrow().clone(),
            removals: self.removals.borrow().clone(),
            timeout_at: self.timeout_at.get(),
            ready_turn: self.ready_turn.get(),
            cell_tag: self.cell_tag.get(),
        }
    }

    /// Puts back what a saved session kept. A timeout that has not fired keeps its deadline.
    pub(crate) fn restore(&self, rt: &Rt, saved: SavedSignal) {
        self.aborted.set(saved.aborted);
        *self.reason.borrow_mut() = saved.reason;
        *self.onabort.borrow_mut() = saved.onabort;
        *self.listeners.borrow_mut() = saved.listeners;
        self.next_listener.set(saved.next_listener);
        *self.sources.borrow_mut() = saved.sources;
        *self.dependents.borrow_mut() = saved.dependents;
        *self.removals.borrow_mut() = saved.removals;
        self.timeout_at.set(saved.timeout_at.filter(|_| !saved.aborted));
        self.ready_turn.set(saved.ready_turn);
        self.cell_tag.set(saved.cell_tag);
        if let Some(deadline) = self.timeout_at.get() {
            rt.timers.arm(rt, deadline);
        }
    }

    fn has_listeners(&self) -> bool {
        !self.listeners.borrow().is_empty()
    }
}

/// A signal as a saved session keeps it.
pub(crate) struct SavedSignal {
    pub aborted: bool,
    pub reason: Value,
    pub onabort: Value,
    pub listeners: Vec<Rc<Listener>>,
    pub next_listener: u64,
    pub sources: Vec<Obj>,
    pub dependents: Vec<Obj>,
    pub removals: Vec<(Obj, u64)>,
    pub timeout_at: Option<f64>,
    pub ready_turn: u64,
    pub cell_tag: u32,
}

/// A signal with no prototype yet, for a saved session to fill in.
pub(crate) fn blank_signal() -> Obj {
    Obj::new(None, ObjKind::AbortSignal(Rc::new(SignalData::new())))
}

/// A signal's state.
pub fn signal_data(o: &Obj) -> Option<&Rc<SignalData>> {
    match o.kind() {
        ObjKind::AbortSignal(data) => Some(data),
        _ => None,
    }
}

fn data(o: &Obj) -> &Rc<SignalData> {
    signal_data(o).expect("an AbortSignal")
}

fn new_signal(rt: &Rt) -> Obj {
    Obj::new(Some(rt.builtins.abort_signal.clone()), ObjKind::AbortSignal(Rc::new(SignalData::new())))
}

fn is_expired(rt: &Rt, signal: &SignalData) -> bool {
    !signal.aborted.get()
        && signal.timeout_at.get().is_some_and(|at| rt.timers.turn.get() >= signal.ready_turn.get() && rt.timers.now.get() >= at)
}

fn remove_listener(signal: &SignalData, id: u64) {
    let removed = {
        let mut listeners = signal.listeners.borrow_mut();
        listeners.iter().position(|entry| entry.id == id).map(|at| listeners.remove(at))
    };
    if let Some(entry) = removed {
        entry.removed.set(true);
        if entry.onabort {
            *signal.onabort.borrow_mut() = Value::Null;
        }
    }
}

/// Aborts `signal` and every `AbortSignal.any` composite that follows it with `reason` before any listener runs,
/// removes the listeners tied to them with `{ signal }`, takes them off the clock and aborts their host sides.
/// Returns the newly aborted signals in dispatch order (none when `signal` was already aborted).
pub fn abort_signal(rt: &Rt, signal: &Obj, reason: Option<Value>) -> Vec<Obj> {
    if data(signal).aborted.get() {
        return Vec::new();
    }
    let reason = reason.unwrap_or_else(|| Value::Object(abort_error(rt)));
    let mut aborted = Vec::new();
    let mut queue = vec![signal.clone()];
    let mut at = 0;
    while at < queue.len() {
        let current = queue[at].clone();
        at += 1;
        let state = data(&current);
        if state.aborted.get() {
            continue;
        }
        state.aborted.set(true);
        *state.reason.borrow_mut() = reason.clone();
        state.timeout_at.set(None);
        state.ready_turn.set(0);
        if state.watched.replace(false) {
            rt.timers.unwatch(&current);
        }
        let dependents = std::mem::take(&mut *state.dependents.borrow_mut());
        queue.extend(dependents.into_iter().filter(|dependent| !data(dependent).aborted.get()));
        state.sources.borrow_mut().clear();
        aborted.push(current);
    }
    for current in &aborted {
        let removals = std::mem::take(&mut *data(current).removals.borrow_mut());
        for (target, id) in removals {
            remove_listener(data(&target), id);
        }
    }
    for current in &aborted {
        abort_host(rt, current);
    }
    aborted
}

/// Aborts `signal` now if its deadline passed by the latest turn (or the earliest such signal among those an
/// `AbortSignal.any` composite follows), and queues its listeners. Returns whether `signal` is aborted.
pub fn check_expired(rt: &Rt, signal: &Obj) -> bool {
    if data(signal).aborted.get() {
        return true;
    }
    let mut earliest: Option<(f64, Obj)> = None;
    let mut seen: Vec<usize> = Vec::new();
    let mut stack = vec![signal.clone()];
    while let Some(current) = stack.pop() {
        if seen.contains(&current.addr()) {
            continue;
        }
        seen.push(current.addr());
        let state = data(&current);
        if state.aborted.get() {
            continue;
        }
        if is_expired(rt, state) {
            let at = state.timeout_at.get().unwrap_or(0.0);
            if earliest.as_ref().is_none_or(|(best, _)| at < *best) {
                earliest = Some((at, current.clone()));
            }
        }
        stack.extend(state.sources.borrow().iter().cloned());
    }
    let Some((_, earliest)) = earliest else { return false };
    fire(rt, &earliest);
    data(signal).aborted.get()
}

// A timeout signal's time has come: it aborts with a TimeoutError, and its listeners run in a job of its cell.
fn fire(rt: &Rt, signal: &Obj) {
    let tag = data(signal).cell_tag.get();
    let aborted = abort_signal(rt, signal, Some(Value::Object(timeout_error(rt))));
    if aborted.iter().any(|item| data(item).has_listeners()) {
        rt.runner.enqueue_for(tag, move || {
            let rt = crate::interp::rt();
            let task = rt.clone();
            rt.runner.spawn(Box::pin(async move {
                let _ = dispatch(&task, aborted, Site::default()).await;
            }));
        });
    }
}

/// Puts `signal` and every timeout signal it follows on the clock.
fn watch_tree(rt: &Rt, signal: &Obj) {
    let mut seen: Vec<usize> = Vec::new();
    let mut stack = vec![signal.clone()];
    while let Some(current) = stack.pop() {
        let state = data(&current);
        if state.aborted.get() || seen.contains(&current.addr()) {
            continue;
        }
        seen.push(current.addr());
        if state.timeout_at.get().is_some() {
            rt.timers.watch(&current);
        }
        stack.extend(state.sources.borrow().iter().cloned());
    }
}

/// Whether `signal`, or a composite that follows it, has a listener that would run when it aborts.
fn has_vm_listener(rt: &Rt, signal: &Obj) -> bool {
    let mut seen: Vec<usize> = Vec::new();
    let mut stack = vec![signal.clone()];
    while let Some(current) = stack.pop() {
        let state = data(&current);
        if state.aborted.get() || seen.contains(&current.addr()) {
            continue;
        }
        seen.push(current.addr());
        let listeners: Vec<Rc<Listener>> = state.listeners.borrow().clone();
        for entry in listeners {
            if entry.removed.get() {
                continue;
            }
            if entry.signal.as_ref().is_some_and(|tied| check_expired(rt, tied)) {
                remove_listener(state, entry.id);
                continue;
            }
            return true;
        }
        stack.extend(state.dependents.borrow().iter().cloned());
    }
    false
}

// The listener behind `id` as an abort event reaches it: none once it was removed or the signal it is tied to
// aborted; a `once` listener is removed as it is taken.
fn take_listener(rt: &Rt, signal: &Obj, id: u64) -> Option<Value> {
    let state = data(signal);
    let entry = state.listeners.borrow().iter().find(|entry| entry.id == id).cloned()?;
    if entry.removed.get() {
        return None;
    }
    if entry.signal.as_ref().is_some_and(|tied| check_expired(rt, tied)) {
        remove_listener(state, id);
        return None;
    }
    let listener = entry.listener.borrow().clone();
    if entry.once {
        entry.removed.set(true);
        state.listeners.borrow_mut().retain(|other| other.id != id);
    }
    Some(listener)
}

/// Delivers the `abort` event to the listeners each of `signals` had when its turn came (upstream's `dispatchAbort`):
/// one event object per signal, a function called with the signal as `this`, an object through its `handleEvent`.
/// A listener that throws is reported as a warning of the run, and the others still run.
pub async fn dispatch(rt: &Rt, signals: Vec<Obj>, site: Site) -> JsResult<()> {
    for signal in signals {
        let ids: Vec<u64> = data(&signal).listeners.borrow().iter().filter(|e| !e.removed.get()).map(|e| e.id).collect();
        if ids.is_empty() {
            continue;
        }
        let event = Obj::ordinary(&rt.builtins.object);
        define_data(&event, "type", Value::str("abort"));
        define_data(&event, "target", Value::Object(signal.clone()));
        define_data(&event, "currentTarget", Value::Object(signal.clone()));
        define_data(&event, "bubbles", Value::Bool(false));
        define_data(&event, "cancelable", Value::Bool(false));
        define_data(&event, "defaultPrevented", Value::Bool(false));
        define_data(&event, "isTrusted", Value::Bool(true));
        for id in ids {
            let Some(listener) = take_listener(rt, &signal, id) else { continue };
            let called = if listener.js_typeof() == "function" {
                call_value(rt, &listener, Value::Object(signal.clone()), vec![Value::Object(event.clone())], site).await
            } else {
                match &listener {
                    Value::Object(o) => match get_str(o, "handleEvent") {
                        Ok(handle) if handle.js_typeof() == "function" => {
                            call_value(rt, &handle, listener.clone(), vec![Value::Object(event.clone())], site).await
                        }
                        Ok(_) => Err(type_error("AbortSignal event listener object must have a callable handleEvent method.")),
                        Err(e) => Err(e),
                    },
                    _ => Ok(Value::Undefined),
                }
            };
            match called {
                Ok(_) => {}
                Err(Thrown::Interrupt) => return Err(Thrown::Interrupt),
                Err(error) => report(rt, error, site),
            }
        }
    }
    Ok(())
}

// What a listener threw, as a warning of the run: the diagnostic of that value thrown anew, as upstream's
// `scheduler.report` makes it.
fn report(rt: &Rt, error: Thrown, site: Site) {
    let error = locate(error, site.node);
    let value = materialize_at(rt, &error, site.node);
    rt.runner.report(normalize_error(&Thrown::value(value)));
}

// A program signal's reason as the host gets it; none (the host's own AbortError) when it can't cross.
fn host_reason(reason: &Value) -> HostValue {
    if reason.is_undefined() {
        return HostValue::abort_error();
    }
    let mut waiting = Vec::new();
    let copied = crate::interp::extensions::to_host(reason, "AbortSignal.reason", 0, &mut Default::default(), &mut waiting);
    match copied {
        Ok(Some(value)) if waiting.is_empty() => value,
        _ => HostValue::abort_error(),
    }
}

fn abort_host(_rt: &Rt, signal: &Obj) {
    let state = data(signal);
    let host = state.host.borrow().clone();
    if let Some(host) = host
        && !host.aborted()
    {
        let reason = state.reason.borrow().clone();
        host.abort(host_reason(&reason));
    }
}

/// The host's side of a program signal that crosses to it: the same one every time, aborted already when the signal
/// is, and otherwise aborted when the signal aborts (a timeout signal goes on the clock for that).
pub fn host_signal(rt: &Rt, signal: &Obj) -> HostSignal {
    let state = data(signal);
    let host = state.host.borrow_mut().get_or_insert_with(HostSignal::new).clone();
    if check_expired(rt, signal) {
        if !host.aborted() {
            let reason = state.reason.borrow().clone();
            host.abort(host_reason(&reason));
        }
    } else {
        watch_tree(rt, signal);
    }
    host
}

fn this_signal(this: &Value, name: &str) -> JsResult<Obj> {
    receiver(this, name, |o| matches!(o.kind(), ObjKind::AbortSignal(_)))
}

fn require_callback(value: &Value, name: &str) -> JsResult<()> {
    if is_supported_callback(value) {
        return Ok(());
    }
    Err(type_error(format!(
        "{name} cannot use this callable as a callback; wrap it in an arrow function, e.g. (value) => fn(value)."
    )))
}

fn set_onabort(rt: &Rt, signal: &Obj, value: Value) -> JsResult<()> {
    let state = data(signal);
    let existing = state.listeners.borrow().iter().find(|entry| entry.onabort && !entry.removed.get()).cloned();
    if value.js_typeof() != "function" {
        *state.onabort.borrow_mut() = Value::Null;
        if let Some(existing) = existing {
            remove_listener(state, existing.id);
        }
        return Ok(());
    }
    require_callback(&value, "AbortSignal.onabort")?;
    *state.onabort.borrow_mut() = value.clone();
    if let Some(existing) = existing {
        *existing.listener.borrow_mut() = value;
        return Ok(());
    }
    let already = check_expired(rt, signal);
    let id = state.next_listener.get();
    state.next_listener.set(id + 1);
    state.listeners.borrow_mut().push(Rc::new(Listener {
        id,
        listener: RefCell::new(value),
        once: false,
        capture: false,
        onabort: true,
        removed: Cell::new(false),
        signal: None,
    }));
    if !already {
        watch_tree(rt, signal);
    }
    Ok(())
}

// The event type as a string, and what the options argument says: `capture`, `once` and `signal`, read in that order.
async fn listener_arguments(rt: &Rt, args: &[Value], site: Site, adding: bool) -> JsResult<(String, bool, bool, Option<Obj>)> {
    let kind = match arg(args, 0) {
        Value::Object(_) => to_primitive_string(rt, &arg(args, 0), site).await?.to_rust(),
        other => coerce_to_string(&other).to_rust(),
    };
    let options = arg(args, 2);
    let (mut capture, mut once, mut tied) = (false, false, None);
    match &options {
        Value::Bool(b) => capture = *b,
        Value::Object(o) => {
            capture = get_str(o, "capture")?.truthy();
            if adding {
                once = get_str(o, "once")?.truthy();
                match get_str(o, "signal")? {
                    Value::Undefined => {}
                    Value::Object(s) if signal_data(&s).is_some() => tied = Some(s),
                    _ => return Err(type_error("addEventListener's signal option must be an AbortSignal.")),
                }
            }
        }
        Value::Undefined | Value::Null => {}
        other => capture = other.truthy(),
    }
    Ok((kind, capture, once, tied))
}

fn same_listener(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => Obj::ptr_eq(a, b),
        _ => false,
    }
}

async fn add_event_listener(rt: &Rt, this: Value, args: Vec<Value>, site: Site) -> JsResult<Value> {
    let target = this_signal(&this, "AbortSignal.prototype.addEventListener")?;
    if args.len() < 2 {
        return Err(type_error("AbortSignal.prototype.addEventListener requires 2 arguments."));
    }
    let (kind, capture, once, tied) = listener_arguments(rt, &args, site, true).await?;
    let listener = arg(&args, 1);
    if matches!(listener, Value::Undefined | Value::Null) {
        return Ok(Value::Undefined);
    }
    if listener.js_typeof() == "function" {
        require_callback(&listener, "AbortSignal.addEventListener")?;
    } else if !matches!(listener, Value::Object(_)) {
        return Err(type_error(
            "AbortSignal.prototype.addEventListener expects a function or an object with a handleEvent method.",
        ));
    }
    if kind != "abort" {
        return Ok(Value::Undefined);
    }
    if tied.as_ref().is_some_and(|tied| check_expired(rt, tied)) {
        return Ok(Value::Undefined);
    }
    let state = data(&target);
    let known = state.listeners.borrow().iter().any(|entry| {
        !entry.onabort && !entry.removed.get() && entry.capture == capture && same_listener(&entry.listener.borrow(), &listener)
    });
    if known {
        return Ok(Value::Undefined);
    }
    let already = check_expired(rt, &target);
    let id = state.next_listener.get();
    state.next_listener.set(id + 1);
    state.listeners.borrow_mut().push(Rc::new(Listener {
        id,
        listener: RefCell::new(listener),
        once,
        capture,
        onabort: false,
        removed: Cell::new(false),
        signal: tied.clone(),
    }));
    if let Some(tied) = tied {
        data(&tied).removals.borrow_mut().push((target.clone(), id));
    }
    if !already {
        watch_tree(rt, &target);
    }
    Ok(Value::Undefined)
}

async fn remove_event_listener(rt: &Rt, this: Value, args: Vec<Value>, site: Site) -> JsResult<Value> {
    let target = this_signal(&this, "AbortSignal.prototype.removeEventListener")?;
    if args.len() < 2 {
        return Err(type_error("AbortSignal.prototype.removeEventListener requires 2 arguments."));
    }
    let (kind, capture, _, _) = listener_arguments(rt, &args, site, false).await?;
    let listener = arg(&args, 1);
    if matches!(listener, Value::Undefined | Value::Null) {
        return Ok(Value::Undefined);
    }
    if listener.js_typeof() != "function" && !matches!(listener, Value::Object(_)) {
        return Err(type_error(
            "AbortSignal.prototype.removeEventListener expects a function or an object with a handleEvent method.",
        ));
    }
    if kind != "abort" {
        return Ok(Value::Undefined);
    }
    let state = data(&target);
    let found = state
        .listeners
        .borrow()
        .iter()
        .find(|entry| {
            !entry.onabort && !entry.removed.get() && entry.capture == capture && same_listener(&entry.listener.borrow(), &listener)
        })
        .map(|entry| entry.id);
    if let Some(id) = found {
        remove_listener(state, id);
    }
    Ok(Value::Undefined)
}

const NOT_SIGNALS: &str = "AbortSignal.any expects an iterable of AbortSignal values.";

async fn any(rt: &Rt, iterable: Value, site: Site) -> JsResult<Value> {
    if matches!(iterable, Value::Undefined | Value::Null) {
        return Err(type_error(NOT_SIGNALS));
    }
    let Some(cursor) = iteration::iterate(rt, &iterable, site.node, site).await? else {
        return Err(type_error(NOT_SIGNALS));
    };
    // The whole iterable is read before any item is looked at.
    let mut items = Vec::new();
    loop {
        let step = cursor.next().await?;
        if step.done {
            break;
        }
        items.push(step.value);
    }
    let mut signals = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Value::Object(o) if signal_data(&o).is_some() => signals.push(o),
            _ => return Err(type_error(NOT_SIGNALS)),
        }
    }
    let composite = new_signal(rt);
    for source in &signals {
        if check_expired(rt, source) {
            let state = data(&composite);
            state.aborted.set(true);
            *state.reason.borrow_mut() = data(source).reason.borrow().clone();
            return Ok(Value::Object(composite));
        }
    }
    let mut unique: Vec<usize> = Vec::new();
    for source in signals {
        if unique.contains(&source.addr()) {
            continue;
        }
        unique.push(source.addr());
        data(&source).dependents.borrow_mut().push(composite.clone());
        data(&composite).sources.borrow_mut().push(source);
    }
    Ok(Value::Object(composite))
}

const MAX_SAFE_INTEGER: f64 = 9007199254740991.0;

async fn timeout(rt: &Rt, args: Vec<Value>, site: Site) -> JsResult<Value> {
    if args.is_empty() {
        return Err(type_error("AbortSignal.timeout requires 1 argument."));
    }
    let raw = match arg(&args, 0) {
        value @ Value::Object(_) => to_primitive(rt, &value, Hint::Number, site).await?,
        other => other,
    };
    // `Number(value)`, which takes a BigInt too.
    let value = match raw {
        Value::Number(n) => n,
        Value::BigInt(n) => crate::bigint::to_f64(&n),
        other => crate::interp::coerce::coerce_to_number(&other)?,
    };
    let delay = value.trunc();
    if !value.is_finite() || !(0.0..=MAX_SAFE_INTEGER).contains(&delay) {
        return Err(type_error(format!(
            "AbortSignal.timeout delay {} is outside the range [0, 9007199254740991].",
            crate::number::to_string(value)
        )));
    }
    let signal = new_signal(rt);
    let state = data(&signal);
    let deadline = crate::stdlib::date::now() + delay;
    state.timeout_at.set(Some(deadline));
    state.ready_turn.set(rt.timers.turn.get() + 1);
    state.cell_tag.set(crate::interp::runner::tag());
    rt.timers.arm(rt, deadline);
    Ok(Value::Object(signal))
}

fn illegal_constructor() -> Thrown {
    type_error("Illegal constructor: AbortSignal cannot be constructed directly.")
}

/// The `AbortSignal` global: not constructible, with the static helpers `abort`, `timeout` and `any`.
pub fn abort_signal_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let proto = b.abort_signal.clone();
    let ctor = constructor(
        &b.function,
        &proto,
        "AbortSignal",
        0,
        NativeFn {
            call: Rc::new(|_, _, _, _| NResult::err(illegal_constructor())),
            construct: Some(Rc::new(|_, _, _, _| NResult::err(illegal_constructor()))),
            callback: true,
        },
    );
    define_accessor(
        &proto,
        "aborted",
        Some(Rc::new(|this: &Value| {
            let signal = this_signal(this, "get AbortSignal.prototype.aborted")?;
            Ok(Value::Bool(check_expired(&crate::interp::rt(), &signal)))
        })),
        None,
    );
    define_accessor(
        &proto,
        "reason",
        Some(Rc::new(|this: &Value| {
            let signal = this_signal(this, "get AbortSignal.prototype.reason")?;
            check_expired(&crate::interp::rt(), &signal);
            Ok(data(&signal).reason.borrow().clone())
        })),
        None,
    );
    define_accessor(
        &proto,
        "onabort",
        Some(Rc::new(|this: &Value| {
            let signal = this_signal(this, "get AbortSignal.prototype.onabort")?;
            Ok(data(&signal).onabort.borrow().clone())
        })),
        Some(Rc::new(|this: &Value, value: Value| {
            let signal = this_signal(this, "set AbortSignal.prototype.onabort")?;
            set_onabort(&crate::interp::rt(), &signal, value)
        })),
    );
    methods(
        &b.function,
        &proto,
        vec![
            method("throwIfAborted", 0, |rt, _, this, _| {
                NResult::Ready(this_signal(&this, "AbortSignal.prototype.throwIfAborted").and_then(|signal| {
                    if check_expired(rt, &signal) {
                        return Err(Thrown::value(data(&signal).reason.borrow().clone()));
                    }
                    Ok(Value::Undefined)
                }))
            }),
            method("addEventListener", 2, |rt, site, this, args| {
                let rt = rt.clone();
                NResult::future(async move { add_event_listener(&rt, this, args, site).await })
            }),
            method("removeEventListener", 2, |rt, site, this, args| {
                let rt = rt.clone();
                NResult::future(async move { remove_event_listener(&rt, this, args, site).await })
            }),
        ],
    );
    define(&proto, Sym::ToStringTag, Value::str("AbortSignal"), READONLY);
    methods(
        &b.function,
        &ctor,
        vec![
            method("abort", 0, |rt, _, _, args| {
                let signal = new_signal(rt);
                let state = data(&signal);
                state.aborted.set(true);
                *state.reason.borrow_mut() = match arg(&args, 0) {
                    Value::Undefined => Value::Object(abort_error(rt)),
                    reason => reason,
                };
                NResult::ok(Value::Object(signal))
            }),
            method("timeout", 1, |rt, site, _, args| {
                let rt = rt.clone();
                NResult::future(async move { timeout(&rt, args, site).await })
            }),
            method("any", 1, |rt, site, _, args| {
                if args.is_empty() {
                    return NResult::err(type_error("AbortSignal.any requires 1 argument."));
                }
                let rt = rt.clone();
                NResult::future(async move { any(&rt, arg(&args, 0), site).await })
            }),
        ],
    );
    Value::Object(ctor)
}

/// The `AbortController` global.
pub fn abort_controller_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let proto = b.abort_controller.clone();
    let fallback = proto.clone();
    let ctor = constructor(
        &b.function,
        &proto,
        "AbortController",
        0,
        NativeFn {
            call: requires_new("AbortController"),
            construct: Some(Rc::new(move |rt, _, _, new_target| {
                let proto = prototype_from(&new_target, &fallback);
                NResult::ok(Value::Object(Obj::new(Some(proto), ObjKind::AbortController(new_signal(rt)))))
            })),
            callback: true,
        },
    );
    let this_controller = |this: &Value, name: &str| -> JsResult<Obj> {
        let controller = receiver(this, name, |o| matches!(o.kind(), ObjKind::AbortController(_)))?;
        match controller.kind() {
            ObjKind::AbortController(signal) => Ok(signal.clone()),
            _ => unreachable!("checked by the receiver"),
        }
    };
    define_accessor(
        &proto,
        "signal",
        Some(Rc::new(move |this: &Value| this_controller(this, "get AbortController.prototype.signal").map(Value::Object))),
        None,
    );
    methods(
        &b.function,
        &proto,
        vec![method("abort", 0, move |rt, site, this, args| {
            let signal = match this_controller(&this, "AbortController.prototype.abort") {
                Ok(signal) => signal,
                Err(e) => return NResult::err(e),
            };
            let reason = match arg(&args, 0) {
                Value::Undefined => None,
                reason => Some(reason),
            };
            let aborted = abort_signal(rt, &signal, reason);
            if !aborted.iter().any(|item| data(item).has_listeners()) {
                return NResult::ok(Value::Undefined);
            }
            // The listeners run before `abort()` returns.
            let rt = rt.clone();
            NResult::future(async move {
                dispatch(&rt, aborted, site).await?;
                Ok(Value::Undefined)
            })
        })],
    );
    define(&proto, Sym::ToStringTag, Value::str("AbortController"), READONLY);
    Value::Object(ctor)
}

/// What the console shows for a signal or a controller: `AbortSignal { aborted: true, reason: ... }`. It shows the
/// state as it is, without looking at the clock.
pub fn inspect(o: &Obj, item: &mut dyn FnMut(&Value) -> String) -> Option<String> {
    match o.kind() {
        ObjKind::AbortSignal(state) => Some(if state.aborted.get() {
            let reason = state.reason.borrow().clone();
            format!("AbortSignal {{ aborted: true, reason: {} }}", item(&reason))
        } else {
            "AbortSignal { aborted: false }".to_string()
        }),
        ObjKind::AbortController(signal) => Some(format!("AbortController {{ signal: {} }}", item(&Value::Object(signal.clone())))),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The clock

/// How long a program runs before its next turn (upstream's `SLICE_MS`).
const SLICE: Duration = Duration::from_millis(1);

/// The clock of one runtime (upstream's `vm.turn`, `vm.timerNow` and `vm.timers`).
#[derive(Default)]
pub struct Timers {
    /// How many turns there were, and the wall-clock time (epoch milliseconds) the latest one saw.
    pub turn: Cell<u64>,
    pub now: Cell<f64>,
    /// The timeout signals a turn fires by itself, in the order they were put on the clock.
    watched: RefCell<Vec<Obj>>,
    /// The deadlines no turn has passed yet. A turn is only taken (and recorded) once one of them has come.
    pending: RefCell<Vec<f64>>,
    /// When the program last stopped or had a turn.
    slice: Cell<Option<Instant>>,
}

/// Wall-clock time in epoch milliseconds, as `Date.now()` rounds it.
fn wall_clock() -> f64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_millis() as f64,
        Err(e) => -(e.duration().as_millis() as f64),
    }
}

impl Timers {
    fn watch(&self, signal: &Obj) {
        let state = data(signal);
        if state.aborted.get() || state.timeout_at.get().is_none() || state.watched.replace(true) {
            return;
        }
        self.watched.borrow_mut().push(signal.clone());
    }

    fn unwatch(&self, signal: &Obj) {
        self.watched.borrow_mut().retain(|other| !Obj::ptr_eq(other, signal));
    }

    fn arm(&self, rt: &Rt, deadline: f64) {
        self.pending.borrow_mut().push(deadline);
        if self.slice.get().is_none() {
            self.slice.set(Some(Instant::now()));
        }
        rt.interrupt.timers.set(true);
    }

    /// Whether any timeout signal is still to come.
    pub fn armed(&self) -> bool {
        !self.pending.borrow().is_empty()
    }

    /// Whether a timer on the clock has a listener that could wake a program that waits on nothing else.
    pub fn observable(&self, rt: &Rt) -> bool {
        let watched: Vec<Obj> = self.watched.borrow().clone();
        watched.iter().any(|signal| {
            let state = data(signal);
            !state.aborted.get() && state.timeout_at.get().is_some() && has_vm_listener(rt, signal)
        })
    }

    /// When to wake a waiting program for its next timer: the earliest deadline on the clock (only of signals with
    /// a listener when no host work is running).
    pub fn next_deadline(&self, rt: &Rt, host_active: bool) -> Option<Instant> {
        let watched: Vec<Obj> = self.watched.borrow().clone();
        let mut earliest: Option<f64> = None;
        for signal in &watched {
            let state = data(signal);
            let Some(at) = state.timeout_at.get().filter(|_| !state.aborted.get()) else { continue };
            if !host_active && !has_vm_listener(rt, signal) {
                continue;
            }
            if earliest.is_none_or(|best| at < best) {
                earliest = Some(at);
            }
        }
        let wait = (earliest? - wall_clock()).max(0.0);
        // `Date.now()` rounds down, so the deadline is only seen a millisecond's fraction later.
        Some(Instant::now() + Duration::from_millis(wait.min(86_400_000.0) as u64 + 1))
    }

    /// Forgets the timers of session cell `tag` (it ended).
    pub fn cancel_tag(&self, tag: u32) {
        self.watched.borrow_mut().retain(|signal| {
            let state = data(signal);
            if state.cell_tag.get() == tag {
                state.watched.set(false);
                return false;
            }
            true
        });
    }

    /// Takes everything off the clock (the run ended).
    pub fn clear(&self) {
        for signal in std::mem::take(&mut *self.watched.borrow_mut()) {
            data(&signal).watched.set(false);
        }
        self.pending.borrow_mut().clear();
    }

    // A turn at wall-clock time `now`: the timers on the clock whose time has come abort, earliest first.
    fn apply(&self, rt: &Rt, turn: u64, now: f64) {
        self.turn.set(turn);
        if now > self.now.get() {
            self.now.set(now);
        }
        let now = self.now.get();
        self.pending.borrow_mut().retain(|deadline| *deadline > now);
        let watched = std::mem::take(&mut *self.watched.borrow_mut());
        let (mut due, mut kept) = (Vec::new(), Vec::new());
        for signal in watched {
            let state = data(&signal);
            let Some(at) = state.timeout_at.get().filter(|_| !state.aborted.get()) else {
                state.watched.set(false);
                continue;
            };
            if turn >= state.ready_turn.get() && now >= at {
                state.watched.set(false);
                due.push((at, signal));
            } else {
                kept.push(signal);
            }
        }
        // Signals put on the clock while this turn ran stay there.
        kept.extend(std::mem::take(&mut *self.watched.borrow_mut()));
        *self.watched.borrow_mut() = kept;
        due.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, signal) in due {
            if !data(&signal).aborted.get() {
                fire(rt, &signal);
            }
        }
    }
}

/// The place of the runtime's cell `tag` in its program: the steps the running cell has counted, or what another
/// cell published when it last stopped.
fn position(rt: &Rt, tag: u32, recorder: &crate::replay::Recorder) -> u64 {
    if tag == crate::interp::runner::tag() { rt.interrupt.counter.get() } else { recorder.steps() }
}

// A live turn, when a deadline has come and no cell is still replaying its recording up to here: it is recorded in
// every cell's recording at that cell's own place (`running` is true while the active cell is in the middle of a job).
fn live_turn(rt: &Rt, running: bool) -> bool {
    let timers = &rt.timers;
    if !timers.armed() {
        return false;
    }
    let active = crate::interp::runner::tag();
    let recorders: Vec<(u32, std::sync::Arc<crate::replay::Recorder>)> =
        rt.recorders.borrow().iter().map(|(tag, recorder)| (*tag, recorder.clone())).collect();
    for (tag, recorder) in &recorders {
        let idle = !(running && *tag == active);
        if !recorder.live(position(rt, *tag, recorder), idle) {
            return false;
        }
    }
    let now = wall_clock();
    if !timers.pending.borrow().iter().any(|deadline| *deadline <= now) {
        return false;
    }
    let turn = timers.turn.get() + 1;
    for (tag, recorder) in &recorders {
        let idle = !(running && *tag == active);
        recorder.record_turn(crate::replay::Turn { at: position(rt, *tag, recorder), idle, now, turn });
    }
    timers.apply(rt, turn, now);
    true
}

// The turns cell `tag`'s recording has at its place, taken as they were: `running` for those in the middle of a job.
fn recorded_turns(rt: &Rt, tag: u32, running: bool) -> bool {
    let Some(recorder) = rt.recorders.borrow().get(&tag).cloned() else { return false };
    let at = position(rt, tag, &recorder);
    let mut taken = false;
    while let Some(turn) = recorder.take_turn(at, !running) {
        taken = true;
        // Another cell's recording may have brought the same turn already.
        if turn.turn > rt.timers.turn.get() {
            rt.timers.apply(rt, turn.turn, turn.now);
        }
    }
    taken
}

/// In the middle of a job, each time the step counter reaches a multiple of 256: the turn the recording has here,
/// or a live one once the program ran a slice without stopping.
pub fn step(rt: &Rt) {
    let tag = crate::interp::runner::tag();
    if let Some(recorder) = rt.recorders.borrow().get(&tag) {
        recorder.publish(rt.interrupt.counter.get());
    }
    if recorded_turns(rt, tag, true) {
        return;
    }
    let timers = &rt.timers;
    if !timers.armed() {
        return;
    }
    let now = Instant::now();
    if timers.slice.get().is_some_and(|start| now.duration_since(start) < SLICE) {
        return;
    }
    timers.slice.set(Some(now));
    live_turn(rt, true);
}

/// After a job waited for a blocking host call: a step of its own, and the turn that follows the wait.
pub fn after_block(rt: &Rt) {
    // The step is counted whether or not the clock is in use, so a place means the same in a run and its re-run.
    rt.interrupt.counter.set(rt.interrupt.counter.get() + 1);
    if !rt.interrupt.timers.get() {
        return;
    }
    let tag = crate::interp::runner::tag();
    if let Some(recorder) = rt.recorders.borrow().get(&tag) {
        recorder.publish(rt.interrupt.counter.get());
    }
    if recorded_turns(rt, tag, true) {
        return;
    }
    rt.timers.slice.set(Some(Instant::now()));
    live_turn(rt, true);
}

/// Before a job of cell `tag` starts, and while it has none: the turns its recording has between its jobs here.
pub fn between_jobs(rt: &Rt, tag: u32) -> bool {
    if !rt.interrupt.timers.get() {
        return false;
    }
    recorded_turns(rt, tag, false)
}

/// A job of the running cell starts: one step.
pub fn job_started(rt: &Rt) {
    let n = rt.interrupt.counter.get() + 1;
    rt.interrupt.counter.set(n);
    if let Some(recorder) = rt.recorders.borrow().get(&crate::interp::runner::tag()) {
        recorder.publish(n);
    }
}

/// The program woke from waiting (on host work, or on its next timer), or a session starts a cell: a turn.
pub fn woke(rt: &Rt) -> bool {
    if !rt.timers.armed() {
        return false;
    }
    rt.timers.slice.set(Some(Instant::now()));
    live_turn(rt, false)
}
