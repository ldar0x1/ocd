"""opencode 2.7.0's `/btw` side threads in the terminal UI (batch S28 of the 2.7.0 catch-up, #69799), driven in a pty
against the 2.7.0 binary with `experimental.side_threads` on in the project's config (never `all` or `machines`).

The scenarios seed a session and drive the TUI the way `tui270` does, and record what is on screen: the thread's pane
with its colours, and the rows of the session beside it. Waits are for text on the screen. Run durations, clock times
and the project's path are masked, as are the throughput figures, ocd's own working line above the prompt and the
unread dot 2.7.0 draws on the current tab until the terminal is known to have the focus (see `tui270`). A thread's first answer is held for three seconds:
2.7.0 can miss one that arrives while the pane is still loading the thread."""
import os
import re
import time

from parity.registry import scenario
from parity.tui270 import CTRL_P, DOWN, ENTER, ESC, LEADER, UP, Tui, grep, opened, rows_after, seed

FLAG = {"experimental": {"side_threads": True}}
STILL = {"animations": False}
LEFT, RIGHT, CTRL_D = "\x1b[D", "\x1b[C", "\x04"
MAIN, FOLLOW = "Main answer.", "why is that?"
ABOUT = "Ask about the session in a side thread"

MASKS = [
    (re.compile(r"\d+(?:\.\d+)?m?s · [\d.]+ tok/s"), "<took>"),
    (re.compile(r"· \d+(?:\.\d+)?m?s\b"), "· <took>"),
    (re.compile(r"\s+\d{1,2}:\d{2} [AP]M(?: · \d+/\d+/\d+)?"), " <clock>"),
    (re.compile(r"(?:~|/)\S*(?:project|…)\S*\s*"), "<dir> "),
]


def mask(line):
    line = re.sub(r"\{[^{}]*\}⋯ \{[^{}]*\}Waiting for permission….*", "", line)
    for pattern, text in MASKS:
        line = pattern.sub(text, line)
    line = re.sub(r"\s+[\d.]+ tok/s$", "", line.rstrip())
    return line.rstrip()


def text(lines, left=0, right=None):
    return lines and [mask(line.ljust(200)[left:right]) for line in lines]


def styled(tui, left, right, top=0, bottom=None):
    """The cells' text with their colours, a run at a time: `{fg/bg,attributes}text`. The colour of a blank is not
    recorded (only its background shows)."""
    def name(color):
        return "#%02x%02x%02x" % tuple(color) if isinstance(color, (tuple, list)) else str(color)

    out = []
    with tui.lock:
        for row in range(top, bottom if bottom is not None else tui.rows):
            line, last = [], None
            for col in range(left, right):
                cell = tui.screen.screen[row][col]
                fg, bg, attrs = tui.screen.style(row, col)
                blank = cell in ("", " ")
                key = (None if blank else name(fg), name(bg), None if blank else tuple(attrs))
                if last is None or key[1] != last[1] or (not blank and key != last):
                    line.append("{%s/%s%s}" % (key[0] or "-", key[1], "".join(f",{a}" for a in key[2] or ())))
                    last = key
                line.append(cell)
            out.append(mask("".join(line)))
    return out


def start(ctx, script, cols=160, rows=36, args=(), prompts=("Main prompt",), flag=True, config=None, **project):
    ctx.set_script([{"match": "Main prompt", "text": MAIN}, *script])
    extra = dict(FLAG if flag else {})
    extra.update(project.pop("config_extra", {}))
    sid = seed(ctx, "Main title", list(prompts), config_extra=extra, **project)
    tui = Tui(ctx, ["--session", sid, *args], cols=cols, rows=rows, config=dict(STILL, **(config or {})))
    opened(ctx, tui, MAIN)
    return tui, sid


def slash(tui, question):
    """Sends `/btw <question>`, once the popup that `/btw` opens has gone: Enter would take its row."""
    tui.type("/btw")
    tui.wait(ABOUT)
    tui.type(f" {question}")
    tui.wait(ABOUT, gone=True)
    tui.send(ENTER, 0.1)


