//! The 2.7.0 catch-up of the terminal UI: `Revert (keep files)` (#76246), the fork dialog and a staged revert
//! (#71885), stash titles (#67988), page and half-page scrolling (#69374), `/side`, the `/btw` text and chip (#76909,
//! #69819), math in reasoning and `/btw` answers (#71493), `@skill-id` typed mentions (#71331), the stale busy
//! indicator (#73288), the background subagent summary (#71540), `/connect` search terms (#75797) and the third
//! file-watcher switch (#69915). Flows run against a small mock server.

use super::catchup225_tests::{Handler, drive_until, flow};
use super::tests::{app, app_new_designs, render, render_buf, session};
use super::*;
use crate::keymap::Stroke;
use crate::state::PromptInfo;
use serde_json::{Value, json};
use std::sync::Arc;

fn joined(lines: &[String]) -> String {
    lines.join("\n")
}

fn contains(lines: &[String], needle: &str) -> bool {
    lines.iter().any(|l| l.contains(needle))
}

fn type_text(a: &mut App, text: &str) {
    for c in text.chars() {
        a.on_key(if c == ' ' { Stroke::key("space") } else { Stroke::key(&c.to_string()) });
    }
}

fn stage_routes() -> Handler {
    Arc::new(|method: &str, path: &str| match (method, path) {
        ("POST", p) if p.ends_with("/revert/stage") => (200, json!({ "data": { "messageID": "msg_1", "files": [] } })),
        _ => (200, json!({ "data": null })),
    })
}

fn staged(log: &super::catchup225_tests::Log) -> Vec<Value> {
    log.0.lock().unwrap().iter().filter(|(m, p, _)| m == "POST" && p.ends_with("/revert/stage")).map(|(_, _, body)| body.clone()).collect()
}

/// The top select dialog's rows: (title, value, description).
fn rows(a: &App) -> Vec<(String, String, String)> {
    match a.dialogs.last().map(|d| &d.body) {
        Some(crate::ui::dialog::Body::Select(s)) => s.options.iter().map(|o| (o.title.clone(), o.value.clone(), o.description.clone().unwrap_or_default())).collect(),
        _ => vec![],
    }
}

// ---- #76246: `Revert (keep files)` ----------------------------------------------------------------------------------

// dialog-message.tsx: the five actions, in upstream's order.
#[test]
fn message_actions_list_revert_keeping_files_third() {
    let mut a = app_new_designs();
    session(&mut a);
    a.on_click(crate::ui::text::Click::OpenMessage("msg_1".into()));
    let listed: Vec<(String, String)> = rows(&a).into_iter().map(|(t, _, d)| (t, d)).collect();
    let expected = [
        ("Jump to", "view message in session"),
        ("Revert", "undo messages and file changes"),
        ("Revert (keep files)", "undo messages only"),
        ("Copy", "message text to clipboard"),
        ("Fork", "create a new session"),
    ];
    assert_eq!(listed, expected.map(|(t, d)| (t.to_string(), d.to_string())));
    let screen = joined(&render(&mut a, 100, 30));
    assert!(screen.contains("Revert (keep files)") && screen.contains("undo messages only"), "{screen}");
}

// session-revert-keep-files.test.tsx: "Revert (keep files) stages with files: false and restores the prompt".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revert_keeping_files_stages_with_files_false_and_restores_the_prompt() {
    let (mut a, mut rx, log) = flow(stage_routes()).await;
    let sid = session(&mut a);
    a.on_click(crate::ui::text::Click::OpenMessage("msg_1".into()));
    assert!(rows(&a).iter().any(|r| r.2 == "undo messages only"));
    type_text(&mut a, "keep files");
    let screen = joined(&render(&mut a, 100, 30));
    assert!(!screen.contains("Jump to") && screen.contains("Revert (keep files)"), "{screen}");
    a.on_key(Stroke::key("return"));
    assert!(a.dialogs.is_empty());
    drive_until(&mut a, &mut rx, 3000, |a| a.editor.text.contains("parser")).await;
    assert_eq!(staged(&log), [json!({ "messageID": "msg_1", "files": false })]);
    assert_eq!(log.calls().into_iter().filter(|c| c.starts_with("POST")).collect::<Vec<_>>(), [format!("POST /api/session/{sid}/revert/stage")]);
    assert_eq!(a.editor.text, "Fix the bug in parser.ts");
}

// "Revert stages with default file restore and restores the prompt": no `files` key at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revert_stages_with_the_default_file_restore() {
    let (mut a, mut rx, log) = flow(stage_routes()).await;
    session(&mut a);
    a.on_click(crate::ui::text::Click::OpenMessage("msg_1".into()));
    type_text(&mut a, "Revert");
    let screen = joined(&render(&mut a, 100, 30));
    assert!(!screen.contains("Jump to") && screen.contains("undo messages and file changes"), "{screen}");
    a.on_key(Stroke::key("return"));
    drive_until(&mut a, &mut rx, 3000, |a| a.editor.text.contains("parser")).await;
    assert_eq!(staged(&log), [json!({ "messageID": "msg_1" })]);
    assert_eq!(a.editor.text, "Fix the bug in parser.ts");
}

