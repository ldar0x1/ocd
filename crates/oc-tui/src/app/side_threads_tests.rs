//! `/btw` side threads (`side_threads`, opencode 2.7.0, #69799): the panel docked and full screen, its keys and its
//! clicks, the picker, the footer's chip, the lists a thread stays out of, the selection that stays with it and the
//! `handoff` permission. Checked against captures of the 2.7.0 binary; `sidetui270` compares the two in a pty.

use super::catchup225_tests::{Handler, Log, drive_until, flow};
use super::tests::{app, render, render_buf, session};
use super::*;
use crate::keymap::Stroke;
use crate::ui::dialog::Body;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use serde_json::json;
use std::sync::Arc;

const MAIN: &str = "ses_test";
const SIDE: &str = "ses_side";

fn joined(lines: &[String]) -> String {
    lines.join("\n")
}

fn ctrl(key: &str) -> Stroke {
    Stroke { ctrl: true, ..Stroke::key(key) }
}

fn leader(a: &mut App, key: &str) {
    a.on_key(ctrl("x"));
    a.on_key(Stroke::key(key));
}

fn typed(a: &mut App, text: &str) {
    for c in text.chars() {
        a.on_key(if c == ' ' { Stroke::key("space") } else { Stroke::key(&c.to_string()) });
    }
}

fn click(a: &mut App, x: u16, y: u16) {
    for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
        a.on_mouse(MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE });
    }
}

/// Where `text` starts on the screen (its last occurrence in the first row that has it).
fn at(lines: &[String], text: &str) -> (u16, u16) {
    let y = lines.iter().position(|l| l.contains(text)).unwrap_or_else(|| panic!("no {text:?} in\n{}", joined(lines)));
    let x = crate::util::locale::width(&lines[y][..lines[y].rfind(text).unwrap()]);
    (x as u16, y as u16)
}

fn thread(id: &str, title: &str, updated: i64) -> SessionInfo {
    serde_json::from_value(json!({
        "id": id, "title": title, "agent": "build", "projectID": "global",
        "model": { "id": "claude-sonnet", "providerID": "anthropic" },
        "fork": { "sessionID": MAIN },
        "location": { "directory": "/work/proj" }, "time": { "created": updated, "updated": updated },
    }))
    .unwrap()
}

/// The thread's transcript: two messages copied from the main session, the notice, then its own.
fn messages() -> Vec<Message> {
    serde_json::from_value(json!([
        { "id": "msg_c1", "type": "user", "text": "Copied prompt", "time": { "created": 10 } },
        { "id": "msg_c2", "type": "assistant", "agent": "build", "finish": "stop", "time": { "created": 11, "completed": 12 },
          "content": [{ "type": "text", "text": "Copied answer" }] },
        { "id": "msg_n", "type": "synthetic", "text": "<side-thread/>", "description": "/btw side thread", "metadata": { "notice": "side-thread" }, "time": { "created": 13 } },
        { "id": "msg_q", "type": "user", "text": "why is that?", "time": { "created": 14 } },
        { "id": "msg_a", "type": "assistant", "agent": "build", "finish": "stop", "time": { "created": 15, "completed": 16 },
          "content": [{ "type": "text", "text": "Because of the cache." }] },
    ]))
    .unwrap()
}

/// A session with the flag on and one side thread the store knows.
fn ready(a: &mut App) {
    session(a);
    a.store.location_mut("/work/proj").flags = Some([("side_threads".to_string(), true)].into());
    add_thread(a, SIDE, "why is that?", 20);
}

fn add_thread(a: &mut App, id: &str, title: &str, updated: i64) {
    a.store.remember_side(MAIN, thread(id, title, updated));
    a.store.messages.insert(id.into(), messages());
    a.store.message_cursor.insert(id.into(), None);
}

fn event(kind: &str, data: serde_json::Value) -> Event {
    Event { id: format!("evt_{}", crate::util::id_body(false)), created: 1, kind: kind.into(), data, ..Default::default() }
}

fn run(a: &mut App, id: &str, on: bool) {
    a.on_event(event(if on { "session.execution.started" } else { "session.execution.succeeded" }, json!({ "sessionID": id })));
}

fn ask_permission(a: &mut App, sid: &str, id: &str, action: &str, message: &str) {
    a.on_event(event(
        "permission.asked",
        json!({ "id": id, "sessionID": sid, "action": action, "resources": ["*"], "metadata": { "message": message, "required": true } }),
    ));
}

fn footer(a: &mut App) -> String {
    render(a, 160, 36).into_iter().rev().find(|l| l.contains("commands")).unwrap_or_default()
}