def bare(tui, command):
    """Sends `/btw` without a question: the first Enter takes the popup's row."""
    tui.type(command)
    tui.wait(ABOUT)
    tui.send(ENTER)
    tui.wait(ABOUT, gone=True)
    tui.send(ENTER)


def ask(tui, question=FOLLOW, answer="Side answer one."):
    """`/btw <question>` and its answer on screen, with the thread at rest."""
    slash(tui, question)
    if answer:
        tui.wait(answer, timeout=90)
        tui.wait("esc interrupt", gone=True)
        return tui.wait("esc close")


def click(tui, where):
    """A left click on the cell `(column, row)`; `None` (the text was not there) clicks nothing."""
    if where is None:
        return False
    x, y = where
    os.write(tui.master, f"\x1b[<0;{x + 1};{y + 1}M".encode())
    time.sleep(0.1)
    os.write(tui.master, f"\x1b[<0;{x + 1};{y + 1}m".encode())
    time.sleep(0.4)
    return True


def find(tui, needle, last=False):
    for y, line in enumerate(tui.lines()):
        if needle in line:
            return (line.rindex(needle) if last else line.index(needle)), y
    return None


def commands(lines):
    return [mask(line) for line in grep(lines, "/btw side thread", "side question")]


def listed(lines, after):
    rows = rows_after(lines, after)
    return rows and [mask(line) for line in rows]


def footer(lines):
    return [re.sub(r"\s{3,}", "  ", mask(line)) for line in grep(lines, "ctrl+p commands")][-1:]


@scenario("sidetui270", hold_for_title=0, timeout=300)
def sidetui270_docked(ctx):
    """A question opens its thread docked: the chip while it is asked, the pane with its colours idle and running, the
    session beside it, and the prompt it closes back to."""
    tui, _ = start(ctx, [
        {"match": "and then", "delay": 6, "text": "Follow answer."},
        {"match": FOLLOW, "delay": 3, "text": "Side **answer** one.\n\n- a\n- b"},
    ])
    try:
        ctx.rec("before", footer(tui.lines()))
        ask(tui)
        ctx.rec("pane", styled(tui, 80, 160))
        ctx.rec("main", text(tui.lines(), 0, 80))
        ctx.rec("main.prompt", styled(tui, 0, 80, top=28))
        tui.type("and then")
        ctx.rec("typed", styled(tui, 80, 160, top=28))
        tui.send(ENTER, 0.1)
        tui.wait("esc interrupt", still=0.3)
        ctx.rec("running", styled(tui, 80, 160, bottom=5))
        ctx.rec("running.prompt", styled(tui, 80, 160, top=28))
        tui.wait("Follow answer.")
        tui.wait("esc interrupt", gone=True)
        ctx.rec("followed", text(tui.lines(), 80, 160))
        tui.send(ESC)
        lines = tui.wait("esc close", gone=True)
        ctx.rec("closed", [footer(lines), grep(lines, "Side answer", "Follow")])
    finally:
        tui.close()


@scenario("sidetui270", hold_for_title=0, timeout=300)
def sidetui270_fullscreen(ctx):
    """In a terminal too narrow to split, the thread takes the screen: its header and its prompt with the whole footer,
    no toggle, and leader+left back to the session while the thread runs."""
    tui, _ = start(ctx, [
        {"match": "and then", "delay": 8, "text": "Follow answer."},
        {"match": FOLLOW, "delay": 3, "text": "Side answer one."},
    ], cols=100)
    try:
        ask(tui)
        ctx.rec("screen", styled(tui, 0, 100))
        tui.type("and then")
        tui.send(ENTER, 0.1)
        tui.wait("esc interrupt", still=0.3)
        ctx.rec("running", styled(tui, 0, 100, bottom=4))
        ctx.rec("running.footer", grep(tui.lines(), "esc interrupt"))
        tui.send(LEADER)
        tui.send(LEFT)
        lines = tui.wait(MAIN, still=0.3)
        ctx.rec("left.running", [grep(lines, "from Main title"), footer(lines)])
        # It settles out of sight: the chip says so, and its click opens the thread again.
        lines = tui.wait("● /btw", timeout=60)
        ctx.rec("unread", footer(lines))
        click(tui, find(tui, "● /btw"))
        lines = tui.wait("Follow answer.")
        ctx.rec("reopened", text(lines)[:4])
    finally:
        tui.close()


