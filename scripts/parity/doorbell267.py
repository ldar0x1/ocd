"""opencode 2.6.7's durable session doorbell (#67630): `session_v2.doorbell` records owed drains. Every admission that
asks for a wake rings it in its own commit (`resume: false` rings nothing), a drain's claim takes it, a user stop
silences it even when pending work stays, an interrupt with `resume` rings it again only for control-boundary work
and the successor drains with `input` scope, and every boot moves `session_inbox.wake_on_restart` marks (written by
older binaries sharing the database) into doorbells before the restart sweep (the managed service's,
`serve --service`), which drains ringing sessions and silences a stale one. Each step records the session's doorbell and claim, the inbox rows and the turns the mock saw."""
import json
import os
import sqlite3
import time

from parity.artifact import database
from parity.registry import scenario
from parity.session225 import _service_password


def state(ctx, label, sessions):
    """`sessions`: alias -> session ID. Records each session's doorbell, claim and inbox rows."""
    con = sqlite3.connect(database(ctx), timeout=10)
    try:
        out = {}
        for alias, sid in sessions.items():
            row = con.execute("SELECT doorbell, time_suspended IS NOT NULL FROM session_v2 WHERE id = ?", (sid,)).fetchone()
            inbox = con.execute(
                "SELECT type, delivery, wake_on_restart, payload FROM session_inbox WHERE session_id = ? ORDER BY enqueued_seq",
                (sid,)).fetchall()
            out[alias] = {
                "doorbell": row[0] if row else None,
                "claimed": bool(row[1]) if row else None,
                "inbox": [{"type": t, "delivery": d, "wake_on_restart": w, "text": json.loads(p).get("text")}
                          for t, d, w, p in inbox],
            }
    finally:
        con.close()
    ctx.rec(label, out)


def turns(ctx, label, ordered=True):
    """The last user text of every main request the mock answered, in order (sorted when sessions race)."""
    out = []
    for r in ctx.mock.main_requests():
        users = [m for m in (r.get("body") or {}).get("messages") or [] if m.get("role") == "user"]
        content = users[-1].get("content") if users else None
        if isinstance(content, list):
            content = " ".join(p.get("text", "") for p in content if isinstance(p, dict))
        out.append(content)
    ctx.rec(label, out if ordered else sorted(out, key=str))


def quiet(ctx, sid, seconds=2.0):
    """Waits out a turn that should not start; records whether one did."""
    mark = len(ctx.server.events)
    time.sleep(seconds)
    started = [e for e in ctx.server.events[mark:]
               if e.get("type") == "session.execution.started" and e.get("data", {}).get("sessionID") == sid]
    return len(started)


def running(ctx, count, timeout=30):
    """Waits until the mock received the `count`th main request: the turn is in flight (its answer is delayed)."""
    deadline = time.time() + timeout
    while time.time() < deadline and len(ctx.mock.main_requests()) < count:
        time.sleep(0.05)
    time.sleep(0.3)


def service(ctx):
    """Starts the managed service, which owns restart continuity (only `serve --service` runs the restart sweep)."""
    ctx.stop()
    _service_password(ctx)
    port = 47000 + (os.getpid() % 1000)
    ctx.start(["--service", "--port", str(port), "--hostname", "127.0.0.1"])


def setup(ctx, script):
    ctx.set_script(script)
    ctx.make_project()
    ctx.start()
    return ctx.create_session(title="Fixed")


@scenario("doorbell267", hold_for_title=0, timeout=180)
def doorbell267_admissions(ctx):
    """A prompt admitted with `resume: false` rings nothing and stays in the inbox; a synthetic notice that resumes
    rings, drains and leaves the doorbell quiet; moving a queued prompt to steer rings and a poke-free inbox update to
    queue does not; a prompt drains both."""
    sid = setup(ctx, [{"text": "First."}, {"text": "Second."}, {"text": "Third."}])
    s = {"session": sid}
    ctx.call("prompt.parked", "POST", f"/api/session/{sid}/prompt", {"text": "parked prompt", "resume": False})
    ctx.rec("parked.started", quiet(ctx, sid))
    state(ctx, "after.parked", s)
    mark = len(ctx.server.events)
    ctx.call("synthetic.wake", "POST", f"/api/session/{sid}/synthetic", {"text": "waking notice"})
    ctx.wait_idle(sid, start=mark)
    state(ctx, "after.synthetic", s)
    ctx.call("prompt.queued", "POST", f"/api/session/{sid}/prompt",
             {"text": "queued prompt", "resume": False, "delivery": "queue"})
    state(ctx, "after.queued", s)
    items = ctx.data("inbox", "GET", f"/api/session/{sid}/inbox")
    mark = len(ctx.server.events)
    ctx.call("inbox.steer", "PATCH", f"/api/session/{sid}/inbox/{items[-1]['id']}", {"delivery": "steer"})
    ctx.wait_idle(sid, start=mark)
    state(ctx, "after.steer", s)
    turns(ctx, "turns")
    ctx.call("messages", "GET", f"/api/session/{sid}/message?order=asc")


