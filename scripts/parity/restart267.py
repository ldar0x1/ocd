"""opencode 2.6.7's restart sweep on the durable doorbell (#67630, `session/execution/restart.ts`), run by the managed
service (`serve --service`) on a database seeded as a crash leaves it. Phase 1 abandons the subtree under a deleted
parent (`abandonSubtrees`: claim, resume attempts and doorbell cleared, its running job rows deleted); a settled report
owed to an abandoned parent, here a dead Code Mode worker, reaches its inbox without waking it (2.6.4 dropped it) and
the worker is marked closed; a cancelled subagent child whose claim and doorbell survived is abandoned for good while
its parent gets the cancelled report; a ringing `agent()` child of a run no boot resumed is abandoned in Phase 1b; and
Phase 4 drains what still rings. Each step records the sessions' doorbell, claim, resume attempts, closed marker, inbox
rows and job rows, and the turns the mock saw."""
import json
import sqlite3
import time

from parity.artifact import database
from parity.doorbell267 import quiet, service, setup, turns
from parity.registry import scenario

# Fixed notification IDs (message ID shaped), so both runs name the same rows.
WORKER_REPORT = "msg_0123456789abRestart267Wkr1"
CANCELLED_ROW = "msg_0123456789abRestart267Cnc1"
ORPHAN_SHELL = "msg_0123456789abRestart267Shl1"


def state(ctx, label, sessions):
    con = sqlite3.connect(database(ctx), timeout=10)
    try:
        out = {}
        for alias, sid in sessions.items():
            row = con.execute(
                "SELECT doorbell, time_suspended IS NOT NULL, resume_attempts, metadata FROM session_v2 WHERE id = ?",
                (sid,)).fetchone()
            inbox = con.execute(
                "SELECT type, delivery, payload FROM session_inbox WHERE session_id = ? ORDER BY enqueued_seq",
                (sid,)).fetchall()
            jobs = con.execute(
                "SELECT notification_id, kind, status FROM job WHERE session_id = ?1 OR child_session_id = ?1 "
                "ORDER BY notification_id", (sid,)).fetchall()
            metadata = json.loads(row[3]) if row and row[3] else {}
            marker = metadata.get("codemodeAgent") if isinstance(metadata, dict) else None
            out[alias] = {
                "doorbell": row[0] if row else None,
                "claimed": bool(row[1]) if row else None,
                "resume_attempts": row[2] if row else None,
                "closed": (marker or {}).get("closed"),
                "inbox": [{"type": t, "delivery": d, "text": json.loads(p).get("text")} for t, d, p in inbox],
                "jobs": [list(j) for j in jobs],
            }
    finally:
        con.close()
    ctx.rec(label, out)


def subagent_recovery(parent, child, description):
    return {"kind": "subagent", "parentSessionID": parent, "childSessionID": child, "agent": "general",
            "description": description}


@scenario("restart267", hold_for_title=0, timeout=240)
def restart267_abandon(ctx):
    """Seeded after a crash: an orphaned child (its parent deleted) claimed, ringing and with attempts counted, with a
    grandchild whose running shell job survived; a dead Code Mode worker owed a settled report from its own child; a
    cancelled subagent child that kept its claim and a ringing doorbell for a pending prompt; a ringing `agent()` child
    of a run no boot resumes. The managed service's boot abandons all four trees without a turn, delivers the worker's
    report quietly and the cancelled report to its parent, which drains it."""
    root = setup(ctx, [{"text": "Cancel acknowledged."}, {"text": "Extra."}])
    gone = ctx.create_session(label="session.create.gone", title="Deleted parent")
    orphan = ctx.create_session(label="session.create.orphan", parentID=gone, title="Orphan")
    grandchild = ctx.create_session(label="session.create.grandchild", parentID=orphan, title="Grandchild")
    worker_parent = ctx.create_session(label="session.create.worker_parent", title="Worker parent")
    worker = ctx.create_session(label="session.create.worker", parentID=worker_parent, title="Worker")
    helper = ctx.create_session(label="session.create.helper", parentID=worker, title="Worker's child")
    cancelled = ctx.create_session(label="session.create.cancelled", parentID=root, title="Cancelled child")
    agent = ctx.create_session(label="session.create.agent", parentID=root, title="Agent child")
    s = {"root": root, "orphan": orphan, "grandchild": grandchild, "worker": worker, "helper": helper,
         "cancelled": cancelled, "agent": agent}
    for alias in ("orphan", "cancelled", "agent"):
        ctx.call(f"prompt.{alias}", "POST", f"/api/session/{s[alias]}/prompt",
                 {"text": f"owed to the {alias}", "resume": False})
    ctx.stop()
    now = int(time.time() * 1000)
    con = sqlite3.connect(database(ctx), timeout=10)
    try:
        con.execute("DELETE FROM session_v2 WHERE id = ?", (gone,))
        con.execute("UPDATE session_v2 SET time_suspended = ?, resume_attempts = 2, doorbell = 1 WHERE id = ?",
                    (now, orphan))
        con.execute("UPDATE session_v2 SET time_suspended = ?, doorbell = 1 WHERE id = ?", (now, cancelled))
        con.execute("UPDATE session_v2 SET doorbell = 1 WHERE id = ?", (agent,))
        con.execute("UPDATE session_v2 SET metadata = ? WHERE id = ?", (json.dumps(
            {"codemodeAgent": {"childID": worker, "structured": False, "kind": "worker"}}), worker))
        con.execute("UPDATE session_v2 SET metadata = ? WHERE id = ?", (json.dumps(
            {"codemodeAgent": {"childID": agent, "structured": False, "kind": "agent",
                               "runID": "cm_restart267_gone"}}), agent))
        rows = [
            (ORPHAN_SHELL, "sh_restart267", grandchild, None, "shell", "sleep 9", "running", None,
             {"kind": "shell", "sessionID": grandchild, "shellID": "sh_restart267", "command": "sleep 9"}),
            (WORKER_REPORT, helper, worker, helper, "subagent", "Helper", "completed", "worker report",
             subagent_recovery(worker, helper, "Helper")),
            (CANCELLED_ROW, cancelled, root, cancelled, "subagent", "Cancelled", "cancelled", None,
             subagent_recovery(root, cancelled, "Cancelled")),
        ]
        for nid, jid, owner, child, kind, title, status, output, recovery in rows:
            con.execute(
                "INSERT INTO job (notification_id, id, session_id, child_session_id, kind, title, status, output, error,"
                " recovery, time_created, time_updated) VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?, ?)",
                (nid, jid, owner, child, kind, title, status, output, json.dumps(recovery), now, now))
        con.commit()
    finally:
        con.close()
    state(ctx, "seeded", s)
    service(ctx)
    deadline = time.time() + 30
    while time.time() < deadline and len(ctx.mock.main_requests()) < 1:
        time.sleep(0.2)
    ctx.rec("agent.started", quiet(ctx, agent, 3.0))
    state(ctx, "after.boot", s)
    turns(ctx, "turns", ordered=False)