@scenario("sidetui270", hold_for_title=0, timeout=300)
def sidetui270_focus(ctx):
    """Keys and clicks: each view keeps its own prompt, a click on the session only focuses it, escape there leaves the
    thread open, the header's toggle, and the palette's two panel commands."""
    tui, _ = start(ctx, [{"match": FOLLOW, "delay": 3, "text": "Side answer one."}])
    try:
        ask(tui)
        tui.type("for the thread")
        tui.send(LEADER)
        tui.send(LEFT)
        tui.type("for main")
        lines = tui.wait("for main")
        ctx.rec("left", text(lines)[-7:-1])
        ctx.rec("left.header", styled(tui, 80, 160, bottom=3))
        tui.send(ESC)
        tui.type("!")
        ctx.rec("escape.in.main", text(tui.wait("for main!"))[-7:-1])
        tui.send(LEADER)
        tui.send(RIGHT)
        tui.type("?")
        ctx.rec("right", text(tui.wait("for the thread?"))[-7:-1])
        # On the prompt of the session: a message there would open its dialog.
        where = find(tui, "Main prompt")
        click(tui, where)
        tui.type(" clicked")
        lines = tui.wait("clicked")
        ctx.rec("click.main", text(lines)[-7:-1])
        ctx.rec("click.dialog", grep(lines, "Search actions"))
        click(tui, find(tui, "⤢"))
        lines = tui.wait("⤡")
        ctx.rec("full", [text(lines)[:4], text(lines)[-7:-1]])
        tui.send(CTRL_P)
        tui.wait("Search commands")
        tui.type("side thread")
        ctx.rec("palette.full", commands(tui.wait("Dock /btw")))
        tui.send(ESC)
        tui.wait("Dock /btw", gone=True)
        click(tui, find(tui, "⤡"))
        tui.wait("⤢")
        tui.send(CTRL_P)
        tui.type("side thread")
        ctx.rec("palette.docked", commands(tui.wait("Expand /btw")))
        tui.type(" close")
        tui.wait("Expand /btw", gone=True)
        tui.send(ENTER)
        lines = tui.wait("esc close", gone=True)
        ctx.rec("closed", text(lines)[-7:-1])
        # The thread keeps the prompt that was being typed.
        click(tui, find(tui, "/btw", last=True))
        tui.wait("Search side questions")
        tui.send(DOWN)
        tui.send(ENTER)
        ctx.rec("reopened", text(tui.wait("for the thread?"))[-7:-1])
    finally:
        tui.close()


@scenario("sidetui270", hold_for_title=0, timeout=300)
def sidetui270_picker(ctx):
    """`/btw` alone: the picker with a new question, two threads newest first, the delete that asks twice and is called
    off by a move, and the thread it deletes closed."""
    tui, sid = start(ctx, [
        {"match": "second one", "delay": 3, "text": "Second answer."},
        {"match": FOLLOW, "delay": 3, "text": "Side answer one."},
    ], rows=50)
    try:
        bare(tui, "/btw")
        lines = tui.wait("Search side questions")
        ctx.rec("empty", listed(lines, "Search side questions"))
        tui.send(ENTER)
        lines = tui.wait("Ask anything")
        ctx.rec("new", grep(lines, "Ask anything"))
        tui.type(FOLLOW)
        tui.send(ENTER, 0.1)
        tui.wait("Side answer one.", timeout=90)
        tui.wait("esc interrupt", gone=True)
        ask(tui, "second one", "Second answer.")
        ctx.rec("second", text(tui.lines(), 80, 160)[:14])
        bare(tui, "/side")
        lines = tui.wait("Search side questions")
        ctx.rec("list", listed(lines, "Search side questions"))
        tui.send(CTRL_D)
        ctx.rec("armed", listed(tui.wait("again to confirm"), "Search side questions"))
        tui.send(DOWN)
        ctx.rec("moved", listed(tui.wait("again to confirm", gone=True), "Search side questions"))
        tui.send(UP)
        tui.send(CTRL_D)
        tui.wait("again to confirm")
        tui.send(CTRL_D)
        tui.wait("second one", gone=True)
        lines = tui.wait("esc close", gone=True)
        ctx.rec("deleted", listed(lines, "Search side questions"))
        tui.send(ESC)
        ctx.rec("chip", footer(tui.wait("Search side questions", gone=True)))
    finally:
        tui.close()