@scenario("doorbell267", hold_for_title=0, timeout=180)
def doorbell267_stop_silences(ctx):
    """A prompt queued while a turn runs rings the doorbell; a user stop silences it, so the queued prompt stays in
    the inbox and nothing starts it, not even the managed service's restart sweep. A stop while idle silences too, and a later prompt
    rings again and drains both."""
    sid = setup(ctx, [{"text": "Slow answer.", "delay": 3}, {"text": "Prompt answered."}, {"text": "Queued answered."}])
    s = {"session": sid}
    mark = len(ctx.server.events)
    ctx.call("prompt.slow", "POST", f"/api/session/{sid}/prompt", {"text": "slow work"})
    running(ctx, 1)
    ctx.call("prompt.queued", "POST", f"/api/session/{sid}/prompt", {"text": "queued meanwhile", "delivery": "queue"})
    state(ctx, "running", s)
    ctx.call("interrupt", "POST", f"/api/session/{sid}/interrupt")
    ctx.wait_idle(sid, start=mark)
    ctx.rec("after.stop.started", quiet(ctx, sid))
    state(ctx, "after.stop", s)
    service(ctx)
    ctx.rec("after.restart.started", quiet(ctx, sid, 3.0))
    state(ctx, "after.restart", s)
    # A plain server again (the service asks for its password).
    ctx.stop()
    ctx.start()
    ctx.call("interrupt.idle", "POST", f"/api/session/{sid}/interrupt")
    state(ctx, "after.idle.stop", s)
    ctx.prompt(sid, "go on")
    state(ctx, "after.prompt", s)
    turns(ctx, "turns")


@scenario("doorbell267", hold_for_title=0, timeout=180)
def doorbell267_resume_input(ctx):
    """`interrupt?resume=true` with a steer and a queued prompt pending: the doorbell rings again for the steer and
    the successor drains with `input` scope, so the queued prompt follows it in the same busy period. With only a
    queued prompt pending, nothing is resumed and the prompt waits."""
    sid = setup(ctx, [
        {"text": "Slow answer.", "delay": 3},
        {"text": "Steer answered."},
        {"text": "Queued answered."},
        {"text": "Slow again.", "delay": 3},
    ])
    s = {"session": sid}
    mark = len(ctx.server.events)
    ctx.call("prompt.slow", "POST", f"/api/session/{sid}/prompt", {"text": "slow work"})
    running(ctx, 1)
    ctx.call("prompt.queued", "POST", f"/api/session/{sid}/prompt", {"text": "queued prompt", "delivery": "queue"})
    ctx.call("prompt.steer", "POST", f"/api/session/{sid}/prompt", {"text": "steer prompt", "delivery": "steer"})
    ctx.call("interrupt.resume", "POST", f"/api/session/{sid}/interrupt?resume=true")
    deadline = time.time() + 30
    while time.time() < deadline and len(ctx.mock.main_requests()) < 3:
        time.sleep(0.2)
    time.sleep(1.5)
    state(ctx, "after.resume", s)
    turns(ctx, "turns.resume")

    mark = len(ctx.server.events)
    ctx.call("prompt.slow2", "POST", f"/api/session/{sid}/prompt", {"text": "slow work again"})
    running(ctx, 4)
    ctx.call("prompt.queued2", "POST", f"/api/session/{sid}/prompt", {"text": "queued alone", "delivery": "queue"})
    ctx.call("interrupt.resume2", "POST", f"/api/session/{sid}/interrupt?resume=true")
    ctx.wait_idle(sid, start=mark)
    ctx.rec("parked.started", quiet(ctx, sid))
    state(ctx, "after.parked", s)
    turns(ctx, "turns.all")


@scenario("doorbell267", hold_for_title=0, timeout=180)
def doorbell267_restart_transfer(ctx):
    """A database an older binary marked: a pending prompt whose inbox row has `wake_on_restart` set. The next boot
    (the managed service) moves the mark into the session's doorbell and drains it; a session whose doorbell rings with nothing pending is
    silenced without a turn; a doorbell rung for a pending prompt (no mark) drains too."""
    marked = setup(ctx, [{"text": "Marked drained."}, {"text": "Rung drained."}])
    stale = ctx.create_session(label="session.create.stale", title="Stale")
    rung = ctx.create_session(label="session.create.rung", title="Rung")
    s = {"marked": marked, "stale": stale, "rung": rung}
    ctx.call("prompt.marked", "POST", f"/api/session/{marked}/prompt", {"text": "owed before the restart", "resume": False})
    ctx.call("prompt.rung", "POST", f"/api/session/{rung}/prompt", {"text": "rung before the restart", "resume": False})
    ctx.stop()
    con = sqlite3.connect(database(ctx), timeout=10)
    try:
        con.execute("UPDATE session_inbox SET wake_on_restart = 1 WHERE session_id = ?", (marked,))
        con.execute("UPDATE session_v2 SET doorbell = 1 WHERE id IN (?, ?)", (stale, rung))
        con.commit()
    finally:
        con.close()
    state(ctx, "seeded", s)
    service(ctx)
    deadline = time.time() + 30
    while time.time() < deadline and len(ctx.mock.main_requests()) < 2:
        time.sleep(0.2)
    time.sleep(2)
    state(ctx, "after.boot", s)
    turns(ctx, "turns", ordered=False)