/// The open select dialog's rows: (title, value).
fn rows(a: &App) -> Vec<(String, String)> {
    match a.dialogs.last().map(|d| &d.body) {
        Some(Body::Select(s)) => s.options.iter().map(|o| (o.title.clone(), o.value.clone())).collect(),
        _ => vec![],
    }
}

// ---- the thread's view ----------------------------------------------------------------------------------------------

// session-rows.test.ts: "locates the side-thread notice separating copied history from the thread's own messages".
#[test]
fn a_threads_own_messages_start_after_its_notice() {
    let mut a = app();
    ready(&mut a);
    assert_eq!(a.store.side_notice(SIDE), Some(2));
    assert_eq!(a.store.side_notice(MAIN), None);
    let shown: Vec<&str> = a.store.shown_messages(SIDE).iter().map(|m| m.id.as_str()).collect();
    assert_eq!(shown, ["msg_q", "msg_a"]);
    a.store.messages.get_mut(SIDE).unwrap().truncate(2);
    assert_eq!(a.store.side_notice(SIDE), None);
    // Older pages are read until the notice is in hand, and not past it: what is older is copied.
    a.store.message_cursor.insert(SIDE.into(), Some("older".into()));
    assert!(a.store.has_more_history(SIDE));
    a.store.messages.insert(SIDE.into(), messages());
    assert!(!a.store.has_more_history(SIDE));
    a.fetch_older(SIDE);
    assert_eq!(a.store.message_cursor.get(SIDE), Some(&Some("older".to_string())));
}

#[test]
fn a_thread_opens_docked_beside_its_session() {
    let mut a = app();
    ready(&mut a);
    a.open_thread(MAIN, SIDE);
    assert_eq!(a.session_id(), Some(MAIN));
    assert_eq!(a.side_open(), Some(SIDE));
    assert!(a.panel_has_focus());
    let lines = render(&mut a, 160, 36);
    let screen = joined(&lines);
    // Half of 160 columns each, the header one row down at the pane's padding.
    assert_eq!(at(&lines, "/btw · why is that?"), (82, 1), "{screen}");
    assert!(lines[1].ends_with("⤢ esc close"), "{screen}");
    assert_eq!(crate::util::locale::width(&lines[1]), 158, "{screen}");
    assert!(lines[3].trim_start_matches(|c| c != '─').starts_with("──") && lines[3].contains(" context from main "), "{screen}");
    assert!(!screen.contains("Copied") && !screen.contains("/btw side thread"), "{screen}");
    assert!(screen.contains("Because of the cache."), "{screen}");
    assert!(lines.iter().any(|l| l.contains("Ask a follow-up… \"Tell the main agent to…\"")), "{screen}");
    // The thread's prompt is `/btw`'s; the docked footer leaves the location, the usage and the hints to the session.
    let y = lines.iter().position(|l| l.contains("/btw · Claude Sonnet")).unwrap_or_else(|| panic!("{screen}"));
    let foot: String = lines[y + 2].chars().skip(80).collect();
    assert_eq!(foot.trim(), "", "{screen}");
    assert!(lines[y + 2].contains("ctrl+p commands"), "{screen}");
    // No sidebar beside a panel, and no `/btw` chip for the thread on screen.
    assert!(!lines[y + 2].contains("/btw"), "{screen}");
    // Colours: the panel's raised surface, cards one step off it, the third categorical colour.
    let t = a.theme().clone();
    let buf = render_buf(&mut a, 160, 36);
    assert_eq!(buf[(80, 0)].bg, t.background.raised.base.tui());
    let (x, row) = at(&lines, "why is that?");
    assert_eq!(buf[(82, 1)].fg, a.side_color(&t).tui());
    assert_eq!((x, row), (89, 1));
    let card = (row + 1..36).find(|y| lines[*y as usize].contains("why is that?")).unwrap();
    assert_eq!(buf[(90, card)].bg, t.dec(t.background.raised.base).tui());
    assert_eq!(buf[(82, y as u16)].fg, a.side_color(&t).tui());
    // The session's own prompt reads as muted.
    assert_eq!(buf[(2, y as u16)].fg, t.border.tui());
}

