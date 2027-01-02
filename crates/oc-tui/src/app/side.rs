//! `/btw` side threads (the `side_threads` experiment, opencode 2.7.0): threads forked from the session's current
//! context that open in the session's side panel (`feature-plugins/prompt/btw.tsx`, `btw-threads.tsx`), docked beside
//! the session or full screen.
//!
//! Upstream mounts a second `<Session>` component for the thread. Here the session view's state lives in [`App`], so
//! the panel keeps its own copy of it ([`SidePane`]) and [`App::in_side`] exchanges the two around whatever belongs to
//! the thread: its keys, its clicks, its drawing, and the answers of the requests it made. Inside that scope
//! [`App::session_id`] is the thread, and everything written for a session view works on it unchanged.

use super::panel::Presentation;
use super::{App, Autocomplete, FormUi, PermissionUi, Route, Toast, composer, find, goal, input, tcache};
use crate::api::sse::ConnStatus;
use crate::theme::{Rgba, Theme};
use crate::ui::dialog::{Action, Body, Dialog, Opt, PromptDialog, Select, Size};
use crate::ui::prompt::Editor;
use crate::ui::text::{Click, SLine, Seg, bold, fg, seg};
use crate::util::locale::{self, width as sw};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use serde_json::json;
use std::collections::HashSet;

/// `PANEL_PREFIX`: the panel of a side thread is named `btw:<thread>`.
pub const PANEL_PREFIX: &str = "btw:";
/// The thread picker's dialog.
pub const PURPOSE: &str = "btw-threads";
/// The picker's row that asks a new question.
const NEW: &str = "new";
/// Click targets: the prompt footer's `/btw` chip and the thread header's parts.
pub const CHIP_CLICK: &str = "btw:chip";
const THREADS_CLICK: &str = "btw:threads";
const TOGGLE_CLICK: &str = "btw:toggle";
const BACK_CLICK: &str = "btw:back";

/// Commands of the frame around the session panes (`SessionFrame`, the tabs, the app): they act on the routed session
/// whichever pane has the focus.
const FRAME_COMMANDS: &[&str] = &[
    "session.new",
    "session.clear",
    "session.tab.close",
    "session.tab.reopen",
    "session.tab.next",
    "session.tab.previous",
    "session.sidebar.toggle",
    "terminal.toggle",
    "terminal.select",
    "terminal.close",
    "session.terminal",
    "pane.focus.left",
    "pane.focus.right",
    "session.aside",
    "btw.close",
    "btw.toggle_fullscreen",
    "diff.open",
    "stats.open",
];

/// The view state of the thread in the side panel: what [`App`] keeps for the routed session's view.
#[derive(Default)]
pub struct SidePane {
    /// The thread.
    pub id: String,
    pub editor: Editor,
    autocomplete: Option<Autocomplete>,
    dismissed_text: Option<String>,
    find: Option<find::FindState>,
    composer: Option<composer::Composer>,
    subagents_active: bool,
    permission_ui: Option<PermissionUi>,
    form_ui: Option<FormUi>,
    interrupt: u8,
    interrupt_at: Option<std::time::Instant>,
    shown_permission: std::cell::RefCell<Option<String>>,
    wheel: input::Wheel,
    placeholder: usize,
    compaction_hover: Option<String>,
    prompt_rect: Rect,
    prompt_mouse_anchor: Option<usize>,
    transcript_rect: Rect,
    transcript_lines: usize,
    tcache: tcache::TranscriptCache,
    goal: goal::GoalTracker,
    pane_cols: u16,
}

impl SidePane {
    fn swap(&mut self, app: &mut App) {
        use std::mem::swap;
        swap(&mut self.editor, &mut app.editor);
        swap(&mut self.autocomplete, &mut app.autocomplete);
        swap(&mut self.dismissed_text, &mut app.dismissed_text);
        swap(&mut self.find, &mut app.find);
        swap(&mut self.composer, &mut app.composer);
        swap(&mut self.subagents_active, &mut app.subagents_active);
        swap(&mut self.permission_ui, &mut app.permission_ui);
        swap(&mut self.form_ui, &mut app.form_ui);
        swap(&mut self.interrupt, &mut app.interrupt);
        swap(&mut self.interrupt_at, &mut app.interrupt_at);
        swap(&mut self.shown_permission, &mut app.shown_permission);
        swap(&mut self.wheel, &mut app.wheel);
        swap(&mut self.placeholder, &mut app.placeholder);
        swap(&mut self.compaction_hover, &mut app.compaction_hover);
        swap(&mut self.prompt_rect, &mut app.prompt_rect);
        swap(&mut self.prompt_mouse_anchor, &mut app.prompt_mouse_anchor);
        swap(&mut self.transcript_rect, &mut app.transcript_rect);
        swap(&mut self.transcript_lines, &mut app.transcript_lines);
        swap(&mut self.tcache, &mut app.tcache);
        swap(&mut self.goal, &mut app.goal);
        swap(&mut self.pane_cols, &mut app.pane_cols);
    }
}