@scenario("sidetui270", hold_for_title=0, timeout=300)
def sidetui270_handoff(ctx):
    """A thread hands a message over: the request in the thread's pane ("Send to main agent"), the same request out of
    sight on the chip and by its click, escape rejecting it, and the hand-off in the session once allowed."""
    call = {"name": "handoff", "args": {"message": "Add a 5-minute TTL.\nKeep the LRU cap."}}
    tui, _ = start(ctx, [
        {"match": "<handoff>", "text": "Adding the TTL."},
        {"match": "tell it", "delay": 3, "tools": [dict(call, id="call_one")]},
        {"match": "tell it", "text": "Handed over."},
        {"match": "once more", "tools": [dict(call, id="call_two")]},
        {"match": "once more", "text": "Not sent."},
    ])
    try:
        ask(tui, "tell it", answer=None)
        tui.wait("Send to main agent", timeout=90)
        ctx.rec("request", styled(tui, 80, 160, top=18))
        ctx.rec("request.main", text(tui.lines(), 0, 80)[-8:])
        # Out of sight it is the chip's, and the click brings it back.
        tui.send(LEADER)
        tui.send(LEFT)
        ctx.rec("unfocused", styled(tui, 80, 160, top=18))
        tui.send(LEADER)
        tui.send(RIGHT)
        tui.send(ENTER)
        tui.wait("Adding the TTL.", timeout=90)
        tui.wait("Handed over.", timeout=90)
        lines = tui.wait("esc interrupt", gone=True)
        ctx.rec("sent", [grep(text(lines, 0, 80), "/btw", "TTL", "Main"), grep(text(lines, 80, 160), "andoff", "Handed", "Send", "tell")])
        tui.type("once more")
        tui.send(ENTER)
        tui.wait("Send to main agent", timeout=90)
        tui.send(ESC)
        lines = tui.wait("Send to main agent", gone=True)
        ctx.rec("reject", text(lines, 80, 160)[-12:])
    finally:
        tui.close()


@scenario("sidetui270", hold_for_title=0, timeout=300)
def sidetui270_attention(ctx):
    """A thread that asks while it is closed: the chip says so, its click opens that thread. In a 130-column terminal
    the request takes its pane's width."""
    tui, _ = start(ctx, [
        {"match": "<handoff>", "text": "Adding the TTL."},
        {"match": "tell it", "delay": 5, "tools": [{"name": "handoff", "args": {"message": "Add it."}, "id": "call_one"}]},
        {"match": "tell it", "text": "Handed over."},
    ], cols=130)
    try:
        ask(tui, "tell it", answer=None)
        tui.wait("context from main", still=0.3)
        tui.send(CTRL_P)
        tui.type("side thread close")
        tui.wait("Close /btw")
        tui.send(ENTER)
        tui.wait("esc close", gone=True)
        lines = tui.wait("! /btw", timeout=90)
        ctx.rec("chip", footer(lines))
        where = find(tui, "! /btw")
        ctx.rec("chip.style", styled(tui, where[0], where[0] + 6, where[1], where[1] + 1) if where else None)
        click(tui, where)
        tui.wait("Send to main agent")
        ctx.rec("request", styled(tui, 65, 130, top=18))
    finally:
        tui.close()