// "Revert (keep files) warns and sends no request while a file revert is pending".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revert_keeping_files_warns_while_a_file_revert_is_pending() {
    let (mut a, mut rx, log) = flow(stage_routes()).await;
    let sid = session(&mut a);
    let mut msgs = a.store.messages(&sid).to_vec();
    msgs.push(serde_json::from_value(json!({ "id": "msg_9", "type": "user", "text": "Follow up", "time": { "created": 80000 } })).unwrap());
    a.store.messages.insert(sid.clone(), msgs);
    a.store.sessions.get_mut(&sid).unwrap().revert = serde_json::from_value(json!({
        "messageID": "msg_9",
        "snapshot": "snap_1",
        "files": [{ "file": "a.ts", "status": "modified", "additions": 1, "deletions": 1, "patch": "" }],
    }))
    .unwrap();
    assert!(a.file_revert_pending(&sid));
    a.on_click(crate::ui::text::Click::OpenMessage("msg_1".into()));
    assert!(rows(&a).contains(&("Revert (keep files)".into(), "revert.keep-files".into(), "file revert pending".into())));
    assert!(joined(&render(&mut a, 100, 30)).contains("file revert pending"));
    type_text(&mut a, "keep files");
    a.on_key(Stroke::key("return"));
    assert!(a.dialogs.is_empty());
    let toast = a.toast.clone().unwrap();
    assert_eq!((toast.variant.as_str(), toast.message.as_str()), ("warning", "Replacing the pending revert would restore files. Send a message or run /redo first."));
    drive_until(&mut a, &mut rx, 150, |_| false).await;
    assert!(staged(&log).is_empty());
    assert_eq!(a.editor.text, "");
    // A staged revert without a snapshot or without files to restore is not in the way.
    for revert in [json!({ "messageID": "msg_9", "files": [{ "file": "a.ts" }] }), json!({ "messageID": "msg_9", "snapshot": "snap_1", "files": [] }), json!({ "messageID": "msg_9", "snapshot": "snap_1" })] {
        a.store.sessions.get_mut(&sid).unwrap().revert = serde_json::from_value(revert).unwrap();
        assert!(!a.file_revert_pending(&sid));
    }
}

// A failed stage: an error toast for 5 s, and the draft stays as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_revert_keeping_files_leaves_the_draft_alone() {
    let route: Handler = Arc::new(|_: &str, path: &str| {
        if path.ends_with("/revert/stage") {
            return (400, json!({ "_tag": "InvalidRequestError", "message": "cannot revert" }));
        }
        (200, json!({ "data": null }))
    });
    let (mut a, mut rx, _) = flow(route).await;
    let sid = session(&mut a);
    a.revert_message_with(&sid, "msg_1", Some(false));
    drive_until(&mut a, &mut rx, 3000, |a| a.toast.is_some()).await;
    let toast = a.toast.clone().unwrap();
    assert_eq!((toast.variant.as_str(), toast.message.as_str(), toast.duration), ("error", "cannot revert", 5000));
    assert_eq!(a.editor.text, "");
}

// ---- #71885: the fork dialog stops at a staged revert ---------------------------------------------------------------

fn three_prompts(a: &mut App) -> String {
    let sid = session(a);
    let msgs: Vec<Message> = serde_json::from_value(json!([
        { "id": "msg_a1", "type": "user", "text": "First prompt", "time": { "created": 1000 } },
        { "id": "msg_a2", "type": "assistant", "agent": "build", "content": [{ "type": "text", "text": "one" }], "finish": "stop", "time": { "created": 1100, "completed": 1200 } },
        { "id": "msg_b1", "type": "user", "text": "Second prompt", "time": { "created": 2000 } },
        { "id": "msg_b2", "type": "assistant", "agent": "build", "content": [{ "type": "text", "text": "two" }], "finish": "stop", "time": { "created": 2100, "completed": 2200 } },
        { "id": "msg_c1", "type": "user", "text": "Third prompt", "time": { "created": 3000 } },
    ]))
    .unwrap();
    a.store.messages.insert(sid.clone(), msgs);
    sid
}