#[test]
fn a_narrow_terminal_shows_the_thread_full_screen() {
    let mut a = app();
    ready(&mut a);
    a.open_thread(MAIN, SIDE);
    let lines = render(&mut a, 100, 36);
    let screen = joined(&lines);
    assert!(lines[0].starts_with("  ┃ /btw from Fix parser bug"), "{screen}");
    // There is no room to dock it, so no toggle.
    assert!(lines[0].ends_with(" esc close") && !lines[0].contains('⤡'), "{screen}");
    assert!(lines[2].contains(" context from main "), "{screen}");
    assert!(!screen.contains("I fixed the"), "{screen}");
    // Full screen the prompt has its whole footer, without the agent hint (the agent is fixed).
    assert!(screen.contains("ctrl+p commands") && !screen.contains(" agents"), "{screen}");
    assert!(!a.run_command("btw.toggle_fullscreen", None));
    // Leader+left goes back, also while the thread runs.
    run(&mut a, SIDE, true);
    leader(&mut a, "left");
    assert_eq!(a.side_open(), None);
    assert_eq!(a.session_id(), Some(MAIN));
}

// ---- keys and the mouse ---------------------------------------------------------------------------------------------

#[test]
fn keys_go_to_the_focused_view_and_each_keeps_its_prompt() {
    let mut a = app();
    ready(&mut a);
    a.open_thread(MAIN, SIDE);
    let _ = render(&mut a, 160, 36);
    typed(&mut a, "ask more");
    assert_eq!(a.editor.text, "");
    assert_eq!(a.side.as_ref().unwrap().editor.text, "ask more");
    leader(&mut a, "left");
    typed(&mut a, "main text");
    a.paste(" pasted");
    assert_eq!(a.editor.text, "main text pasted");
    // Escape in the session leaves the thread open.
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.side_open(), Some(SIDE));
    leader(&mut a, "right");
    a.paste(" now");
    assert_eq!(a.side.as_ref().unwrap().editor.text, "ask more now");
    // Escape in the idle thread closes the panel; both prompts keep their text, and the thread its own on reopening.
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.side_open(), None);
    assert!(a.side.is_none() && !a.right_focus);
    assert_eq!(a.editor.text, "main text pasted");
    a.open_thread(MAIN, SIDE);
    assert_eq!(a.side.as_ref().unwrap().editor.text, "ask more now");
}

#[test]
fn escape_interrupts_a_running_thread_and_goes_back_once_it_is_idle() {
    let mut a = app();
    ready(&mut a);
    a.open_thread(MAIN, SIDE);
    run(&mut a, SIDE, true);
    let lines = render(&mut a, 160, 36);
    let screen = joined(&lines);
    assert!(lines[1].ends_with("⤢ ctrl+x ← main ×"), "{screen}");
    assert!(screen.contains("[⋯] esc interrupt"), "{screen}");
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.side_open(), Some(SIDE));
    let armed = joined(&render(&mut a, 160, 36));
    assert!(armed.contains("esc again to interrupt"), "{armed}");
    // Only the thread's interrupt is armed, and it disarms when the thread's run stops.
    assert_eq!(a.interrupt, 0);
    run(&mut a, SIDE, false);
    assert!(!joined(&render(&mut a, 160, 36)).contains("interrupt"));
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.side_open(), None);
}

#[test]
fn escape_in_a_thread_closes_what_is_open_in_it_first() {
    let mut a = app();
    ready(&mut a);
    a.config.set("experimental.session-find", Some(json!(true)));
    a.open_thread(MAIN, SIDE);
    let _ = render(&mut a, 160, 36);
    // The slash popup.
    typed(&mut a, "/");
    assert!(joined(&render(&mut a, 160, 36)).contains("/"));
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.side_open(), Some(SIDE));
    a.on_key(Stroke::key("backspace"));
    // Shell mode.
    typed(&mut a, "!");
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.side_open(), Some(SIDE));
    // Find belongs to the view that opened it.
    a.in_side(|a| a.find_open());
    assert!(a.find.is_none());
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.side_open(), Some(SIDE));
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.side_open(), None);
}

#[test]
fn clicks_reach_the_view_under_the_pointer() {
    let mut a = app();
    ready(&mut a);
    a.open_thread(MAIN, SIDE);
    let lines = render(&mut a, 160, 36);
    // A press on the session only moves the focus there, whatever is under it.
    let user = at(&lines, "Fix the bug in parser.ts");
    click(&mut a, user.0, user.1);
    assert!(a.dialogs.is_empty() && !a.right_focus);
    // The next one is a click.
    let _ = render(&mut a, 160, 36);
    click(&mut a, user.0, user.1);
    assert_eq!(a.dialogs.len(), 1);
    a.dialogs.clear();
    // A click in the thread focuses it and counts.
    let lines = render(&mut a, 160, 36);
    let y = lines.iter().rposition(|l| l.contains("why is that?")).unwrap() as u16;
    click(&mut a, 90, y);
    assert!(a.right_focus && a.dialogs.len() == 1);
    a.dialogs.clear();
    // The header: full screen and back, the picker, close.
    let lines = render(&mut a, 160, 36);
    let (x, y) = at(&lines, "⤢");
    click(&mut a, x, y);
    assert!(a.panel_fullscreen());
    let lines = render(&mut a, 160, 36);
    assert!(lines[0].starts_with("  ┃ /btw from Fix parser bug") && lines[0].ends_with("⤡ esc close"), "{}", joined(&lines));
    let (x, y) = at(&lines, "⤡");
    click(&mut a, x, y);
    assert!(!a.panel_fullscreen() && a.side_open() == Some(SIDE));
    let lines = render(&mut a, 160, 36);
    let (x, y) = at(&lines, "/btw · why");
    click(&mut a, x, y);
    assert_eq!(a.dialogs.last().map(|d| d.purpose.as_str()), Some(super::side::PURPOSE));
    a.dialogs.clear();
    let lines = render(&mut a, 160, 36);
    let (x, y) = at(&lines, "esc close");
    click(&mut a, x, y);
    assert_eq!(a.side_open(), None);
}