/// What [`App::in_side`] puts back: the routed session's side of the exchange.
pub struct SideScope {
    route: Route,
    right_focus: bool,
}

/// The `/btw` plugin's state besides the panel.
#[derive(Default)]
pub struct SideState {
    /// Threads that finished, failed or asked for a permission while they were not on screen.
    pub unread: HashSet<String>,
    /// Main sessions whose threads were listed (once each; again after an error or a reconnect).
    loaded: HashSet<String>,
    /// Sessions whose side-thread metadata is being read (`syncSideParent`).
    asked: HashSet<String>,
    /// The mouse is over the footer's chip.
    pub chip_hover: bool,
    /// A press on the session beside the focused thread only gives it the focus: its release is consumed too.
    press: bool,
}

/// What the footer's `/btw` chip shows (`prompt.footer.status`).
#[derive(Debug, PartialEq, Eq)]
pub enum Chip {
    Attention(usize),
    Busy(usize),
    Unread(usize),
    Threads(usize),
}

impl App {
    // ---- scope ---------------------------------------------------------------

    /// The thread in the routed session's side panel (`openThreadID`).
    pub fn side_open(&self) -> Option<&str> {
        self.panel.as_ref().and_then(|p| p.name.strip_prefix(PANEL_PREFIX)).filter(|_| self.side.is_some() || self.side_scope.is_some())
    }

    /// Whether the thread's view is the one in place (see [`App::in_side`]).
    pub fn in_side_scope(&self) -> bool {
        self.side_scope.is_some()
    }

    /// The routed session, also inside the thread's scope.
    pub fn main_route(&self) -> &Route {
        self.side_scope.as_ref().map(|s| &s.route).unwrap_or(&self.route)
    }

    fn enter_side(&mut self) -> bool {
        if self.side_scope.is_some() {
            return false;
        }
        let focused = self.panel_has_focus();
        let Some(mut pane) = self.side.take() else { return false };
        pane.swap(self);
        let route = std::mem::replace(&mut self.route, Route::Session(pane.id.clone()));
        // Inside, `right_focus` still means "another pane has the focus".
        self.side_scope = Some(SideScope { route, right_focus: std::mem::replace(&mut self.right_focus, !focused) });
        self.side = Some(pane);
        true
    }

    /// Back to the routed session's view. Nothing happens outside the thread's scope, so whatever leaves the session
    /// (navigation, closing the panel) can call it first.
    pub fn leave_side(&mut self) {
        let Some(scope) = self.side_scope.take() else { return };
        if let Some(mut pane) = self.side.take() {
            pane.swap(self);
            self.side = Some(pane);
        }
        self.route = scope.route;
        self.right_focus = scope.right_focus;
    }

    /// Run `f` on the side thread's view, if a thread is open.
    pub fn in_side<T>(&mut self, f: impl FnOnce(&mut App) -> T) -> T {
        let entered = self.enter_side();
        let out = f(self);
        if entered {
            self.leave_side();
        }
        out
    }

    /// Run `f` on the routed session's view, also from inside the thread's.
    pub fn in_main<T>(&mut self, f: impl FnOnce(&mut App) -> T) -> T {
        let inside = self.side_scope.is_some();
        self.leave_side();
        let out = f(self);
        if inside {
            self.enter_side();
        }
        out
    }

    /// Run `f` on the view that has the keyboard: the side thread's while its panel is focused.
    pub fn in_focus<T>(&mut self, f: impl FnOnce(&mut App) -> T) -> T {
        if self.side.is_some() && self.panel_has_focus() { self.in_side(f) } else { f(self) }
    }

    /// Run `f` on both views, the routed session's first.
    pub(super) fn in_each(&mut self, mut f: impl FnMut(&mut App)) {
        f(self);
        if self.side.is_some() && self.side_scope.is_none() {
            self.in_side(f);
        }
    }

