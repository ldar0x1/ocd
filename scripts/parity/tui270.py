"""2.7.0's terminal UI changes, driven in a pty against the 2.7.0 binary.

Each scenario seeds what it needs through a `serve` of the same binary and state, then runs the TUI (`--standalone
--session`) in a pseudo-terminal, types, and records the screen rows that matter (dialog rows, the footer chip, a toast)
and what reached the mock provider. Waits are for text on the screen, never fixed times; rows are recorded with their
clock times and durations left out.
"""
import codecs
import fcntl
import json
import os
import re
import select
import signal
import struct
import subprocess
import sys
import termios
import threading
import time

from parity.harness import no_machine_flags
from parity.registry import scenario

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from vt_render import Screen  # noqa: E402

UP, DOWN, PAGE_UP, PAGE_DOWN = "\x1b[A", "\x1b[B", "\x1b[5~", "\x1b[6~"
CTRL_C, CTRL_P, LEADER, ENTER, ESC, NEWLINE = "\x03", "\x10", "\x18", "\r", "\x1b", "\n"
HALF_UP, HALF_DOWN = "\x1b\x15", "\x1b\x04"  # ctrl+alt+u, ctrl+alt+d


class Tui:
    """The TUI of `ctx.binary` in a pty of `cols` x `rows`."""

    def __init__(self, ctx, args=(), cols=100, rows=36, config=None):
        env = ctx.env()
        no_machine_flags(env)
        env.update({"TERM": "xterm-256color", "COLORTERM": "truecolor"})
        env.pop("NO_COLOR", None)
        if config is not None:
            folder = os.path.join(env["XDG_CONFIG_HOME"], "opencode")
            os.makedirs(folder, exist_ok=True)
            with open(os.path.join(folder, "cli.json"), "w") as f:
                json.dump(config, f)
        self.state = os.path.join(env["XDG_STATE_HOME"], "opencode")
        self.cols, self.rows = cols, rows
        self.master, slave = os.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        self.process = subprocess.Popen([ctx.binary, "--standalone", *args], cwd=ctx.project, env=env, stdin=slave,
                                        stdout=slave, stderr=slave, start_new_session=True,
                                        preexec_fn=lambda: fcntl.ioctl(0, termios.TIOCSCTTY, 0))
        os.close(slave)
        self.screen = Screen(cols, rows)
        self.lock = threading.Lock()
        self.shown, self.changed = "", time.time()
        self.done = threading.Event()
        self.reader = threading.Thread(target=self._pump, daemon=True)
        self.reader.start()

    def _pump(self):
        decoder = codecs.getincrementaldecoder("utf-8")("replace")  # a read can end inside a character
        while not self.done.is_set():
            ready, _, _ = select.select([self.master], [], [], 0.1)
            if not ready:
                continue
            try:
                data = os.read(self.master, 65536)
            except OSError:
                return
            if not data:
                return
            # A terminal answers the cursor position report the TUI asks at startup.
            for _ in range(data.count(b"\x1b[6n")):
                os.write(self.master, b"\x1b[1;1R")
            with self.lock:
                self.screen.feed(decoder.decode(data))
                # Still means the same cells: a frame that redraws nothing new (a toast's timer) doesn't count.
                text = self.screen.text()
                if text != self.shown:
                    self.shown, self.changed = text, time.time()

    def lines(self):
        with self.lock:
            return [line.rstrip() for line in self.shown.splitlines()]

    def wait(self, text, timeout=45, still=0.7, gone=False):
        """Until `text` shows (or, with `gone`, no longer shows) and the screen has been still for `still` seconds.
        Returns the screen's rows, or None when that never happened."""
        deadline = time.time() + timeout
        while time.time() < deadline:
            time.sleep(0.1)
            with self.lock:
                quiet = time.time() - self.changed
                shown = text in self.shown
            if shown != gone and quiet >= still:
                return self.lines()
        return None

    def send(self, keys, pause=0.4):
        os.write(self.master, keys.encode())
        time.sleep(pause)

    def type(self, text):
        """Printable text, a few characters at a time, so it reads as typing and not as a paste."""
        for i in range(0, len(text), 4):
            os.write(self.master, text[i:i + 4].encode())
            time.sleep(0.05)
        time.sleep(0.4)

    def close(self):
        try:
            os.write(self.master, CTRL_C.encode())
            time.sleep(0.3)
            os.write(self.master, CTRL_C.encode())
        except OSError:
            pass
        try:
            self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(self.process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            self.process.wait(timeout=10)
        self.done.set()
        self.reader.join(timeout=2)
        os.close(self.master)


CLOCK = re.compile(r"\s+\d{1,2}:\d{2} [AP]M$")
TALL = 100  # rows: a dialog then opens below a short transcript, over empty cells


def rows_after(lines, marker):
    """A dialog's non-empty rows below the one holding `marker` (its header or its search field). The scenarios open
    dialogs in a tall terminal, over empty cells, so the rows end at the first one drawn by something else: the prompt
    box or the logo below. Rows are cut at the dialog's edges (its header ends with `esc`). Clock times at a row's end
    are left out, and so is the selection bar; the current row keeps its `▪`."""
    start = next((i for i, line in enumerate(lines or []) if marker in line), None)
    if start is None:
        return None
    left = max(0, lines[start].index(marker) - 4)
    header = next((line for line in lines[max(0, start - 3):start + 1] if line.rstrip().endswith("esc")), None)
    right = len(header.rstrip()) + 4 if header else None
    out = []
    for line in lines[start + 1:]:
        if any(ch in line for ch in "█▀▄") or "┃" in line[:left]:
            break
        # The transcript's own button, at the right edge above the prompt.
        if "Jump to latest" in line:
            continue
        cell = line[left:right].strip().lstrip("┃ ").strip()
        if cell:
            out.append(CLOCK.sub("", cell))
    return out


def grep(lines, *needles):
    return [line.strip() for line in lines or [] if any(n in line for n in needles)]


def seed(ctx, title, prompts, **project):
    """A session with these prompts answered by the script, made through the binary's own server."""
    ctx.make_project(**project)
    ctx.start()
    _, made = ctx.call("seed.session", "POST", "/api/session", {"title": title, "location": {"directory": ctx.project}},
                       record=False)
    sid = (made.get("data") or made)["id"]
    ctx.booted()
    for text in prompts:
        mark = len(ctx.server.events)
        ctx.call("seed.prompt", "POST", f"/api/session/{sid}/prompt", {"text": text}, record=False)
        ctx.wait_idle(sid, start=mark)
    ctx.stop()
    return sid


def opened(ctx, tui, ready=None):
    """Until the TUI shows the session (`ready`) and has its location's data: the prompt names the model once the
    server's boot is through (ocd's debug build takes a few seconds longer than the reference there)."""
    lines = tui.wait(ready, timeout=90) if ready else tui.lines()
    if lines is not None:
        lines = tui.wait("Mock One", timeout=90)
    if lines is None:
        ctx.rec("TIMEOUT waiting for the TUI", tui.lines())
    return lines


def slash_ready(tui):
    """Until the slash popup has the server's commands too (they pad every row to the longest name)."""
    tui.type("/automation")
    tui.wait("create an automation")
    tui.send("\x7f" * len("/automation"))
    tui.wait("create an automation", gone=True)


@scenario("tui270", hold_for_title=0, timeout=240)
def tui270_revert_keep_files(ctx):
    """`Revert (keep files)` in the message dialog (#76246), and the fork dialog after it (#71885)."""
    ctx.set_script([{"text": "Answer one."}, {"text": "Answer two."}, {"text": "Answer three."}])
    sid = seed(ctx, "Three prompts", ["First prompt", "Second prompt", "Third prompt"])
    tui = Tui(ctx, ["--session", sid], rows=TALL)
    try:
        opened(ctx, tui, "Answer three.")
        # The timeline, newest first; the second row is the second prompt.
        tui.send(LEADER + "g")
        ctx.rec("timeline", rows_after(tui.wait("Search timeline"), "Search timeline"))
        tui.send(DOWN)
        tui.send(ENTER)
        ctx.rec("actions", rows_after(tui.wait("Search actions"), "Search actions"))
        tui.type("keep")
        ctx.rec("actions.keep", rows_after(tui.wait("keep"), "keep"))
        tui.send(ENTER)
        # The reverted prompt comes back as the draft once the server has staged the revert.
        tui.wait("messages reverted")
        lines = tui.wait("Second prompt")
        ctx.rec("reverted", grep(lines, "reverted", "to restore", "Answer", "prompt")[:8])
        # With the draft cleared, the fork dialog lists what is left.
        tui.send(CTRL_C)
        tui.wait("Second prompt", gone=True)
        tui.type("/fork")
        tui.wait("Fork session")
        tui.send(ENTER)
        ctx.rec("fork", rows_after(tui.wait("Search"), "Search"))
    finally:
        tui.close()


@scenario("tui270", hold_for_title=0, timeout=240)
def tui270_revert_pending_files(ctx):
    """A staged revert that still has files to restore: `Revert (keep files)` says so, warns and changes nothing
    (#76246); the fork dialog lists only the prompts before it (#71885)."""
    ctx.set_script([
        {"text": "Answer one."},
        {"tools": [{"name": "write", "args": {"path": "$PROJECT/notes.txt", "content": "fresh\n"}}]},
        {"text": "Wrote it."},
        {"text": "Answer three."},
    ])
    sid = seed(ctx, "Pending", ["First prompt", "Write the file", "Third prompt"], git_repo=True,
               config_extra={"permission": {"*": "allow"}})
    notes = os.path.join(ctx.project, "notes.txt")
    ctx.rec("written", os.path.exists(notes))
    tui = Tui(ctx, ["--session", sid], rows=TALL)
    try:
        opened(ctx, tui, "Answer three.")
        # Revert the prompt that wrote the file, restoring files.
        tui.send(LEADER + "g")
        tui.wait("Search timeline")
        tui.send(DOWN)
        tui.send(ENTER)
        tui.wait("Search actions")
        tui.send(DOWN)
        tui.send(ENTER)
        lines = tui.wait("messages reverted")
        ctx.rec("reverted", grep(lines, "reverted", "notes.txt", "to restore"))
        ctx.rec("restored", not os.path.exists(notes))
        tui.wait("Write the file")
        tui.send(CTRL_C)
        tui.wait("Write the file", gone=True)
        # The first prompt's actions now say a file revert is pending.
        tui.send(LEADER + "g")
        ctx.rec("timeline", rows_after(tui.wait("Search timeline"), "Search timeline"))
        tui.send(DOWN)
        tui.send(DOWN)
        tui.send(ENTER)
        ctx.rec("actions", rows_after(tui.wait("Search actions"), "Search actions"))
        tui.type("keep")
        tui.send(ENTER)
        lines = tui.wait("Replacing the pending revert")
        # The toast's own cells, from its left border: the transcript beside it is not part of it.
        toast = grep(lines, "Replacing the pending revert", "Send a message or run")
        ctx.rec("toast", [line[line.rindex("┃", 0, line.rindex("┃")):] for line in toast])
        ctx.rec("still.reverted", grep(lines, "reverted", "notes.txt", "to restore"))
        tui.type("/fork")
        tui.wait("Fork session")
        tui.send(ENTER)
        ctx.rec("fork", rows_after(tui.wait("Search"), "Search"))
    finally:
        tui.close()


@scenario("tui270", hold_for_title=0, timeout=240)
def tui270_side_question(ctx):
    """`/side` is `/btw` (#76909): the slash popup's row, the footer chip while the question is out (#69819) and the
    answer with its math drawn (#71493)."""
    ctx.set_script([{"delay": 6, "text": "Because $E=mc^2$ holds.\n\n$$\na^2 + b^2 = c^2\n$$"}])
    sid = seed(ctx, "Side", [])
    tui = Tui(ctx, ["--session", sid], rows=30, config={"animations": False})
    try:
        opened(ctx, tui)
        slash_ready(tui)
        tui.type("/si")
        # Every row of the popup: the alias first, then the ranking of the rest.
        lines = tui.wait("/side")
        ctx.rec("popup", [line.strip() for line in lines or [] if line.strip().startswith("┃ /")])
        tui.type("de why is that?")
        tui.send(ENTER)
        lines = tui.wait("⋯ /btw", still=0.3)
        ctx.rec("chip", [line[line.index("⋯"):] for line in lines or [] if "⋯ /btw" in line])
        lines = tui.wait("copy response", timeout=60)
        start = next((i for i, line in enumerate(lines or []) if "why is that?" in line), None)
        ctx.rec("answer", None if start is None else [line.strip() for line in lines[start:start + 12] if line.strip()][:5])
        ctx.rec("chip.after", grep(lines, "⋯ /btw"))
        tui.send(ESC)
        ctx.rec("closed", grep(tui.wait("copy response", gone=True), "/btw"))
    finally:
        tui.close()
    ctx.rec("requests", len(ctx.mock.main_requests()))


@scenario("tui270", hold_for_title=0, timeout=240)
def tui270_reasoning_math(ctx):
    """Math in reasoning (#71493): inline and display math drawn like in an answer."""
    ctx.set_script([{"reasoning": "Energy is $E=mc^2$.\n\n$$\na^2 + b^2 = c^2\n$$\n", "text": "Done with $x^2$."}])
    sid = seed(ctx, "Math", [])
    tui = Tui(ctx, ["--session", sid], rows=30, config={"session": {"thinking": "show", "verbosity": "medium"}})
    try:
        opened(ctx, tui)
        tui.type("Explain")
        tui.send(ENTER)
        lines = tui.wait("Done with")
        start = next((i for i, line in enumerate(lines or []) if "Thought" in line), None)
        end = next((i for i, line in enumerate(lines or []) if "Done with" in line), None)
        ctx.rec("reasoning", None if start is None or end is None else [line.rstrip() for line in lines[start + 1:end + 1]])
    finally:
        tui.close()


@scenario("tui270", hold_for_title=0, timeout=240)
def tui270_typed_skill(ctx):
    """A skill typed as `@skill-id`, not picked from the popup (#71331), is attached like a picked one."""
    ctx.set_script([{"text": "Okay."}])
    skill = "---\nname: triage\ndescription: Sort incoming issues\n---\n\nTriage body: label each issue.\n"
    sid = seed(ctx, "Skill", [], files={".opencode/skills/triage/SKILL.md": skill})
    tui = Tui(ctx, ["--session", sid], rows=30)
    try:
        opened(ctx, tui)
        tui.type("use @triage")
        ctx.rec("popup", grep(tui.wait("Sort incoming issues"), "Sort incoming issues"))
        tui.type(", please")
        tui.send(ENTER)
        lines = tui.wait("Okay.")
        ctx.rec("message", grep(lines, "use @triage", "skill"))
    finally:
        tui.close()
    # The messages only: the tool list is another batch's (2.7.0 removes `webfetch`).
    sent = [r["body"] for r in ctx.mock.main_requests() if isinstance(r["body"], dict)]
    ctx.rec("llm", [[m for m in body.get("messages", []) if m.get("role") != "system"] for body in sent])


@scenario("tui270", hold_for_title=0, timeout=240)
def tui270_stash_title(ctx):
    """A stash entry is titled by its first line that isn't blank (#67988)."""
    ctx.set_script([])
    ctx.make_project()
    tui = Tui(ctx, rows=TALL)
    try:
        opened(ctx, tui)
        tui.send(NEWLINE + NEWLINE)
        tui.type("   Review payouts")
        tui.send(NEWLINE)
        tui.type("second line")
        for title in ("Stash prompt", "Stash list"):
            tui.send(CTRL_P)
            tui.wait("Search")
            tui.type(title)
            tui.wait(title)
            tui.send(ENTER)
        ctx.rec("stash", rows_after(tui.wait("delete"), "Search"))
        path = os.path.join(tui.state, "prompt-stash.jsonl")
        ctx.rec("file", [json.loads(line)["prompt"]["text"] for line in open(path)] if os.path.exists(path) else None)
    finally:
        tui.close()


@scenario("tui270", hold_for_title=0, timeout=240)
def tui270_page_scroll(ctx):
    """Page keys move the transcript by its height and half-page keys by half of it (#69374)."""
    long = "\n\n".join(f"Paragraph {i} of the long answer." for i in range(1, 41))
    ctx.set_script([{"text": long}, {"text": long.replace("Paragraph", "Second")}])
    sid = seed(ctx, "Long", ["First prompt", "Second prompt"])
    tui = Tui(ctx, ["--session", sid], rows=30)

    def span(label):
        time.sleep(0.3)
        lines = tui.wait("of the long answer")
        seen = [m.group(0) for line in lines or [] for m in [re.search(r"(Paragraph|Second) \d+", line)] if m]
        ctx.rec(label, [seen[0], seen[-1], len(seen)] if seen else None)

    try:
        opened(ctx, tui, "Second 40")
        span("bottom")
        for label, key in [("page.up", PAGE_UP), ("page.up.again", PAGE_UP), ("page.down", PAGE_DOWN),
                           ("half.up", HALF_UP), ("half.down", HALF_DOWN)]:
            tui.send(key)
            span(label)
    finally:
        tui.close()


@scenario("tui270", hold_for_title=0, timeout=240)
def tui270_connect_search(ctx):
    """`/connect` finds the Google AI Ultra plan by its related product names (#75797)."""
    ctx.set_script([])
    ctx.make_project()
    tui = Tui(ctx, rows=TALL)
    try:
        opened(ctx, tui)
        tui.type("/connect")
        tui.send(ENTER)
        # The list is there once its last popular row is.
        tui.wait("Gemini API key")
        typed = ""
        for query in ("agy", "antigravity", "anti", "gemini"):
            if typed:
                # "anti" would be found in the query before it.
                tui.send("\x7f" * len(typed))
                tui.wait(typed, gone=True)
            tui.type(query)
            typed = query
            ctx.rec(query, rows_after(tui.wait(query), query))
    finally:
        tui.close()


@scenario("tui270", hold_for_title=0, timeout=240)
def tui270_history_trim(ctx):
    """A full prompt history is trimmed from what the file holds (#76153): fifty entries stay, the oldest goes."""
    ctx.set_script([{"text": "Okay."}])
    sid = seed(ctx, "History", [])
    entry = lambda i: {"text": f"entry {i}", "files": [], "agents": [], "skills": [], "pasted": [], "mode": "normal"}  # noqa: E731
    state = os.path.join(ctx.env()["XDG_STATE_HOME"], "opencode")
    os.makedirs(state, exist_ok=True)
    path = os.path.join(state, "prompt-history.jsonl")
    with open(path, "w") as f:
        f.write("".join(json.dumps(entry(i), separators=(",", ":")) + "\n" for i in range(1, 51)))
    tui = Tui(ctx, ["--session", sid], rows=30)
    try:
        opened(ctx, tui)
        # Another terminal saves a prompt after this one loaded its history.
        with open(path, "a") as f:
            f.write(json.dumps(entry("other"), separators=(",", ":")) + "\n")
        tui.type("newest prompt")
        tui.send(ENTER)
        tui.wait("Okay.")
        time.sleep(0.5)
        texts = [json.loads(line)["text"] for line in open(path) if line.strip()]
        ctx.rec("history", {"count": len(texts), "first": texts[:1], "last": texts[-2:]})
        tui.send(UP)
        ctx.rec("recall", grep(tui.wait("newest prompt"), "newest prompt")[-1:])
    finally:
        tui.close()