#[test]
fn the_wheel_scrolls_the_transcript_under_the_pointer() {
    let mut a = app();
    ready(&mut a);
    let long = (0..80).map(|i| format!("- row {i}")).collect::<Vec<_>>().join("\n");
    a.store.messages.get_mut(SIDE).unwrap()[4] = serde_json::from_value(json!({
        "id": "msg_a", "type": "assistant", "agent": "build", "finish": "stop", "time": { "created": 15, "completed": 16 },
        "content": [{ "type": "text", "text": long }]
    }))
    .unwrap();
    a.open_thread(MAIN, SIDE);
    for _ in 0..3 {
        let _ = render(&mut a, 160, 36);
    }
    a.on_mouse(MouseEvent { kind: MouseEventKind::ScrollUp, column: 120, row: 10, modifiers: KeyModifiers::NONE });
    assert!(a.views[SIDE].scroll_from_bottom > 0);
    assert_eq!(a.views.get(MAIN).map_or(0, |v| v.scroll_from_bottom), 0);
}

// Settings, tabs, the sidebar and terminals are the routed session's; the palette offers the panel's commands.
#[test]
fn frame_commands_act_on_the_routed_session() {
    let mut a = app();
    ready(&mut a);
    assert!(!a.commands().iter().any(|c| c.id.starts_with("btw.")));
    a.open_thread(MAIN, SIDE);
    let _ = render(&mut a, 160, 36);
    let titles = |a: &App| a.commands().iter().filter(|c| c.id.starts_with("btw.")).map(|c| c.title.clone()).collect::<Vec<_>>();
    assert_eq!(titles(&a), ["Close /btw side thread", "Expand /btw side thread"]);
    a.in_focus(|a| a.run_command("btw.toggle_fullscreen", None));
    assert_eq!(titles(&a), ["Close /btw side thread", "Dock /btw side thread"]);
    a.in_focus(|a| a.run_command("btw.toggle_fullscreen", None));
    a.in_focus(|a| a.run_command("session.sidebar.toggle", None));
    assert_eq!(a.side_open(), None);
    assert!(a.view(MAIN).sidebar_open == Some(true));
    a.open_thread(MAIN, SIDE);
    a.in_focus(|a| a.run_command("session.new", None));
    assert_eq!(a.route, Route::Home);
    assert!(a.side.is_none() && a.side_scope.is_none() && a.panel.is_none());
}

// ---- `/btw`, the picker and the chip --------------------------------------------------------------------------------

fn server() -> Handler {
    Arc::new(|method: &str, path: &str| {
        let info = |id: &str, title: &str| {
            json!({ "id": id, "title": title, "agent": "build", "projectID": "global", "fork": { "sessionID": MAIN },
                    "model": { "id": "claude-sonnet", "providerID": "anthropic" },
                    "location": { "directory": "/work/proj" }, "time": { "created": 30, "updated": 30 } })
        };
        match (method, path) {
            ("POST", "/api/experimental/session/ses_test/side") => (200, json!({ "data": info("ses_new", "and now?") })),
            ("GET", "/api/experimental/session/ses_test/side") => (200, json!({ "data": [info("ses_listed", "asked before")] })),
            ("GET", "/api/experimental/session/ses_fork/side/metadata") => (200, json!({ "data": { "mainSessionID": MAIN } })),
            ("GET", p) if p.starts_with("/api/session/ses_") && !p[13..].contains('/') => (200, json!({ "data": info(&p[13..], "a thread") })),
            _ => (200, json!({ "data": null })),
        }
    })
}