#[test]
fn the_fork_dialog_lists_only_messages_before_a_staged_revert() {
    let mut a = app();
    let sid = three_prompts(&mut a);
    let titles = |a: &mut App| {
        a.dialogs.clear();
        a.open_fork(None);
        rows(a).into_iter().map(|(t, v, _)| (t, v)).collect::<Vec<_>>()
    };
    let all = [("Full session", "full"), ("Third prompt", "msg_c1"), ("Second prompt", "msg_b1"), ("First prompt", "msg_a1")].map(|(t, v)| (t.to_string(), v.to_string()));
    assert_eq!(titles(&mut a), all);
    // Messages from the staged revert on are hidden in the session, so they are not fork points either.
    a.store.sessions.get_mut(&sid).unwrap().revert = serde_json::from_value(json!({ "messageID": "msg_b1" })).unwrap();
    assert_eq!(titles(&mut a), [("Full session".to_string(), "full".to_string()), ("First prompt".to_string(), "msg_a1".to_string())]);
    let screen = joined(&render(&mut a, 100, 30));
    assert!(screen.contains("First prompt") && !screen.contains("Second prompt") && !screen.contains("Third prompt"), "{screen}");
    // "Full session" carries the current mark, as in upstream (its value and the dialog's current are both unset).
    let marked: Vec<bool> = match a.dialogs.last().map(|d| &d.body) {
        Some(crate::ui::dialog::Body::Select(s)) => s.options.iter().map(|o| o.current).collect(),
        _ => vec![],
    };
    assert_eq!(marked, [true, false]);
    let mut designed = app_new_designs();
    three_prompts(&mut designed);
    designed.open_fork(None);
    let screen = joined(&render(&mut designed, 100, 30));
    assert!(screen.contains("▪ Full session"), "{screen}");
    // A boundary that is not loaded hides nothing.
    a.store.sessions.get_mut(&sid).unwrap().revert = serde_json::from_value(json!({ "messageID": "msg_zz" })).unwrap();
    assert_eq!(titles(&mut a), all);
}

// ---- #67988: a stash entry is titled by its first non-blank line ----------------------------------------------------

// stash-preview.test.ts.
#[test]
fn stash_preview_uses_the_first_nonblank_line() {
    use super::commands::stash_preview;
    // "uses the first line"
    assert_eq!(stash_preview("Review payouts\nsecond line"), "Review payouts");
    // "skips leading empty and whitespace-only lines"
    assert_eq!(stash_preview("\nReview payouts"), "Review payouts");
    assert_eq!(stash_preview("    \nCheck the ledger"), "Check the ledger");
    assert_eq!(stash_preview("\r\n  \t \r\n  Check the ledger  \r\n"), "Check the ledger");
    // "is empty for an all-blank prompt"
    assert_eq!(stash_preview(" \n\t\n"), "");
    // "truncates the first nonblank line to 50 characters"
    assert_eq!(stash_preview(&format!("\n{}", "a".repeat(60))).chars().count(), 50);
}

#[test]
fn the_stash_dialog_titles_an_entry_that_starts_with_blank_lines() {
    let mut a = app();
    a.stash.push(PromptInfo { text: "\n\n  Review payouts\nsecond line".into(), ..PromptInfo::empty() }).unwrap();
    a.run_command("prompt.stash.list", None);
    let listed = rows(&a);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].0, "Review payouts");
    assert!(joined(&render(&mut a, 100, 30)).contains("Review payouts"));
}

// ---- #69374: a page is the transcript's height, a half page half of it ----------------------------------------------

// session-page-scroll.test.tsx: "page and half-page commands scroll by a page and half a page".
#[test]
fn page_and_half_page_commands_scroll_by_a_page_and_half_a_page() {
    let mut a = app();
    let sid = session(&mut a);
    let mut msgs = Vec::new();
    for turn in 0..20 {
        msgs.push(json!({ "id": format!("msg_{turn:06}_0"), "type": "user", "text": format!("Prompt {turn}"), "time": { "created": turn * 10 } }));
        msgs.push(json!({ "id": format!("msg_{turn:06}_1"), "type": "assistant", "agent": "build", "model": { "providerID": "fixture", "id": "fixture" }, "finish": "stop",
            "time": { "created": turn * 10 + 1, "completed": turn * 10 + 2 }, "content": [{ "type": "text", "text": format!("Answer {turn}") }] }));
    }
    a.store.messages.insert(sid.clone(), serde_json::from_value(Value::Array(msgs)).unwrap());
    let lines = render(&mut a, 100, 30);
    assert!(contains(&lines, "Answer 19"), "{}", joined(&lines));
    let page = a.transcript_rect.height as isize;
    assert!(page > 4 && (a.transcript_lines as isize) > page * 4, "page {page}, lines {}", a.transcript_lines);
    let step = |a: &mut App, command: &str| {
        let before = a.view(&sid).scroll_from_bottom as isize;
        assert!(a.run_command(command, None));
        let _ = render(a, 100, 30);
        a.view(&sid).scroll_from_bottom as isize - before
    };
    // Measured from the second page up, as upstream does (its first also clears the navigation slack).
    step(&mut a, "session.page.up");
    assert_eq!(step(&mut a, "session.page.up"), page);
    assert_eq!(step(&mut a, "session.page.down"), -page);
    assert_eq!(step(&mut a, "session.half.page.up"), page / 2);
    // On an odd height the scroll position's rounding makes the way down the larger half.
    assert_eq!(step(&mut a, "session.half.page.down"), -((page + 1) / 2));
    assert_eq!(a.transcript_rect.height as isize, page);
}