    /// The thread's scope a request made now belongs to (`App::spawn`).
    pub(super) fn side_token(&self) -> Option<String> {
        self.side_scope.as_ref().and(self.side.as_ref()).map(|p| p.id.clone())
    }

    /// Whether the view in place sits on the docked panel's raised surface (`docked()`, `ctx.raised`).
    pub fn side_docked(&self) -> bool {
        self.side_scope.is_some() && self.panel_presentation() == Presentation::Panel
    }

    /// Whether the session in view is a side thread (its panel, or routed directly).
    pub fn in_thread(&self) -> bool {
        self.session_id().is_some_and(|id| self.store.side_parent(id).is_some())
    }

    /// The sessions whose prompts a side thread shows besides its own: its main session's, where that one is not on
    /// screen (docked, the main session shows them itself).
    pub(super) fn main_family(&self) -> Vec<String> {
        let Some(main) = self.session_id().and_then(|id| self.store.side_parent(id)).filter(|_| !self.side_docked()) else { return vec![] };
        let mut out = vec![main.to_string()];
        out.extend(self.store.family_of(main).into_iter().filter(|id| id != main));
        out
    }

    /// `origin`: the session a side thread answers a permission for, when it is not its own.
    pub(super) fn permission_origin(&self, session: &str) -> Option<String> {
        let sid = self.session_id().filter(|id| *id != session)?;
        self.store.side_parent(sid)?;
        Some(self.store.session(session).and_then(|s| s.title.clone()).unwrap_or_else(|| "main session".into()))
    }

    /// `paneWidth()`: the columns the session view in place has; the terminal's outside a session.
    pub fn pane_width_now(&self) -> usize {
        if self.pane_cols == 0 || self.session_id().is_none() { self.size.0 as usize } else { self.pane_cols as usize }
    }

    /// Whether a command acts on the frame rather than on the focused session view.
    pub(super) fn frame_command(id: &str) -> bool {
        FRAME_COMMANDS.contains(&id) || id.starts_with("session.tab.select.") || id.starts_with("session.quick_switch.")
    }

    /// The thread's transcript still has rows to render.
    pub(super) fn side_transcript_pending(&self) -> bool {
        self.side.as_ref().is_some_and(|p| !p.tcache.is_complete() && p.tcache.sid() == p.id)
    }

    // ---- panel ---------------------------------------------------------------

    /// `flag("side_threads", session?.location)`.
    pub fn side_threads_on(&self) -> bool {
        self.store.flag("side_threads", &self.location_dir())
    }

    /// `openThread`: the thread opens in its main session's panel; the open one only takes the focus.
    pub fn open_thread(&mut self, main: &str, id: &str) {
        self.leave_side();
        self.threads.unread.remove(id);
        self.dirty = true;
        let routed = self.session_id() == Some(main);
        if routed && self.side_open() == Some(id) {
            self.right_focus = true;
            return;
        }
        if !routed {
            self.navigate(Route::Session(main.to_string()));
        }
        self.open_panel(&format!("{PANEL_PREFIX}{id}"), main, Presentation::Panel);
        self.side = Some(Box::new(SidePane { id: id.to_string(), placeholder: rand::random_range(0..3), ..Default::default() }));
        let id = id.to_string();
        self.in_side(|app| {
            if let Some(d) = app.drafts.remove(&id) {
                app.set_editor(&d);
            }
            app.sync_session(&id);
            app.goal_tick();
        });
    }

    /// `closeThread`: the panel closes if it shows that thread.
    pub fn close_thread(&mut self, id: &str) {
        if self.side_open() == Some(id) {
            self.close_panel();
        }
    }

    /// The panel's view goes away: the prompt being typed stays with its thread.
    pub(super) fn drop_side(&mut self) {
        self.leave_side();
        let Some(pane) = self.side.take() else { return };
        if !pane.editor.is_empty() {
            self.drafts.insert(pane.id.clone(), pane.editor.info());
        }
        self.threads.press = false;
        self.dirty = true;
    }

    /// `backToMain`: the panel closes; a thread routed directly goes to its main session.
    pub fn back_to_main(&mut self) {
        if self.side_scope.is_some() {
            self.close_panel();
        } else if let Some(main) = self.session_id().and_then(|id| self.store.side_parent(id)).map(str::to_string) {
            self.navigate(Route::Session(main));
        }
    }

