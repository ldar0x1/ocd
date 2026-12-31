//! What a Code Mode run changed with opencode 2.7.0's move to the `psychoscript` package 0.22.0, beyond the TypeScript
//! parser (`tests/parser_typescript.rs`):
//!
//! - `DOMException` as a global: its constructor, names and legacy codes, its place under `Error`, subclasses,
//!   `structuredClone`, and how the console and a failed run show one;
//! - `AbortController` and `AbortSignal`: `abort`, `reason`, `throwIfAborted`, `onabort`, `addEventListener` with
//!   `once`, `capture` and `signal`, `removeEventListener`, the event a listener gets, the order listeners run in,
//!   and a listener that throws becoming a warning of the run;
//! - `AbortSignal.abort`, `AbortSignal.any` and `AbortSignal.timeout`: when a timeout is seen to pass, a program
//!   that waits on nothing but a timeout's listener, and the stall message when nothing can wake it;
//! - the boundaries: a signal crossing to a host function (and aborting there with the reason copied), a
//!   DOMException crossing both ways, and what cannot cross;
//! - the two messages for a template literal an unescaped backtick closed early, and TypeScript at run time.
//!
//! `tests/recorder/cases-2.7.0.ts` regenerates the recording, run against 2.7.0's `packages/codemode` with `TZ=UTC`,
//! in the runtime of `language::runtime_2_7_0`. Every result must be identical, except the cases with a `gap` note.
//! The programs that depend on time only return what happened, not how long it took, and wait far longer than the
//! timeouts they set, so a slow machine sees the same outcome.

mod common;
#[path = "common/language.rs"]
mod language;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn results_match_psychoscript_0_22_0() {
    language::check_in("psychoscript-0.22.0.json", language::runtime_2_7_0()).await;
}
