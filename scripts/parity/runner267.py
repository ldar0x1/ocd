"""opencode 2.6.7's runner and server fixes (batch S4 of the 2.6.7 catch-up): a step that finishes `stop` with no
visible output gets a nudge and runs again, and a third in a row fails with `empty-response` (#73539); the first
streamed delta is published at once (#72486); listing a session's pending permissions doesn't boot a location that
isn't live (#72908); a prompt to a deleted session is a 404; and a config PATCH deleting a key the global file doesn't
have leaves the file alone (#73160).

Compared against the official 2.6.7 binary with the mock model. No scenario turns on `all` or `machines`."""
import os
import shutil
import time

from parity.registry import scenario

NUDGE = "Your previous response had no visible output. Continue and produce a visible response."


def _messages(ctx, sid):
    """The session's messages: type, finish, content parts, a synthetic message's text, and any error."""
    data = ctx.data("messages.raw", "GET", f"/api/session/{sid}/message", record=False)
    items = data.get("items", data) if isinstance(data, dict) else data
    out = []
    for m in items or []:
        entry = {"type": m.get("type")}
        if m.get("type") == "assistant":
            entry["finish"] = m.get("finish")
            entry["content"] = [(p.get("type"), p.get("text")) for p in m.get("content") or []]
        if m.get("type") in ("user", "synthetic"):
            entry["text"] = m.get("text")
        if m.get("error"):
            entry["error"] = {"type": m["error"].get("type"), "message": m["error"].get("message")}
        out.append(entry)
    return out


def _failure(ctx, sid, start):
    """The session's terminal execution event since `start`: its type and error."""
    ev = ctx.server.wait_event(lambda e: e.get("type", "").startswith("session.execution.")
                               and e.get("type") != "session.execution.started"
                               and e.get("data", {}).get("sessionID") == sid, timeout=30, start=start)
    if ev is None:
        return None
    error = (ev.get("data") or {}).get("error") or {}
    return {"type": ev.get("type"), "error": {"type": error.get("type"), "message": error.get("message")} if error else None}


@scenario("runner267", hold_for_title=0)
def runner267_empty_stop(ctx):
    """A response with only reasoning, then one with only whitespace text: each gets the nudge as a synthetic message
    and the next request ends with it. Then three empty responses in a row: the third fails the turn with
    `empty-response` "Response remained empty after two continuations" after two nudges, and new input starts a new
    streak."""
    ctx.set_script([
        {"match": "think only", "reasoning": "Thinking through the change"},
        {"match": "no visible output", "text": "Finished."},
        {"match": "blank text", "text": "  \n\t "},
        {"match": "blank text", "text": "Finished again."},
        {"match": "keep going", "reasoning": "Still thinking"},
        {"match": "keep going", "reasoning": "Still thinking"},
        {"match": "keep going", "reasoning": "Still thinking"},
        {"match": "a new response", "reasoning": "Still thinking"},
        {"match": "a new response", "text": "Done at last."},
    ])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session()
    ctx.prompt(sid, "think only")
    ctx.prompt(sid, "blank text")
    mark = len(ctx.server.events)
    ctx.prompt(sid, "keep going")
    ctx.rec("keep going.terminal", _failure(ctx, sid, mark))
    ctx.prompt(sid, "a new response")
    ctx.rec("requests", len(ctx.mock.main_requests()))
    ctx.rec("messages", _messages(ctx, sid))
    ctx.record_llm()


@scenario("runner267", hold_for_title=0)
def runner267_first_delta(ctx):
    """A text streamed in three chunks at once: the first chunk is published as its own `session.text.delta` and the
    other two batch behind it (2.6.4 published one delta with all three)."""
    ctx.set_script([{"match": "stream it", "text": ["Hel", "lo ", "there."]}])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session()
    mark = len(ctx.server.events)
    ctx.prompt(sid, "stream it")
    deltas = [(e.get("data") or {}).get("delta") for e in ctx.server.events[mark:]
              if e.get("type") == "session.text.delta" and (e.get("data") or {}).get("sessionID") == sid]
    ctx.rec("deltas", deltas)
    ctx.rec("messages", _messages(ctx, sid))


@scenario("runner267", hold_for_title=0)
def runner267_permission_list(ctx):
    """A session in a subdirectory that was never booted and is then deleted: its pending permissions list as 200
    `{"data": []}` (2.6.4 booted the location and answered 404), the session itself still reads, and an unknown session
    is a 404."""
    ctx.set_script([{"text": "Hi."}])
    ctx.make_project(files={"wt/keep.txt": "x\n"})
    ctx.start()
    wt = os.path.join(ctx.project, "wt")
    sid = ctx.data("session.create", "POST", "/api/session", {"location": {"directory": wt}})["id"]
    shutil.rmtree(wt)
    ctx.call("permission.list.deleted", "GET", f"/api/session/{sid}/permission")
    ctx.call("permission.list.deleted.again", "GET", f"/api/session/{sid}/permission")
    ctx.call("session.get.deleted", "GET", f"/api/session/{sid}")
    ctx.call("permission.list.unknown", "GET", "/api/session/ses_000000000000aaaaaaaaaaaaaa/permission")
    main = ctx.create_session("session.create.main")
    ctx.call("permission.list.live", "GET", f"/api/session/{main}/permission")


@scenario("runner267", hold_for_title=0)
def runner267_prompt_deleted(ctx):
    """A prompt to a session that was just deleted is `SessionNotFoundError` (404), with or without `resume`, and so is
    a synthetic message and a compaction."""
    ctx.set_script([{"text": "Hi."}])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session()
    ctx.call("session.delete", "DELETE", f"/api/session/{sid}")
    ctx.call("prompt.deleted", "POST", f"/api/session/{sid}/prompt", {"text": "hello"})
    ctx.call("prompt.deleted.no-resume", "POST", f"/api/session/{sid}/prompt", {"text": "hello", "resume": False})
    ctx.call("synthetic.deleted", "POST", f"/api/session/{sid}/synthetic", {"text": "note"})
    ctx.call("compact.deleted", "POST", f"/api/session/{sid}/compact", {})
    time.sleep(0.5)
    ctx.rec("requests", len(ctx.mock.main_requests()))


@scenario("runner267")
def runner267_config_null_delete(ctx):
    """`PATCH /api/experimental/config` deleting `shell` and `experimental.mcp_apps` from a global file that has
    neither leaves the file as it was (2.6.4 added an empty `experimental` block); setting and then deleting
    `mcp_apps` leaves `experimental: {}`."""
    from parity.config251 import CONFIG, _global_config, _write_global

    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    _write_global(ctx, '{\n  // keep this comment\n  $PROVIDERS\n}\n')
    for label, body in [
        ("patch.delete-missing", {"shell": None, "experimental": {"mcp_apps": None}}),
        ("patch.set", {"shell": None, "experimental": {"mcp_apps": False}}),
        ("patch.delete-present", {"experimental": {"mcp_apps": None}}),
        ("patch.delete-again", {"shell": None, "experimental": {"mcp_apps": None}}),
    ]:
        status, data = ctx.call(label, "PATCH", CONFIG, body, record=False)
        with open(_global_config(ctx)) as f:
            ctx.rec(label, {"status": status, "body": data if status != 204 else None, "file": f.read()})