    /// `session.side.back`: escape interrupts a running thread, so it only goes back once the thread is idle, and Find
    /// is closed.
    pub(super) fn side_back(&mut self) -> bool {
        if !self.in_thread() || self.running() || self.find.is_some() || !self.dialogs.is_empty() {
            return false;
        }
        if self.active_permission().is_some() || self.active_form().is_some() {
            return false;
        }
        self.back_to_main();
        true
    }

    // ---- /btw ----------------------------------------------------------------

    /// `/btw` with side threads on: a question opens a thread, without one the picker shows.
    pub(super) fn aside(&mut self, question: Option<String>) {
        let Some(sid) = self.session_id().map(str::to_string) else { return };
        let main = self.store.side_parent(&sid).map(str::to_string).unwrap_or(sid);
        match question.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
            Some(q) => self.ask_side(&main, q),
            None => self.open_side_picker(&main),
        }
    }

    /// `ask`: the thread opens once the server made it, if its session is still on screen.
    pub(super) fn ask_side(&mut self, main: &str, question: &str) {
        let c = self.client.clone();
        let (main, question) = (main.to_string(), question.to_string());
        let sid = main.clone();
        self.btw_pending += 1;
        self.dirty = true;
        self.spawn(async move { c.side_create(&sid, &question).await }, move |app, r| {
            app.btw_pending = app.btw_pending.saturating_sub(1);
            app.dirty = true;
            match r {
                Ok(thread) => {
                    let id = thread.id.clone();
                    app.store.remember_side(&main, thread);
                    let routed = match app.main_route() {
                        Route::Session(s) => Some(s.clone()),
                        _ => None,
                    };
                    if let Some(s) = routed
                        && (s == main || app.store.side_parent(&s) == Some(main.as_str()))
                    {
                        app.open_thread(&main, &id);
                    }
                }
                Err(e) => app.toast_error(&e),
            }
        });
    }

    /// `showPicker`: the session's threads, newest first, under a row that asks a new question.
    pub(super) fn open_side_picker(&mut self, main: &str) {
        let route = match self.main_route() {
            Route::Session(s) => Some(s.clone()),
            _ => None,
        };
        let mut sel = Select::new("/btw", self.side_options(main, None));
        sel.placeholder = "Search side questions".into();
        sel.current = self.side_open().map(str::to_string).filter(|_| route.as_deref() == Some(main)).or(route);
        sel.actions.push(Action::new("session.delete", "delete"));
        let mut d = Dialog::select(PURPOSE, sel, Size::Large);
        d.data = json!({ "main": main });
        self.open_dialog(d);
        // Session events keep the loaded threads current; this loads the ones asked before the TUI started.
        self.load_threads(main, |app, e| app.toast_error(&e));
    }

    fn load_threads(&mut self, main: &str, failed: impl FnOnce(&mut App, anyhow::Error) + Send + 'static) {
        let c = self.client.clone();
        let main = main.to_string();
        let sid = main.clone();
        let started = self.store.deletion_epoch;
        self.spawn(async move { c.side_list(&sid).await }, move |app, r| {
            app.dirty = true;
            match r {
                Ok(threads) => {
                    for t in threads {
                        if !app.store.deleted_since(&t.id, started) {
                            app.store.remember_side(&main, t);
                        }
                    }
                }
                Err(e) => failed(app, e),
            }
        });
    }

    fn side_options(&self, main: &str, armed: Option<&str>) -> Vec<Opt> {
        let t = self.theme().dialog();
        let mut out = vec![Opt::new("New question…", NEW).cat("Ask")];
        for thread in self.store.side_threads(main) {
            let deleting = armed == Some(thread.id.as_str());
            let title =
                if deleting { format!("Press {} again to confirm", self.keybinds.shortcut("session.delete")) } else { thread.title.clone().unwrap_or_else(|| "/btw".into()) };
            let mut o = Opt::new(title, thread.id.clone()).cat("Side questions");
            o.footer = Some(locale::datetime(thread.time.created));
            if deleting {
                o.bg = Some(t.background.action.destructive.focused);
                o.fg = Some(t.text.action.destructive.focused);
            }
            o.gutter = if self.store.permissions.get(&thread.id).is_some_and(|p| !p.is_empty()) {
                Some(seg("!", bold(fg(t.text.feedback.warning.base))))
            } else if self.store.is_running(&thread.id) {
                Some(seg(crate::ui::text::SPINNER_GLYPH.to_string(), Style::default()))
            } else if self.threads.unread.contains(&thread.id) {
                Some(seg("●", fg(t.text.feedback.info.base)))
            } else {
                None
            };
            out.push(o);
        }
        out
    }

    /// The open picker follows its threads (before each frame); the cursor stays on its row.
    pub(super) fn refresh_side_picker(&mut self) {
        let Some(d) = self.dialogs.last().filter(|d| d.purpose == PURPOSE) else { return };
        let main = d.data["main"].as_str().unwrap_or("").to_string();
        let armed = d.data["armed"].as_str().map(str::to_string);
        let options = self.side_options(&main, armed.as_deref());
        let Some(sel) = self.dialogs.last_mut().and_then(|d| d.sel()) else { return };
        let same = sel.options.len() == options.len() && sel.options.iter().zip(&options).all(|(a, b)| a.value == b.value);
        let selected = sel.selected_value();
        sel.options = options;
        if same {
            return;
        }
        match selected.and_then(|v| sel.visible().iter().position(|i| sel.options[*i].value == v)) {
            Some(i) => sel.selected = i,
            None => sel.selected = sel.selected.min(sel.visible().len().saturating_sub(1)),
        }
    }

    /// The picker's cursor moved: a pending delete is called off.
    pub(super) fn side_picker_moved(&mut self) {
        if let Some(o) = self.dialogs.last_mut().and_then(|d| d.data.as_object_mut()) {
            o.remove("armed");
        }
    }

    pub(super) fn side_picker_select(&mut self, main: &str, value: &str) {
        self.dialogs.clear();
        if value != NEW {
            self.open_thread(main, value);
            return;
        }
        // `askNew`
        let mut d = Dialog::new("btw", Body::Prompt(PromptDialog::new("/btw", "Ask anything", "")));
        d.data = json!({ "side": main });
        self.open_dialog(d);
    }

    /// The picker's `delete`: twice on the same thread deletes it.
    pub(super) fn side_picker_delete(&mut self, value: &str) {
        if value == NEW {
            return;
        }
        let Some(d) = self.dialogs.last_mut() else { return };
        let main = d.data["main"].as_str().unwrap_or("").to_string();
        if d.data["armed"].as_str() != Some(value) {
            d.data["armed"] = json!(value);
            return;
        }
        self.side_picker_moved();
        // Leave the thread before it goes, so the main session stays visible.
        self.close_thread(value);
        if *self.main_route() == Route::Session(value.to_string()) {
            self.navigate(Route::Session(main));
        }
        let c = self.client.clone();
        let id = value.to_string();
        self.call(async move { c.session_delete(&id).await }, |_, _| {});
    }

    // ---- background ----------------------------------------------------------

    /// The `/btw` plugin's event handlers: a thread that settles or asks while it is not on screen is unread, and a
    /// deleted one closes its panel. `side` is whether the event's session was a side thread before it applied.
    pub(super) fn side_event(&mut self, kind: &str, sid: &str, side: bool) {
        match kind {
            "session.execution.succeeded" | "session.execution.failed" | "permission.asked" if side => {
                let routed = matches!(self.main_route(), Route::Session(s) if s == sid);
                if !routed && self.side_open() != Some(sid) {
                    self.threads.unread.insert(sid.to_string());
                }
            }
            "session.deleted" => {
                self.threads.unread.remove(sid);
                self.close_thread(sid);
            }
            _ => {}
        }
    }

    /// Everything the footer's chip and a direct link need from the server, each read once: the visited session's
    /// threads, whether a visited fork is a side thread, and a visited thread's main session.
    pub(super) fn side_sync(&mut self) {
        if self.connection != ConnStatus::Connected || self.side_scope.is_some() {
            return;
        }
        // A panel whose thread could not be read, or is gone, closes (`leaveMissing`).
        if let Some(id) = self.side_open().filter(|id| self.store.missing.contains(*id)).map(str::to_string) {
            self.close_thread(&id);
            self.toast(Toast::new("error", format!("Session not found: {id}")).duration(5000));
        }
        let Some(sid) = self.session_id().map(str::to_string) else { return };
        let Some(session) = self.store.session(&sid) else { return };
        let child = session.parent_id.is_some();
        if self.store.side_unknown(&sid) && self.threads.asked.insert(sid.clone()) {
            let c = self.client.clone();
            let id = sid.clone();
            self.spawn(async move { c.side_metadata(&id).await }, move |app, r| {
                // An error is asked again on the next visit.
                match r {
                    Ok(main) => app.store.set_side_parent(&sid, main),
                    Err(_) => return,
                }
                // Until now the thread looked like a session of its own.
                if let Some(at) = app.tabs.iter().position(|t| *t == sid)
                    && app.store.side_parent(&sid).is_some()
                {
                    app.tabs.remove(at);
                    app.open_tab(&sid);
                    app.save_tabs();
                }
                app.dirty = true;
            });
            return;
        }
        if let Some(main) = self.store.side_parent(&sid).map(str::to_string) {
            if self.store.session(&main).is_none() && !self.store.missing.contains(&main) && self.threads.asked.insert(main.clone()) {
                self.sync_session(&main);
            }
            return;
        }
        if child || !self.side_threads_on() || !self.threads.loaded.insert(sid.clone()) {
            return;
        }
        let main = sid.clone();
        self.load_threads(&main, move |app, _| {
            app.threads.loaded.remove(&sid);
        });
    }

    /// A new connection reads everything again.
    pub(super) fn side_reconnected(&mut self) {
        self.threads.loaded.clear();
        self.threads.asked.clear();
        if let Some(id) = self.side_open().map(str::to_string) {
            self.store.loaded.retain(|k| !k.ends_with(&id));
            self.in_side(|app| {
                app.sync_session(&id);
                app.goal_reconnected();
            });
        }
    }

    // ---- footer chip ---------------------------------------------------------

    /// The threads of the session in view that its panel does not show, and whether it shows one.
    fn hidden_threads(&self) -> (Vec<String>, bool) {
        let Some(sid) = self.session_id() else { return Default::default() };
        if self.store.side_parent(sid).is_some() {
            return Default::default();
        }
        let shown = self.side_open().map(str::to_string);
        let all = self.store.side_threads(sid);
        (all.into_iter().filter(|t| Some(&t.id) != shown.as_ref()).map(|t| t.id.clone()).collect(), shown.is_some())
    }

    fn thread_asks(&self, id: &str) -> bool {
        self.store.permissions.get(id).is_some_and(|p| !p.is_empty())
    }

    /// The `/btw` chip of the prompt footer (`prompt.footer.status`).
    pub(super) fn btw_chip(&self) -> Option<Chip> {
        let sid = self.session_id()?;
        if !self.builtin_active("opencode.btw") || self.store.side_parent(sid).is_some() {
            return None;
        }
        let (hidden, shown) = self.hidden_threads();
        let count = |f: &dyn Fn(&str) -> bool| hidden.iter().filter(|id| f(id.as_str())).count();
        let attention = count(&|id| self.thread_asks(id));
        let busy = self.btw_pending + count(&|id| self.store.is_running(id));
        let unread = count(&|id| self.threads.unread.contains(id));
        if attention > 0 {
            Some(Chip::Attention(attention))
        } else if busy > 0 {
            Some(Chip::Busy(busy))
        } else if unread > 0 {
            Some(Chip::Unread(unread))
        } else if !shown && !hidden.is_empty() {
            Some(Chip::Threads(hidden.len()))
        } else {
            None
        }
    }

    pub(super) fn btw_chip_segs(&self, t: &Theme) -> Vec<Seg> {
        let Some(chip) = self.btw_chip() else { return vec![] };
        let label = |n: usize| if n > 1 { format!("/btw {n}") } else { "/btw".to_string() };
        let color = |c: Rgba| if self.threads.chip_hover { t.text.base } else { c };
        let click = Click::Custom(CHIP_CLICK.into());
        let warning = color(t.text.feedback.warning.base);
        let segs = match chip {
            Chip::Attention(n) => vec![Seg::new(format!("! {}", label(n)), fg(warning))],
            Chip::Busy(n) => {
                let glyph = if self.config.animations() { self.spinner_frame() } else { "⋯" };
                vec![Seg::new(format!("{glyph} {}", label(n)), fg(t.text.feedback.info.base))]
            }
            Chip::Unread(n) => vec![Seg::new(format!("● {}", label(n)), fg(color(t.text.feedback.info.base)))],
            Chip::Threads(n) => vec![Seg::new(label(n), fg(color(t.text.muted)))],
        };
        segs.into_iter().map(|s| s.on_click(click.clone())).collect()
    }

    /// `activate`: the only thread that waits, is unread or runs opens; otherwise the picker.
    fn chip_click(&mut self) {
        let Some(sid) = self.session_id().map(str::to_string) else { return };
        let (hidden, _) = self.hidden_threads();
        let pick = |f: &dyn Fn(&str) -> bool| -> Vec<String> { hidden.iter().filter(|id| f(id.as_str())).cloned().collect() };
        let attention = pick(&|id| self.thread_asks(id));
        let unread = pick(&|id| self.threads.unread.contains(id));
        let running = pick(&|id| self.store.is_running(id));
        let first = [attention, unread, running].into_iter().find(|l| !l.is_empty());
        if let Some([only]) = first.as_deref() {
            let id = only.clone();
            self.open_thread(&sid, &id);
            return;
        }
        // (With the flag off the chip is only the one-off question's spinner.)
        if self.side_threads_on() || !hidden.is_empty() {
            self.open_side_picker(&sid);
        }
    }

    /// A click on the chip or the thread header. `false` when it is not one of theirs.
    pub(super) fn side_click(&mut self, target: &str) -> bool {
        match target {
            CHIP_CLICK => self.chip_click(),
            BACK_CLICK => self.back_to_main(),
            TOGGLE_CLICK => self.in_main(|app| app.toggle_panel_fullscreen()),
            THREADS_CLICK => {
                self.leave_side();
                if let Some(main) = self.session_id().map(str::to_string) {
                    self.open_side_picker(&main);
                }
            }
            _ => return false,
        }
        self.dirty = true;
        true
    }

    // ---- view ----------------------------------------------------------------

    /// `sideColor`: the third categorical color (the first is the default agent's, the second shell mode's).
    pub(super) fn side_color(&self, t: &Theme) -> Rgba {
        t.categorical(if t.categorical.len() > 2 { 2 } else { 0 }, if self.new_designs() { 400 } else { 200 })
    }

    /// What stands above a side thread's transcript: its header and the divider that closes the copied context.
    pub(super) fn side_header(&self, t: &Theme, width: usize) -> Vec<SLine> {
        let Some(sid) = self.session_id() else { return vec![] };
        let Some(main) = self.store.side_parent(sid) else { return vec![] };
        let embedded = self.side_scope.is_some();
        let docked = self.side_docked();
        let muted = self.prompt_muted_by_pane();
        let hint = if muted { fg(t.text.action.primary.disabled).add_modifier(Modifier::DIM) } else { fg(t.text.muted) };
        let key = if muted { hint } else { fg(t.text.base) };
        let click = |s: Seg, c: &str| s.on_click(Click::Custom(c.into()));
        // The items at the right, each after a gap of 1.
        let mut items: Vec<Vec<Seg>> = Vec::new();
        if embedded && self.panel_can_split() {
            items.push(vec![click(Seg::new(if docked { "⤢" } else { "⤡" }, hint), TOGGLE_CLICK)]);
        }
        if self.running() {
            let shortcut = self.keybinds.shortcut("pane.focus.left");
            if embedded && !shortcut.is_empty() {
                let mut segs = vec![Seg::new(shortcut, key), Seg::new(" main", hint)];
                if !docked {
                    segs = segs.into_iter().map(|s| click(s, BACK_CLICK)).collect();
                }
                items.push(segs);
            }
            items.push(vec![click(Seg::new(if embedded { "×" } else { "× back" }, hint), BACK_CLICK)]);
        } else {
            let shortcut = self.keybinds.shortcut("session.side.back");
            items.push(if shortcut.is_empty() {
                vec![click(Seg::new("×", key), BACK_CLICK)]
            } else {
                let name = if shortcut == "escape" { "esc".to_string() } else { shortcut };
                vec![click(Seg::new(name, key), BACK_CLICK), click(Seg::new(if embedded { " close" } else { " back" }, hint), BACK_CLICK)]
            });
        }
        let inset = if docked { 0 } else { 1 };
        let taken: usize = items.iter().map(|i| 1 + i.iter().map(Seg::width).sum::<usize>()).sum();
        let room = width.saturating_sub(taken + if docked { 0 } else { 3 });
        let subtitle = if docked {
            format!(" · {}", self.store.session(sid).and_then(|s| s.title.as_deref()).unwrap_or("Side thread"))
        } else {
            format!(" from {}", self.store.session(main).and_then(|s| s.title.as_deref()).unwrap_or("main session"))
        };
        let subtitle = truncate_native(&subtitle, room.saturating_sub(4));
        let fill = " ".repeat(room.saturating_sub(4 + sw(&subtitle)));
        let mut title = vec![Seg::new("/btw", bold(fg(if muted { t.text.muted } else { self.side_color(t) }))), Seg::new(format!("{subtitle}{fill}"), fg(t.text.muted))];
        if embedded {
            title = title.into_iter().map(|s| click(s, THREADS_CLICK)).collect();
        }
        let mut row = Vec::new();
        if !docked {
            row.push(Seg::new("┃", fg(self.side_color(t))));
        }
        row.push(Seg::new(" ".repeat(inset), Style::default()));
        row.extend(title);
        for item in items {
            row.push(Seg::new(" ", Style::default()));
            row.extend(item);
        }
        let mut out = Vec::new();
        if docked {
            out.push(SLine::blank());
            out.push(SLine::new(row));
        } else {
            out.push(SLine::new(row).with_bg(Some(t.background.raised.base.tui())));
        }
        out.push(SLine::blank());
        // `sideNotice() !== -1 && (copiedCount() > 0 || more)`: the thread's own messages start at the notice.
        if let Some(at) = self.store.side_notice(sid) {
            let copied = self.store.messages(sid)[..at].iter().any(|m| m.kind == "user" || m.kind == "assistant");
            if copied || self.store.message_cursor.get(sid).is_some_and(|c| c.is_some()) {
                let w = width.max(8);
                let label = format!(" {} ", locale::truncate("context from main", 4.max(w.saturating_sub(6))));
                let n = label.chars().count();
                let rule = 1.max(w.saturating_sub(n) / 2);
                let right = 1.max(w.saturating_sub(n + rule));
                let text = format!("{}{label}{}", "─".repeat(rule), "─".repeat(right));
                out.push(SLine::new(vec![Seg::new(truncate_native(&text, width), fg(t.text.muted))]));
            }
        }
        out
    }

    /// `promptMuted` alone: another pane has the focus.
    fn prompt_muted_by_pane(&self) -> bool {
        self.right_focus && self.session_id().is_some()
    }

    // ---- mouse ---------------------------------------------------------------

    /// A mouse event while a side thread is open: it goes to the view under the pointer. `false`: nothing here took it.
    pub(super) fn side_mouse(&mut self, m: crossterm::event::MouseEvent) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind as K};
        if self.side.is_none() || self.side_scope.is_some() || self.active_panel().is_none() {
            return false;
        }
        if !self.dialogs.is_empty() {
            self.in_focus(|app| app.view_mouse(m));
            return true;
        }
        let r = self.terminal_rect;
        let inside = m.column >= r.x && m.column < r.right() && m.row >= r.y && m.row < r.bottom();
        if !self.panel_fullscreen() {
            let handle = m.column + 1 == r.x;
            // While the thread has the focus, a press on the session beside it only moves the focus there.
            match m.kind {
                K::Down(MouseButton::Left) if self.right_focus && !inside && !handle && m.row >= r.y => {
                    self.threads.press = true;
                    return true;
                }
                K::Drag(MouseButton::Left) if self.threads.press => return true,
                K::Up(MouseButton::Left) if self.threads.press => {
                    self.threads.press = false;
                    self.right_focus = false;
                    self.dirty = true;
                    return true;
                }
                _ => {}
            }
            if self.pane_mouse(m) {
                return true;
            }
        }
        if inside { self.in_side(|app| app.view_mouse(m)) } else { self.view_mouse(m) }
        true
    }

    /// The chip lights up under the mouse.
    pub(super) fn chip_hover_at(&mut self, x: u16, y: u16) {
        let over = self.hits.iter().any(|(r, c)| matches!(c, Click::Custom(id) if id == CHIP_CLICK) && x >= r.x && x < r.right() && y >= r.y && y < r.bottom());
        if over != self.threads.chip_hover {
            self.threads.chip_hover = over;
            self.dirty = true;
        }
    }
}

/// OpenTUI's `truncate`: a row wider than `w` loses its middle to `...`.
pub(super) fn truncate_native(text: &str, w: usize) -> String {
    use crate::mini::cell::{Color, StyledChunk};
    use crate::mini::text::{WrapMode, layout};
    if w == 0 {
        return String::new();
    }
    layout(&[StyledChunk::plain(text.to_string(), Color::WHITE)], w, WrapMode::None, true)
        .first()
        .map(|l| l.chunks.iter().map(|c| c.text.as_str()).collect())
        .unwrap_or_default()
}