// ---- #76909, #69819: `/side`, the `/btw` description and chip -------------------------------------------------------

#[test]
fn btw_takes_the_side_alias_and_the_side_thread_description() {
    let mut a = app();
    session(&mut a);
    let c = a.commands().into_iter().find(|c| c.id == "session.aside").unwrap();
    assert_eq!((c.title.as_str(), c.slash, c.aliases.clone(), c.args), ("Ask a side question", Some("btw"), vec!["side"], true));
    assert_eq!(c.description.as_deref(), Some("Ask about the session in a side thread, without adding to the conversation"));
    // `/si` finds the command through its alias, and the row shows the new description.
    type_text(&mut a, "/si");
    let lines = render(&mut a, 120, 30);
    assert!(contains(&lines, "Ask about the session in a side thread, without adding to the conversation"), "{}", joined(&lines));
    assert!(lines.iter().any(|l| l.contains("/btw") || l.contains("/side")), "{}", joined(&lines));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn side_runs_the_side_question_and_the_footer_counts_pending_questions() {
    let hold = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let held = hold.clone();
    let route: Handler = Arc::new(move |method: &str, path: &str| {
        if method == "POST" && path.ends_with("/generate") {
            while held.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            return (200, json!({ "data": { "text": "Because $E=mc^2$." } }));
        }
        (200, json!({ "data": null }))
    });
    let (mut a, mut rx, log) = flow(route).await;
    let sid = session(&mut a);
    let footer = |a: &mut App| render(a, 100, 30).into_iter().rev().find(|l| l.contains("ctrl+p commands") || l.contains("/btw")).unwrap_or_default();
    assert!(!footer(&mut a).contains("/btw"));
    type_text(&mut a, "/side why?");
    a.on_key(Stroke::key("return"));
    assert_eq!(a.btw_pending, 1);
    assert_eq!(a.editor.text, "");
    // The chip sits before the footer's usage and hints, two cells apart, in the info colour.
    let row = footer(&mut a);
    assert!(row.contains("⋯ /btw  ") && !row.contains("/btw 1"), "{row}");
    let buf = render_buf(&mut a, 100, 30);
    let lines = render(&mut a, 100, 30);
    let y = lines.iter().rposition(|l| l.contains("⋯ /btw")).unwrap() as u16;
    let x = crate::util::locale::width(&lines[y as usize][..lines[y as usize].find("⋯ /btw").unwrap()]) as u16;
    let info = a.theme().text.feedback.info.base.tui();
    assert_eq!((buf[(x, y)].fg, buf[(x + 3, y)].fg), (info, info));
    assert!(a.animating());
    // A second question counts.
    a.run_command("session.aside", Some("and how?".into()));
    assert_eq!(a.btw_pending, 2);
    assert!(footer(&mut a).contains("⋯ /btw 2  "), "{}", footer(&mut a));
    // Not on Home: the chip belongs to a session's prompt.
    a.navigate(Route::Home);
    assert!(!joined(&render(&mut a, 100, 30)).contains("/btw"));
    a.navigate(Route::Session(sid.clone()));
    // With animations the spinner replaces the dots.
    a.config.set("animations", Some(json!(true)));
    let row = footer(&mut a);
    assert!(crate::ui::text::SPINNER_FRAMES.iter().any(|f| row.contains(&format!("{f} /btw 2"))), "{row}");
    a.config.set("animations", Some(json!(false)));
    // The answers arrive: the chip goes and the answer shows its math rendered (#71493).
    hold.store(false, std::sync::atomic::Ordering::SeqCst);
    drive_until(&mut a, &mut rx, 5000, |a| a.btw_pending == 0).await;
    assert_eq!(a.btw_pending, 0);
    assert_eq!(log.calls().iter().filter(|c| c.ends_with("/generate")).count(), 2);
    let screen = joined(&render(&mut a, 100, 30));
    assert!(screen.contains("/btw") && screen.contains("Because E = mc²."), "{screen}");
    a.dialogs.clear();
    assert!(!footer(&mut a).contains("/btw"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_side_question_clears_its_chip() {
    let route: Handler = Arc::new(|method: &str, path: &str| {
        if method == "POST" && path.ends_with("/generate") {
            return (500, json!({ "message": "no model" }));
        }
        (200, json!({ "data": null }))
    });
    let (mut a, mut rx, _) = flow(route).await;
    session(&mut a);
    a.run_command("session.aside", Some("why?".into()));
    assert_eq!(a.btw_pending, 1);
    drive_until(&mut a, &mut rx, 3000, |a| a.btw_pending == 0).await;
    assert_eq!(a.btw_pending, 0);
    assert_eq!(a.toast.as_ref().map(|t| t.variant.as_str()), Some("error"));
    assert!(a.dialogs.is_empty());
}

// `session.side.back` is in the released keybind table, but only a side thread uses it: escape in a session does what
// it did before.
#[test]
fn the_side_thread_back_keybind_does_nothing_outside_a_side_thread() {
    let mut a = app();
    let sid = session(&mut a);
    assert_eq!(a.keybinds.shortcut("session.side.back"), "escape");
    assert!(!a.commands().iter().any(|c| c.id == "session.side.back"));
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.session_id(), Some(sid.as_str()));
    assert!(a.dialogs.is_empty());
    // The model dialog's old usage key is unbound, and `/usage` is the way in.
    assert_eq!(a.keybinds.shortcut("model.dialog.usage"), "");
    assert!(a.commands().iter().any(|c| c.id == "usage.show" && c.slash == Some("usage")));
}

// ---- #71493: math in reasoning --------------------------------------------------------------------------------------

// reasoning-body.test.tsx: "reasoning renders inline and display math through plugin renderers".
#[test]
fn reasoning_renders_inline_and_display_math() {
    let mut a = app();
    a.config.set("session.verbosity", Some(json!("medium")));
    a.config.set("session.thinking", Some(json!("show")));
    let sid = session(&mut a);
    let msgs: Vec<Message> = serde_json::from_value(json!([
        { "id": "msg_1", "type": "user", "text": "Explain", "time": { "created": 1000 } },
        { "id": "msg_2", "type": "assistant", "agent": "build", "finish": "stop", "time": { "created": 1100, "completed": 5000 },
          "content": [
            { "type": "reasoning", "text": "Energy is $E=mc^2$.\n\n$$\na^2 + b^2 = c^2\n$$", "time": { "created": 1100, "completed": 3500 } },
            { "type": "text", "text": "Done." }
          ] },
    ]))
    .unwrap();
    a.store.messages.insert(sid, msgs);
    let rendered = joined(&render(&mut a, 80, 40));
    assert!(rendered.contains("Energy is E = mc²."), "{rendered}");
    assert!(rendered.contains("a² + b² = c²"), "{rendered}");
    assert!(!rendered.contains("$E=mc^2$") && !rendered.contains("a^2 + b^2 = c^2") && !rendered.contains("$$"), "{rendered}");
    // Source mode keeps the reasoning's Markdown source.
    a.config.set("session.markdown", Some(json!("source")));
    let source = joined(&render(&mut a, 80, 40));
    assert!(source.contains("$E=mc^2$") && source.contains("$$") && source.contains("a^2 + b^2 = c^2"), "{source}");
    assert!(!source.contains("a² + b² = c²"), "{source}");
    // Without the plugin, math stays text.
    a.config.set("session.markdown", Some(json!("rendered")));
    a.disabled_builtins.insert("opencode.latex".into());
    let plain = joined(&render(&mut a, 80, 40));
    assert!(plain.contains("$E=mc^2$") && !plain.contains("mc²"), "{plain}");
}

// The `/btw` answer draws inline math through the plugin as well (`Answer`'s `createInlineMath`).
#[test]
fn the_btw_answer_renders_inline_and_display_math() {
    let mut a = app();
    session(&mut a);
    let _ = render(&mut a, 100, 40);
    let d = super::commands::btw_answer(&a, "why?", "Energy is $E=mc^2$.\n\n$$\na^2 + b^2 = c^2\n$$", false);
    a.open_dialog(d);
    let screen = joined(&render(&mut a, 100, 40));
    assert!(screen.contains("Energy is E = mc².") && screen.contains("a² + b² = c²"), "{screen}");
    assert!(!screen.contains("$E=mc^2$"), "{screen}");
}

// ---- #71331: `@skill-id` typed without the popup --------------------------------------------------------------------

// mention.test.ts: "finds skills typed as @skill-id without the popup".
#[test]
fn finds_skills_typed_as_skill_id_without_the_popup() {
    use super::restore::typed_skill_mentions;
    let known = ["triage".to_string(), "audit".to_string()];
    let typed = |text: &str| typed_skill_mentions(&PromptInfo { text: text.into(), ..Default::default() }, &known);
    assert_eq!(typed("@triage https://example.com"), [json!({ "id": "triage", "mention": { "start": 0, "end": 7, "text": "@triage" } })]);
    assert_eq!(
        typed("check @audit and @triage, then @audit"),
        [json!({ "id": "audit", "mention": { "start": 6, "end": 12, "text": "@audit" } }), json!({ "id": "triage", "mention": { "start": 17, "end": 24, "text": "@triage" } })]
    );
    assert_eq!(typed("use @triage."), [json!({ "id": "triage", "mention": { "start": 4, "end": 11, "text": "@triage" } })]);
    assert_eq!(
        typed_skill_mentions(&PromptInfo { text: "@v1.2 @v1.2.".into(), ..Default::default() }, &["v1.2".to_string()]),
        [json!({ "id": "v1.2", "mention": { "start": 0, "end": 5, "text": "@v1.2" } })]
    );
    assert!(typed("@tri @triagex me@triage @unknown").is_empty());
    let picked = PromptInfo { text: "@triage @triage".into(), skills: Some(vec![json!({ "id": "triage", "mention": { "start": 0, "end": 7, "text": "@triage" } })]), ..Default::default() };
    assert!(typed_skill_mentions(&picked, &known).is_empty());
    let file = PromptInfo { text: "@triage".into(), files: vec![json!({ "mention": { "start": 0, "end": 7, "text": "@triage" } })], ..Default::default() };
    assert!(typed_skill_mentions(&file, &known).is_empty());
    // Ranges are in cells, and a token starts after any whitespace.
    assert_eq!(typed("漢字\n@audit!?"), [json!({ "id": "audit", "mention": { "start": 5, "end": 11, "text": "@audit" } })]);
    assert!(typed("@").is_empty() && typed("a @ b").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_typed_skill_is_sent_and_kept_in_history() {
    let (mut a, mut rx, log) = flow(Arc::new(|_: &str, _: &str| (200, json!({ "data": null })))).await;
    let sid = session(&mut a);
    a.store.location_mut("/work/proj").skills = Some(vec![
        SkillInfo { id: "triage".into(), name: "triage".into(), description: None },
        SkillInfo { id: "audit".into(), name: "audit".into(), description: None },
    ]);
    a.editor.text = "use @triage, please".into();
    a.editor.cursor = a.editor.text.len();
    a.submit("steer");
    let prompt_path = format!("/api/session/{sid}/prompt");
    drive_until(&mut a, &mut rx, 3000, |_| log.0.lock().unwrap().iter().any(|(_, p, _)| *p == prompt_path)).await;
    let body = log.0.lock().unwrap().iter().find(|(_, p, _)| *p == prompt_path).map(|(_, _, b)| b.clone()).unwrap();
    assert_eq!(body["text"], json!("use @triage, please"));
    assert_eq!(body["skills"], json!([{ "id": "triage", "mention": { "start": 4, "end": 11, "text": "@triage" } }]));
    assert_eq!(a.history.entries.last().unwrap().skills, Some(vec![json!({ "id": "triage", "mention": { "start": 4, "end": 11, "text": "@triage" } })]));
    // Shell mode attaches nothing, and neither does an unknown name.
    a.editor.text = "see @unknown".into();
    a.editor.cursor = a.editor.text.len();
    a.submit("steer");
    drive_until(&mut a, &mut rx, 3000, |_| log.0.lock().unwrap().iter().filter(|(_, p, _)| *p == prompt_path).count() == 2).await;
    let second = log.0.lock().unwrap().iter().filter(|(_, p, _)| *p == prompt_path).nth(1).map(|(_, _, b)| b.clone()).unwrap();
    assert!(second.get("skills").is_none(), "{second}");
}

// ---- #73288: a prompt left pending by a failed run does not keep the tab busy ---------------------------------------

// session-tabs.test.tsx: "an input left pending by a run that failed before promotion does not keep the tab busy".
#[test]
fn an_input_left_pending_by_a_failed_run_does_not_keep_the_tab_busy() {
    let mut a = app();
    let sid = session(&mut a);
    let created = 1_000_000;
    let admitted = |id: &str, at: i64| InboxItem { id: id.into(), session_id: "ses_test".into(), kind: "user".into(), payload: json!({ "text": "hi" }), delivery: "steer".into(), time: MessageTime { created: at, ..Default::default() } };
    a.store.pending.insert(sid.clone(), vec![admitted("msg_1", created)]);
    assert!(a.tab_status(&sid).busy);
    // The run fails before promoting the input: the server settles idle and leaves it in the inbox.
    a.store.sessions.get_mut(&sid).unwrap().time.idle = Some(created + 5);
    assert_eq!(a.store.pending[&sid].iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["msg_1"]);
    assert!(!a.tab_status(&sid).busy);
    // An input admitted at the idle itself is not newer than it.
    a.store.pending.insert(sid.clone(), vec![admitted("msg_2", created + 5)]);
    assert!(!a.tab_status(&sid).busy);
    // A prompt admitted after that idle is fresh work again.
    a.store.pending.get_mut(&sid).unwrap().push(admitted("msg_3", created + 10));
    assert!(a.tab_status(&sid).busy);
    // Synthetic context never counts, and a running session always does.
    let mut synthetic = admitted("msg_4", created + 20);
    synthetic.kind = "synthetic".into();
    a.store.pending.insert(sid.clone(), vec![synthetic]);
    assert!(!a.tab_status(&sid).busy);
    a.store.active.insert(sid.clone(), true);
    assert!(a.tab_status(&sid).busy);
}

// ---- #71540: a background subagent keeps its activity group active --------------------------------------------------

// session-verbosity.test.ts: "a background subagent stays active while its child session runs".
#[test]
fn a_background_subagent_stays_active_while_its_child_session_runs() {
    let mut a = app();
    let sid = session(&mut a);
    assert_eq!(a.config.verbosity(), "low");
    let msgs: Vec<Message> = serde_json::from_value(json!([
        { "id": "msg_1", "type": "user", "text": "Look into it", "time": { "created": 1000 } },
        { "id": "msg_2", "type": "assistant", "agent": "build", "finish": "stop", "time": { "created": 1100, "completed": 5000 },
          "content": [
            { "type": "tool", "id": "t1", "name": "subagent", "state": { "status": "completed", "input": {}, "content": [{ "type": "text", "text": "ok" }], "metadata": { "sessionID": "ses_child" } },
              "time": { "created": 1200, "completed": 1300 } },
            { "type": "text", "text": "Started it." }
          ] },
    ]))
    .unwrap();
    a.store.messages.insert(sid.clone(), msgs);
    a.store.remember(SessionInfo { id: "ses_child".into(), parent_id: Some(sid), title: Some("Child".into()), ..Default::default() });
    // While the child runs the group counts nothing finished and reads as running.
    a.store.active.insert("ses_child".into(), true);
    let running = joined(&render(&mut a, 100, 40));
    assert!(running.contains("Running subagent…") && !running.contains("1 tool"), "{running}");
    // Once it stops, the call counts as finished.
    a.store.active.insert("ses_child".into(), false);
    let done = joined(&render(&mut a, 100, 40));
    assert!(done.contains("+ 1 tool") && !done.contains("Running subagent…"), "{done}");
}

// ---- #75797: `/connect` finds Google AI Ultra by its related product names ------------------------------------------

fn connect_menu(a: &mut App) {
    a.store.location_mut("/work/proj").integrations = Some(vec![
        json!({ "id": "openai", "name": "OpenAI", "methods": [{ "type": "key", "label": "API key" }], "connections": [] }),
        json!({ "id": "google", "name": "Gemini API key", "methods": [{ "type": "key", "label": "API key" }], "connections": [] }),
        json!({ "id": "google-ai-plan", "name": "Google AI Ultra plan", "methods": [{ "type": "oauth", "id": "google", "label": "Sign in with Google (AI Ultra)" }], "connections": [] }),
    ]);
    a.run_command("provider.connect", None);
}

// dialog-integration.test.tsx: "search matches Google AI Ultra plan for %s" and "search for gemini lists Gemini API
// key before Google AI Ultra plan".
#[test]
fn connect_search_finds_the_google_ai_ultra_plan_by_related_names() {
    for query in ["agy", "anti", "antigravity"] {
        let mut a = app();
        connect_menu(&mut a);
        assert!(joined(&render(&mut a, 100, 30)).contains("OpenAI"));
        type_text(&mut a, query);
        let screen = joined(&render(&mut a, 100, 30));
        assert!(!screen.contains("OpenAI"), "{query}: {screen}");
        assert!(screen.contains("Google AI Ultra plan"), "{query}: {screen}");
        assert!(!screen.contains("Gemini API key"), "{query}: {screen}");
    }
    let mut a = app();
    connect_menu(&mut a);
    type_text(&mut a, "gemini");
    let screen = joined(&render(&mut a, 100, 30));
    assert!(!screen.contains("OpenAI"), "{screen}");
    let (key, plan) = (screen.find("Gemini API key").unwrap_or_else(|| panic!("{screen}")), screen.find("Google AI Ultra plan").unwrap_or_else(|| panic!("{screen}")));
    assert!(key < plan, "{screen}");
    // "search matches the integration ID as well as its name" still holds.
    let mut a = app();
    connect_menu(&mut a);
    type_text(&mut a, "google");
    let screen = joined(&render(&mut a, 100, 30));
    assert!(screen.contains("Gemini API key") && screen.contains("Google AI Ultra plan") && !screen.contains("OpenAI"), "{screen}");
}

// ---- #69915: the third file-watcher switch --------------------------------------------------------------------------

// watch.test.ts: each name disables watching; none set watches.
#[test]
fn each_file_watcher_switch_disables_the_config_watch() {
    use super::config_watch::{DISABLE_SWITCHES, disabled_by};
    assert_eq!(DISABLE_SWITCHES, ["OPENCODE_FILEWATCHER_DISABLE", "OPENCODE_DISABLE_FILEWATCHER", "OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER"]);
    for name in DISABLE_SWITCHES {
        for value in ["true", "TRUE", "1"] {
            assert!(disabled_by(|n| (n == name).then(|| value.to_string())), "{name}={value}");
        }
        assert!(!disabled_by(|n| (n == name).then(|| "0".to_string())), "{name}=0");
    }
    assert!(!disabled_by(|_| None));
    // The first name that is set decides, whatever its value (`??`).
    let env = |pairs: &'static [(&'static str, &'static str)]| move |n: &str| pairs.iter().find(|(k, _)| *k == n).map(|(_, v)| v.to_string());
    assert!(!disabled_by(env(&[("OPENCODE_DISABLE_FILEWATCHER", "false"), ("OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER", "true")])));
    assert!(!disabled_by(env(&[("OPENCODE_FILEWATCHER_DISABLE", ""), ("OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER", "1")])));
    assert!(disabled_by(env(&[("OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER", "1")])));
}

// ---- the slash popup ranks rows like upstream's `fuzzysort.go` call --------------------------------------------------

// Checked against the 2.7.0 binary in a pty: `/si` lists the alias match first, then the name that starts with the
// search, then the rows whose description holds "si" ("session"), ahead of names that only spell it with gaps
// (`/skills`, `/settings`).
#[test]
fn the_slash_popup_ranks_like_fuzzysort() {
    let mut a = app();
    session(&mut a);
    type_text(&mut a, "/si");
    let names: Vec<String> = a.autocomplete.as_ref().unwrap().items.iter().map(|i| i.display.trim().to_string()).collect();
    assert_eq!(names.len(), 10, "{names:?}");
    assert_eq!(names[..2], ["/side", "/sessions"], "{names:?}");
    let place = |name: &str| names.iter().position(|n| n == name);
    assert!(place("/new").is_some() && place("/fork").is_some() && place("/clear").is_some(), "{names:?}");
    assert!(place("/skills").is_none() && place("/settings").is_none(), "{names:?}");
    // Every row keeps the width of the longest name.
    let widths: std::collections::HashSet<usize> = a.autocomplete.as_ref().unwrap().items.iter().map(|i| crate::util::locale::width(&i.display)).collect();
    assert_eq!(widths.len(), 1);
}

// `scoreFn` and `limit` of the fuzzysort port: scores are normalized for the function and back, and only the best
// `limit` stay.
#[test]
fn fuzzysort_scores_through_a_score_function_and_keeps_the_best() {
    use crate::mini::fuzzysort::{Options, denormalize_score, go_scored, go_with, normalize_score};
    assert_eq!(normalize_score(f64::NEG_INFINITY), 0.0);
    assert_eq!(normalize_score(0.0), 1.0);
    assert_eq!(denormalize_score(0.0), f64::NEG_INFINITY);
    for raw in [-0.5, -3.0, -205.0, -15004.0] {
        let there = normalize_score(raw);
        assert!(there > 0.0 && there < 1.0, "{raw}: {there}");
        assert!((denormalize_score(there) - raw).abs() < raw.abs() * 1e-9, "{raw}");
    }
    let rows = ["compact", "new", "editor", "exit", "settings", "quit", "q", "review"];
    let keys = |r: &&str| vec![Some(r.to_string())];
    let plain: Vec<usize> = go_scored("e", &rows, keys).into_iter().map(|r| r.0).collect();
    assert_eq!(plain, [3, 2, 1, 7, 4]);
    // The limit keeps the best three.
    let best: Vec<usize> = go_with("e", &rows, keys, &Options { limit: Some(3), ..Default::default() }).into_iter().map(|r| r.0).collect();
    assert_eq!(best, [3, 2, 1]);
    // Doubling one row's normalized score lifts it over the rest; a zero drops a row.
    let lift = |index: usize, score: f64, each: &[f64]| {
        assert_eq!(each, [score]);
        match rows[index] {
            "settings" => score * 2.0,
            "exit" => 0.0,
            _ => score,
        }
    };
    let lifted: Vec<usize> = go_with("e", &rows, keys, &Options { score_fn: Some(&lift), ..Default::default() }).into_iter().map(|r| r.0).collect();
    assert_eq!(lifted, [4, 2, 1, 7]);
    // A threshold is a normalized score: the rows that only hold the letter inside a word fall under it.
    let near: Vec<usize> = go_with("e", &rows, keys, &Options { threshold: Some(0.7), ..Default::default() }).into_iter().map(|r| r.0).collect();
    assert_eq!(near, [3, 2]);
}