@scenario("sidetui270", hold_for_title=0, timeout=300)
def sidetui270_origin(ctx):
    """A full-screen thread also asks what its main session asks, and says whose request it is."""
    tui, _ = start(ctx, [
        {"match": FOLLOW, "delay": 3, "text": "Side answer one."},
        {"match": "run it", "delay": 4, "tools": [{"name": "shell", "args": {"command": "echo hi", "description": "Say hi"}, "id": "call_run"}]},
        {"match": "run it", "text": "It ran."},
    ], config_extra={"permission": {"shell": "ask"}})
    try:
        ask(tui)
        tui.send(LEADER)
        tui.send(LEFT)
        tui.type("run it")
        tui.send(ENTER)
        click(tui, find(tui, "⤢"))
        tui.wait("Permission required", timeout=90)
        ctx.rec("request", styled(tui, 0, 160, top=18))
        click(tui, find(tui, "⤡"))
        lines = tui.wait("⤢")
        ctx.rec("docked", [grep(text(lines, 0, 80), "Permission", "from"), grep(text(lines, 80, 160), "Permission", "from Main", "follow-up")])
    finally:
        tui.close()


@scenario("sidetui270", hold_for_title=0, timeout=300)
def sidetui270_routed(ctx):
    """A thread opened by its ID: its header, `esc back` to the main session, and the lists that leave it out."""
    ctx.set_script([{"match": "Main prompt", "text": MAIN}, {"match": FOLLOW, "text": "Side answer one."}])
    ctx.make_project(config_extra=FLAG)
    ctx.start()
    _, made = ctx.call("seed.session", "POST", "/api/session", {"title": "Main title", "location": {"directory": ctx.project}}, record=False)
    sid = (made.get("data") or made)["id"]
    ctx.booted()
    mark = len(ctx.server.events)
    ctx.call("seed.prompt", "POST", f"/api/session/{sid}/prompt", {"text": "Main prompt"}, record=False)
    ctx.wait_idle(sid, start=mark)
    mark = len(ctx.server.events)
    _, made = ctx.call("seed.side", "POST", f"/api/experimental/session/{sid}/side", {"question": FOLLOW}, record=False)
    thread = (made.get("data") or made)["id"]
    ctx.wait_idle(thread, start=mark)
    ctx.stop()
    tui = Tui(ctx, ["--session", thread], cols=120, rows=50, config=STILL)
    try:
        opened(ctx, tui, "esc back")
        tui.wait("/btw · Mock One")
        tui.wait("Side answer one.")
        ctx.rec("screen", text(tui.lines())[1:])
        ctx.rec("header", styled(tui, 0, 120, top=1, bottom=6))
        tui.send(ESC)
        lines = tui.wait(MAIN)
        ctx.rec("back", [grep(lines, "esc back"), footer(lines)])
        tui.send(LEADER + "l")
        lines = tui.wait("Search sessions") or tui.lines()
        ctx.rec("sessions", grep(lines[1:], "Main title", FOLLOW))
    finally:
        tui.close()


@scenario("sidetui270", hold_for_title=0, timeout=300)
def sidetui270_off(ctx):
    """With the flag off `/btw` answers once in a dialog, as before, and escape stays in the session."""
    tui, _ = start(ctx, [{"match": FOLLOW, "delay": 4, "text": "One answer."}], flag=False, cols=120)
    try:
        slash(tui, FOLLOW)
        ctx.rec("chip", footer(tui.wait("⋯ /btw", still=0.3)))
        lines = tui.wait("One answer.", timeout=60)
        ctx.rec("answer", grep(lines, FOLLOW, "One answer.", "copy response"))
        tui.send(ESC)
        lines = tui.wait("One answer.", gone=True)
        ctx.rec("closed", footer(lines))
        tui.send(ESC)
        ctx.rec("escape", footer(tui.lines()))
        bare(tui, "/btw")
        ctx.rec("prompt", grep(tui.wait("Ask anything"), "/btw", "Ask anything"))
    finally:
        tui.close()