async fn with_server() -> (App, tokio::sync::mpsc::UnboundedReceiver<AppMsg>, Log) {
    let (mut a, rx, log) = flow(server()).await;
    ready(&mut a);
    (a, rx, log)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_question_opens_a_thread_when_its_server_made_it() {
    let (mut a, mut rx, log) = with_server().await;
    typed(&mut a, "/btw and now?");
    a.on_key(Stroke::key("return"));
    assert_eq!(a.btw_pending, 1);
    assert!(footer(&mut a).contains("⋯ /btw  "), "{}", footer(&mut a));
    drive_until(&mut a, &mut rx, 10000, |a| a.btw_pending == 0).await;
    assert_eq!(a.side_open(), Some("ses_new"));
    assert_eq!(a.store.side_parent("ses_new"), Some(MAIN));
    let asked = log.0.lock().unwrap().iter().find(|(m, p, _)| m == "POST" && p.ends_with("/side")).map(|(_, _, b)| b.clone());
    assert_eq!(asked, Some(json!({ "question": "and now?" })));
    assert!(!log.calls().iter().any(|c| c.ends_with("/generate")));
    // From a thread `/btw` asks the main session again.
    a.in_focus(|a| a.run_command("session.aside", Some(" once more ".into())));
    drive_until(&mut a, &mut rx, 10000, |a| a.btw_pending == 0).await;
    let asked: Vec<String> = log.0.lock().unwrap().iter().filter(|(m, p, _)| m == "POST" && p == "/api/experimental/session/ses_test/side").map(|(_, _, b)| b["question"].as_str().unwrap().to_string()).collect();
    assert_eq!(asked, ["and now?", "once more"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_made_after_leaving_its_session_stays_closed() {
    let (mut a, mut rx, _) = with_server().await;
    a.run_command("session.aside", Some("and now?".into()));
    a.navigate(Route::Home);
    drive_until(&mut a, &mut rx, 10000, |a| a.btw_pending == 0).await;
    assert_eq!(a.route, Route::Home);
    assert!(a.side.is_none() && a.store.side_parent("ses_new") == Some(MAIN));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_picker_lists_opens_and_deletes_threads() {
    let (mut a, mut rx, log) = with_server().await;
    a.run_command("session.aside", Some("  ".into()));
    assert_eq!(rows(&a), [("New question…".into(), "new".into()), ("why is that?".into(), SIDE.into())]);
    // The threads asked before this terminal started join, newest first.
    drive_until(&mut a, &mut rx, 10000, |a| a.store.side_parent("ses_listed").is_some()).await;
    let lines = render(&mut a, 120, 50);
    let screen = joined(&lines);
    for text in ["Search side questions", "Ask", "New question…", "Side questions", "asked before", "why is that?", "delete ctrl+d"] {
        assert!(screen.contains(text), "{text}\n{screen}");
    }
    assert_eq!(rows(&a).iter().map(|r| r.1.as_str()).collect::<Vec<_>>(), ["new", "ses_listed", SIDE]);
    // Ctrl+D on `New question…` does nothing; on a thread it asks first, and a move calls it off.
    let ctrl_d = ctrl("d");
    a.on_key(ctrl_d.clone());
    a.on_key(Stroke::key("down"));
    a.on_key(Stroke::key("down"));
    a.on_key(ctrl_d.clone());
    let screen = joined(&render(&mut a, 120, 50));
    assert!(screen.contains("Press ctrl+d again to confirm") && !screen.contains("why is that?"), "{screen}");
    a.on_key(Stroke::key("up"));
    let screen = joined(&render(&mut a, 120, 50));
    assert!(screen.contains("why is that?") && !screen.contains("again to confirm"), "{screen}");
    // Enter opens; deleting the open thread closes its panel first.
    a.on_key(Stroke::key("down"));
    a.on_key(Stroke::key("return"));
    assert!(a.dialogs.is_empty());
    assert_eq!(a.side_open(), Some(SIDE));
    a.in_focus(|a| a.run_command("session.aside", None));
    let _ = render(&mut a, 120, 50);
    assert!(matches!(a.dialogs.last().map(|d| &d.body), Some(Body::Select(s)) if s.current.as_deref() == Some(SIDE) && s.selected_value().as_deref() == Some(SIDE)));
    a.on_key(ctrl_d.clone());
    a.on_key(ctrl_d);
    assert_eq!(a.side_open(), None);
    drive_until(&mut a, &mut rx, 2000, |_| log.calls().contains(&format!("DELETE /api/session/{SIDE}"))).await;
    assert!(log.calls().contains(&format!("DELETE /api/session/{SIDE}")));
    a.on_event(event("session.deleted", json!({ "sessionID": SIDE })));
    let _ = render(&mut a, 120, 50);
    assert_eq!(rows(&a).len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_pickers_new_question_asks_in_a_prompt() {
    let (mut a, mut rx, _) = with_server().await;
    a.run_command("session.aside", None);
    a.on_key(Stroke::key("return"));
    assert!(matches!(a.dialogs.last().map(|d| &d.body), Some(Body::Prompt(p)) if p.title == "/btw" && p.placeholder == "Ask anything"));
    a.on_key(Stroke::key("return"));
    assert!(a.dialogs.is_empty() && a.btw_pending == 0);
    a.run_command("session.aside", None);
    a.on_key(Stroke::key("return"));
    typed(&mut a, "and now?");
    a.on_key(Stroke::key("return"));
    assert_eq!(a.btw_pending, 1);
    drive_until(&mut a, &mut rx, 10000, |a| a.btw_pending == 0).await;
    assert_eq!(a.side_open(), Some("ses_new"));
}

#[test]
fn the_chip_says_what_the_hidden_threads_are_doing() {
    use super::side::Chip;
    let mut a = app();
    session(&mut a);
    a.store.location_mut("/work/proj").flags = Some([("side_threads".to_string(), true)].into());
    assert_eq!(a.btw_chip(), None);
    add_thread(&mut a, SIDE, "why is that?", 20);
    assert_eq!(a.btw_chip(), Some(Chip::Threads(1)));
    assert!(footer(&mut a).contains(" /btw  12.3K"), "{}", footer(&mut a));
    add_thread(&mut a, "ses_two", "second", 21);
    assert!(footer(&mut a).contains(" /btw 2  12.3K"), "{}", footer(&mut a));
    // Running, then unread once it settles out of sight.
    run(&mut a, "ses_two", true);
    assert_eq!(a.btw_chip(), Some(Chip::Busy(1)));
    run(&mut a, "ses_two", false);
    assert_eq!(a.btw_chip(), Some(Chip::Unread(1)));
    assert!(footer(&mut a).contains("● /btw  "), "{}", footer(&mut a));
    // A thread that waits for an answer comes first.
    ask_permission(&mut a, SIDE, "per_1", "handoff", "Do it");
    assert_eq!(a.btw_chip(), Some(Chip::Attention(1)));
    assert!(footer(&mut a).contains("! /btw  "), "{}", footer(&mut a));
    // The chip lights up under the mouse, and a click opens the only thread that waits.
    let lines = render(&mut a, 160, 36);
    let (x, y) = at(&lines, "! /btw");
    a.on_mouse(MouseEvent { kind: MouseEventKind::Moved, column: x + 3, row: y, modifiers: KeyModifiers::NONE });
    let base = a.theme().text.base.tui();
    assert_eq!(render_buf(&mut a, 160, 36)[(x + 3, y)].fg, base);
    a.on_mouse(MouseEvent { kind: MouseEventKind::Moved, column: 1, row: 1, modifiers: KeyModifiers::NONE });
    assert_ne!(render_buf(&mut a, 160, 36)[(x + 3, y)].fg, base);
    click(&mut a, x, y);
    assert_eq!(a.side_open(), Some(SIDE));
    // The other thread is still unread behind it; seeing it clears that.
    assert_eq!(a.btw_chip(), Some(Chip::Unread(1)));
    a.open_thread(MAIN, "ses_two");
    assert_eq!(a.btw_chip(), Some(Chip::Attention(1)));
    a.close_panel();
    a.store.permissions.clear();
    // Two idle threads: the picker.
    let lines = render(&mut a, 160, 36);
    let (x, y) = at(&lines, "/btw 2");
    click(&mut a, x, y);
    assert_eq!(a.dialogs.last().map(|d| d.purpose.as_str()), Some(super::side::PURPOSE));
    // A thread itself has no chip.
    a.dialogs.clear();
    a.navigate(Route::Session(SIDE.into()));
    assert_eq!(a.btw_chip(), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_visited_session_loads_its_threads_once_and_only_with_the_flag() {
    let (mut a, mut rx, log) = flow(server()).await;
    session(&mut a);
    let lists = |log: &Log| log.calls().iter().filter(|c| c.ends_with("/ses_test/side")).count();
    for _ in 0..3 {
        a.tick();
    }
    drive_until(&mut a, &mut rx, 300, |_| false).await;
    assert_eq!(lists(&log), 0);
    a.store.location_mut("/work/proj").flags = Some([("side_threads".to_string(), true)].into());
    for _ in 0..3 {
        a.tick();
    }
    drive_until(&mut a, &mut rx, 10000, |a| a.store.side_parent("ses_listed").is_some()).await;
    a.tick();
    drive_until(&mut a, &mut rx, 300, |_| false).await;
    assert_eq!(lists(&log), 1);
    assert!(footer(&mut a).contains("/btw"));
}

// ---- a thread opened by its ID --------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_routed_directly_goes_back_to_its_main_session() {
    let (mut a, mut rx, _) = flow(server()).await;
    session(&mut a);
    a.config.set("tabs.mode", Some(json!("on")));
    a.navigate(Route::Session("ses_fork".into()));
    a.store.remember(thread("ses_fork", "a fork", 40));
    a.store.messages.insert("ses_fork".into(), messages());
    assert!(a.tabs.contains(&"ses_fork".to_string()));
    a.tick();
    drive_until(&mut a, &mut rx, 10000, |a| a.store.side_parent("ses_fork").is_some()).await;
    // It shares its main session's tab.
    assert!(!a.tabs.contains(&"ses_fork".to_string()) && a.tabs.contains(&MAIN.to_string()), "{:?}", a.tabs);
    let screen = joined(&render(&mut a, 100, 36));
    assert!(screen.contains("┃ /btw from Fix parser bug") && screen.contains("esc back"), "{screen}");
    assert!(!screen.contains('⤢') && !screen.contains('⤡'), "{screen}");
    a.store.active.insert("ses_fork".into(), true);
    assert!(joined(&render(&mut a, 100, 36)).contains("× back"));
    a.store.active.clear();
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.session_id(), Some(MAIN));
}

// ---- lists, selection, permissions ----------------------------------------------------------------------------------

#[test]
fn threads_stay_out_of_the_session_lists() {
    let mut a = app();
    ready(&mut a);
    a.pins.pinned = vec![SIDE.into(), MAIN.into()];
    assert_eq!(a.session_slots(), [MAIN]);
    a.run_command("session.list", None);
    a.dialog_outcome(crate::ui::dialog::Outcome::Action("key:ctrl+a".into(), None));
    a.refresh_session_list();
    let listed: Vec<String> = rows(&a).into_iter().map(|r| r.1).collect();
    assert!(listed.contains(&MAIN.to_string()) && !listed.contains(&SIDE.to_string()), "{listed:?}");
    a.dialogs.clear();
    a.open_open_dialog();
    let listed: Vec<String> = rows(&a).into_iter().map(|r| r.1).collect();
    assert!(!listed.iter().any(|v| v.contains(SIDE)), "{listed:?}");
    // A prompt queued in a thread pulses no tab, and its work is not its main session's.
    assert_eq!(a.store.tab_root(SIDE), MAIN);
    assert_eq!(a.store.root(SIDE), SIDE);
}

// local-selection.test.tsx: "focused side thread isolates model and variant changes and keeps its agent fixed".
#[test]
fn a_threads_model_is_its_own_and_its_agent_is_fixed() {
    let mut a = app();
    ready(&mut a);
    a.open_thread(MAIN, SIDE);
    let _ = render(&mut a, 160, 36);
    let recent = a.models.recent.clone();
    a.in_focus(|a| a.set_agent("plan"));
    a.in_focus(|a| a.run_command("agent.cycle", None));
    let agent = |a: &mut App| a.in_side(|a| a.current_agent().map(|x| x.id));
    assert_eq!(agent(&mut a).as_deref(), Some("build"));
    assert_eq!(a.current_agent().map(|x| x.id).as_deref(), Some("build"));
    let second = ModelRef { provider_id: "anthropic".into(), id: "second".into(), variant: Some("high".into()) };
    a.in_focus(|a| a.set_model(second.clone(), true));
    assert_eq!(a.in_side(|a| a.current_model()).map(|m| m.id).as_deref(), Some("second"));
    assert_eq!(a.in_side(|a| a.current_variant()).as_deref(), Some("high"));
    assert_eq!(a.current_model().map(|m| m.id).as_deref(), Some("claude-sonnet"));
    assert_eq!(a.models.recent, recent);
    assert_eq!(a.models.variant("anthropic/second"), None);
    // Unfocused, the same commands are the session's.
    leader(&mut a, "left");
    a.in_focus(|a| a.set_agent("plan"));
    assert_eq!(a.current_agent().map(|x| x.id).as_deref(), Some("plan"));
    assert_eq!(agent(&mut a).as_deref(), Some("build"));
}

// permission.test.ts: the `handoff` presentation, in the thread that asks.
#[test]
fn a_handoff_asks_in_its_thread_with_the_message() {
    let mut a = app();
    ready(&mut a);
    a.open_thread(MAIN, SIDE);
    ask_permission(&mut a, SIDE, "per_1", "handoff", "Add a 5-minute TTL.\nKeep the LRU cap.");
    let lines = render(&mut a, 160, 36);
    let screen = joined(&lines);
    for text in ["Permission required", "→ Send to main agent", "Add a 5-minute TTL.", "Keep the LRU cap."] {
        assert!(at(&lines, text).0 > 80, "{text}\n{screen}");
    }
    assert!(!screen.contains("· from"), "{screen}");
    // 80 columns are enough for one footer row; in a narrower pane the hints go below the buttons.
    let y = lines.iter().position(|l| l.contains("Allow once")).unwrap();
    assert!(lines[y].contains("confirm"), "{screen}");
    let lines = render(&mut a, 130, 36);
    let y = lines.iter().position(|l| l.contains("Allow once")).unwrap();
    assert!(!lines[y].contains("confirm") && lines[y + 2].contains("confirm"), "{}", joined(&lines));
    // Escape rejects here, it does not go back.
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.side_open(), Some(SIDE));
    // The session beside it asks nothing.
    assert!(a.active_permission().is_none());
}

#[test]
fn a_full_screen_thread_asks_for_its_main_session_too() {
    let mut a = app();
    ready(&mut a);
    ask_permission(&mut a, MAIN, "per_main", "edit", "");
    a.open_thread(MAIN, SIDE);
    let _ = render(&mut a, 160, 36);
    // Docked, the session beside the thread shows it.
    assert!(a.in_side(|a| a.active_permission()).is_none() && a.active_permission().is_some());
    a.toggle_panel_fullscreen();
    let screen = joined(&render(&mut a, 160, 36));
    assert!(screen.contains("△ Permission required · from Fix parser bug"), "{screen}");
}

// The message a thread handed over shows in the main session as a notice with the thread's title.
#[test]
fn a_hand_off_shows_as_a_notice_in_the_main_session() {
    let mut a = app();
    ready(&mut a);
    a.store.messages.get_mut(MAIN).unwrap().push(
        serde_json::from_value(json!({
            "id": "msg_h", "type": "synthetic", "text": "<btw/>", "description": "/btw · why is that?",
            "metadata": { "source": "btw", "sideID": SIDE }, "time": { "created": 80000 }
        }))
        .unwrap(),
    );
    let screen = joined(&render(&mut a, 120, 60));
    assert!(screen.contains("◈ /btw · why is that?"), "{screen}");
}

#[test]
fn a_deleted_thread_closes_its_panel_and_leaves_its_tab() {
    let mut a = app();
    ready(&mut a);
    a.open_thread(MAIN, SIDE);
    a.on_event(event("session.deleted", json!({ "sessionID": SIDE })));
    assert_eq!(a.side_open(), None);
    assert_eq!(a.session_id(), Some(MAIN));
    assert!(a.btw_chip().is_none());
}

// A thread another terminal opens is known by its event: an ordinary fork carries no mark.
#[test]
fn a_fork_event_says_whether_the_fork_is_a_side_thread() {
    let mut a = app();
    session(&mut a);
    a.store.location_mut("/work/proj").flags = Some([("side_threads".to_string(), true)].into());
    let fork = |id: &str, side: Option<serde_json::Value>| Event {
        metadata: side.map(|v| json!({ "sideThread": v })),
        ..event("session.forked", json!({ "sessionID": id, "parentID": MAIN }))
    };
    a.on_event(fork("ses_plain", None));
    a.on_event(fork("ses_odd", Some(json!("yes"))));
    a.on_event(fork(SIDE, Some(json!(true))));
    for id in ["ses_plain", "ses_odd", SIDE] {
        a.store.remember(thread(id, id, 20));
    }
    assert_eq!(a.store.side_parent(SIDE), Some(MAIN));
    for id in ["ses_plain", "ses_odd"] {
        assert!(a.store.side_parent(id).is_none() && !a.store.side_unknown(id), "{id}");
    }
    assert_eq!(a.store.side_threads(MAIN).iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), [SIDE]);
    a.on_event(event("session.renamed", json!({ "sessionID": SIDE, "title": "renamed" })));
    a.open_thread(MAIN, SIDE);
    assert!(joined(&render(&mut a, 160, 36)).contains("/btw · renamed"));
}

// With the flag off `/btw` is the one-off question, whatever threads exist.
#[test]
fn without_the_flag_btw_asks_once() {
    let mut a = app();
    session(&mut a);
    a.run_command("session.aside", None);
    assert!(matches!(a.dialogs.last().map(|d| (&d.body, d.purpose.as_str())), Some((Body::Prompt(_), "btw"))));
    a.dialogs.clear();
    a.navigate(Route::Home);
    a.run_command("session.aside", Some("why?".into()));
    assert_eq!(a.toast.as_ref().map(|t| t.message.as_str()), Some("Open a session first"));
}
