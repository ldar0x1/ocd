//! Selecting text in the prompt with the keyboard (OpenTUI's textarea `select-*` actions, bound to Shift and the
//! movement keys): the selection grows from where it started, typing or deleting replaces it, a plain move lands on
//! its edge, Ctrl+C copies it and Esc dismisses it.

use super::tests::{app, render_buf};
use super::App;
use crate::ui::prompt::ChipKind;
use serde_json::json;

fn press(a: &mut App, k: &str) {
    let seq = crate::keymap::parse_sequence(k).unwrap();
    for s in seq {
        a.on_key(s);
    }
}

fn typed(text: &str) -> App {
    let mut a = app();
    a.editor.insert(text);
    a.after_edit();
    a
}

fn selected(a: &App) -> Option<String> {
    a.editor.selection().map(|(s, e)| a.editor.text[s..e].to_string())
}

fn reset_clipboard() {
    crate::clipboard::TEST_WRITES.with(|w| w.borrow_mut().clear());
    crate::clipboard::TEST_FAIL.with(|f| f.borrow_mut().clear());
}

fn clipboard() -> Vec<String> {
    crate::clipboard::TEST_WRITES.with(|w| w.borrow().iter().map(|(t, _)| t.clone()).collect())
}

#[test]
fn shift_arrows_select_from_where_the_selection_started() {
    let mut a = typed("hello world");
    press(&mut a, "shift+left");
    press(&mut a, "shift+left");
    assert_eq!(selected(&a).as_deref(), Some("ld"));
    press(&mut a, "shift+right");
    assert_eq!(selected(&a).as_deref(), Some("d"));
    // Back past the start flips the selection to the other side of where it began.
    press(&mut a, "shift+home");
    assert_eq!(selected(&a).as_deref(), Some("hello world"));
    press(&mut a, "shift+end");
    assert_eq!(selected(&a), None);
    press(&mut a, "alt+shift+left");
    assert_eq!(selected(&a).as_deref(), Some("world"));
    press(&mut a, "ctrl+shift+a");
    assert_eq!(selected(&a).as_deref(), Some("hello world"));
    press(&mut a, "ctrl+shift+e");
    assert_eq!(selected(&a), None);
}

#[test]
fn shift_up_and_down_select_across_lines() {
    let mut a = typed("one\ntwo");
    press(&mut a, "shift+up");
    assert_eq!(selected(&a).as_deref(), Some("\ntwo"));
    press(&mut a, "shift+down");
    assert_eq!(selected(&a), None);
}

#[test]
fn typing_and_deleting_replace_the_selection() {
    let mut a = typed("hello world");
    press(&mut a, "alt+shift+left");
    a.on_key(crate::keymap::Stroke::key("x"));
    assert_eq!(a.editor.text, "hello x");
    assert_eq!(selected(&a), None);
    // One undo step brings the selected word back.
    press(&mut a, "ctrl+-");
    assert_eq!(a.editor.text, "hello world");

    let mut a = typed("hello world");
    press(&mut a, "shift+home");
    press(&mut a, "backspace");
    assert!(a.editor.text.is_empty());

    let mut a = typed("hello world");
    press(&mut a, "shift+left");
    press(&mut a, "shift+left");
    press(&mut a, "delete");
    assert_eq!(a.editor.text, "hello wor");

    let mut a = typed("hello world");
    press(&mut a, "shift+left");
    a.editor.paste("there", true);
    assert_eq!(a.editor.text, "hello worlthere");
}

#[test]
fn a_plain_move_lands_on_the_selections_edge() {
    let mut a = typed("hello world");
    press(&mut a, "alt+shift+left");
    press(&mut a, "right");
    assert_eq!(selected(&a), None);
    assert_eq!(a.editor.cursor, 11);
    press(&mut a, "alt+shift+left");
    press(&mut a, "left");
    assert_eq!(selected(&a), None);
    assert_eq!(a.editor.cursor, 6);
}

#[test]
fn select_all_covers_the_buffer() {
    let mut a = typed("one\ntwo");
    a.editor.buffer_home();
    press(&mut a, "super+a");
    assert_eq!(selected(&a).as_deref(), Some("one\ntwo"));
}

#[test]
fn a_selection_never_splits_a_chip() {
    let mut a = app();
    a.editor.insert("see ");
    a.editor.insert_chip("@src/a.ts", ChipKind::File, json!({"uri": "file:///x/src/a.ts"}), true);
    press(&mut a, "shift+left");
    press(&mut a, "shift+left");
    assert_eq!(selected(&a).as_deref(), Some("@src/a.ts "));
    press(&mut a, "backspace");
    assert_eq!(a.editor.text, "see ");
    assert!(a.editor.chips.is_empty());
}

#[test]
fn ctrl_c_copies_the_selection_with_pastes_expanded_and_esc_dismisses_it() {
    reset_clipboard();
    let mut a = typed("go ");
    a.editor.paste("a\nb\nc", true);
    press(&mut a, "shift+home");
    press(&mut a, "ctrl+c");
    assert_eq!(clipboard(), vec!["go a\nb\nc ".to_string()]);
    assert_eq!(a.toast.as_ref().map(|t| t.message.as_str()), Some("Copied to clipboard"));
    // Copying keeps the selection; Esc dismisses it without leaving the prompt.
    assert!(selected(&a).is_some());
    press(&mut a, "escape");
    assert_eq!(selected(&a), None);
    assert_eq!(a.editor.text, "go [Pasted ~3 lines] ");
}

#[test]
fn the_selection_is_drawn_in_the_selection_colors() {
    let mut a = typed("hello world");
    press(&mut a, "alt+shift+left");
    let buf = render_buf(&mut a, 80, 24);
    let t = a.theme();
    let bg = t.background.selection.tui();
    let cells: Vec<(u16, u16)> = (0..buf.area.height)
        .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
        .filter(|&(x, y)| buf[(x, y)].bg == bg)
        .collect();
    let text: String = cells.iter().map(|&(x, y)| buf[(x, y)].symbol().to_string()).collect();
    assert_eq!(text, "world");
    let fg = t.text.selection.tui();
    assert!(cells.iter().all(|&(x, y)| buf[(x, y)].fg == fg));
}
