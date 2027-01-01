"""opencode 2.7.0's `/btw` side threads (batch S27 of the 2.7.0 catch-up, #69799), the core and server side: the three
`experimental.session.side.*` routes (create, list, metadata), a thread as a fork that is marked where no metadata
update reaches, titled and prompted with the question after the side-thread notice, left out of the session list and
deleted with its session; the `handoff` tool, which only a thread is offered (after the tools its session has, so the
thread's request repeats the main session's), asks whatever a blanket allow says and queues the message on the main
session beside the thread's own questions; edits and agents other than `explore` refused in a thread whatever the
rules allow; a thread copying the history from the latest summary on; and the plugin `opencode.tool.handoff` after
`opencode.tool.question`.

Each scenario runs with `side_threads` off and on (`experimental.side_threads` in the project's config, and once
through `OPENCODE_FLAGS=side_threads`): the core and the routes never read the flag, in 2.7.0 or here, so the pairs
record the same.

Compared against the official 2.7.0 binary with the mock model. No scenario turns on `all` or `machines`.

Masks for what other batches of the catch-up still owe; each is left out of both dumps, so the scenarios compare
everything else:
- `webfetch` among the tools a request offers (2.7.0 no longer offers it to the model directly: the web fetch batch);
- the instructions' hashes, in `session.instructions.updated` and in `session.forked` (2.7.0's prompt texts), and the
  text of the compaction prompt;
- the write tool's `metadata.files` (#74327, the tools batch's);
- `session.created`, which carries the binary's version."""
import os
import time

from parity.artifact246 import answer_permissions
from parity.registry import scenario

MISSING = "ses_000000000000aaaaaaaaaaaaaa"
SIDE_KEY = "$opencode_experimental_side"


def _start(ctx, script, flag, permission=None):
    ctx.set_script(script)
    extra = {}
    if permission is not None:
        extra["permission"] = permission
    if flag == "config":
        extra["experimental"] = {"side_threads": True}
    if flag == "env":
        ctx.env_extra = dict(ctx.env_extra or {}, OPENCODE_FLAGS="side_threads")
    ctx.make_project(config_extra=extra, files={"notes.txt": "one\n"})
    ctx.start()
    sid = ctx.create_session()
    _, flags = ctx.call("flag", "GET", "/api/experimental/flag", record=False)
    flags = flags.get("data", flags) if isinstance(flags, dict) else flags
    ctx.rec("flag.side_threads", (flags or {}).get("side_threads") if isinstance(flags, dict) else flags)
    return sid


def _durable(event):
    """Durable events, without `session.created` and `session.instructions.updated` (see the masks); and the
    permission events."""
    kind = event.get("type", "")
    if kind in ("session.created", "session.instructions.updated"):
        return False
    return bool(event.get("durable")) or kind.startswith("permission.")


def _masked(value):
    """`value` without the write tool's `metadata.files` (see the masks)."""
    if isinstance(value, dict):
        return {k: _masked(v) for k, v in value.items() if not (k == "files" and "truncated" in value)}
    if isinstance(value, list):
        return [_masked(v) for v in value]
    return value


def _events(ctx):
    """The events `_durable` keeps, each session's durable ones in `seq` order; a `session.forked` names the
    instructions it copied without their hashes."""
    durable, ephemeral = {}, []
    for event in ctx.events():
        if not _durable(event):
            continue
        event = _masked(event)
        if event.get("type") == "session.forked" and isinstance((event.get("data") or {}).get("instructions"), dict):
            event = {**event, "data": {**event["data"], "instructions": sorted(event["data"]["instructions"])}}
        aggregate = (event.get("durable") or {}).get("aggregateID")
        (durable.setdefault(aggregate, []) if aggregate else ephemeral).append(event)
    ctx.rec("events.durable", [e for items in durable.values() for e in sorted(items, key=lambda e: e["durable"].get("seq", 0))])
    ctx.rec("events.ephemeral", ephemeral)


def _messages(ctx, label, sid):
    """A session's messages in order: type, text, description and metadata, an assistant's content, a compaction's
    summary."""
    _, page = ctx.call("messages.raw", "GET", f"/api/session/{sid}/message?order=asc", record=False)
    items = page.get("data", page) if isinstance(page, dict) else page
    items = items.get("items", items) if isinstance(items, dict) else items
    out = []
    for m in items or []:
        if not isinstance(m, dict):
            out.append(m)
            continue
        entry = {"type": m.get("type")}
        for key in ("text", "description", "metadata", "summary", "delivery"):
            if m.get(key) is not None:
                entry[key] = m[key]
        if m.get("type") == "assistant":
            entry["content"] = [
                {k: p.get(k) for k in ("type", "text", "name", "input", "state") if p.get(k) is not None}
                for p in m.get("content") or []]
            for part in entry["content"]:
                state = part.get("state")
                if isinstance(state, dict):
                    part["state"] = {k: state.get(k) for k in ("status", "content", "output", "error") if state.get(k) is not None}
        out.append(entry)
    ctx.rec(label, out)
    return out


def _prompt(message):
    """A request's message, the compaction prompt by name only (see the masks)."""
    content = message.get("content")
    if isinstance(content, str) and content.startswith("You MUST summarize the conversation above"):
        return {**message, "content": "<compaction prompt>"}
    return message


def _requests(ctx, sessions, label="llm"):
    """What each session's requests to the model carried, session by session (requests of two sessions that run at
    once arrive in no fixed order): the tools in the order sent, the `handoff` definition, and the conversation."""
    by_session = {}
    for r in ctx.mock.main_requests():
        header = next((v for k, v in r["headers"].items() if k.lower() == "x-opencode-session-id"), None)
        by_session.setdefault(header, []).append(r["body"])
    out = []
    for name, sid in sessions:
        entries = []
        for body in by_session.pop(sid, []):
            if not isinstance(body, dict):
                entries.append(body)
                continue
            tools = body.get("tools", []) or []
            names = [t.get("function", {}).get("name", "?") for t in tools]
            entries.append({
                "tools": [name for name in names if name != "webfetch"],
                "handoff": [t.get("function") for t in tools if t.get("function", {}).get("name") == "handoff"],
                "messages": [_prompt(m) for m in body.get("messages", []) if m.get("role") != "system"],
            })
        out.append({"session": name, "requests": entries})
    out.append({"other sessions": sorted(len(v) for v in by_session.values())})
    ctx.rec(label, out)
    return by_session


def _prefix(ctx, thread, main):
    """Whether the thread's requests repeat the main session's: the same system prompt, and the main session's tools
    first, unchanged and in the same order."""
    bodies = {}
    for r in ctx.mock.main_requests():
        header = next((v for k, v in r["headers"].items() if k.lower() == "x-opencode-session-id"), None)
        if isinstance(r["body"], dict):
            bodies.setdefault(header, []).append(r["body"])
    if not bodies.get(thread) or not bodies.get(main):
        ctx.rec("prefix", "missing request")
        return
    system = lambda body: [m for m in body.get("messages", []) if m.get("role") == "system"]
    tools = lambda body: body.get("tools", []) or []
    last = bodies[main][-1]
    ctx.rec("prefix", [{
        "same system": system(body) == system(last),
        "main tools lead": tools(body)[:len(tools(last))] == tools(last),
        "added": [t.get("function", {}).get("name") for t in tools(body)[len(tools(last)):]],
    } for body in bodies[thread]])


def _listed(ctx, label, query=""):
    """The IDs `session.list` answers."""
    _, page = ctx.call("list.raw", "GET", f"/api/session{query}", record=False)
    items = page.get("data", page) if isinstance(page, dict) else page
    items = items.get("items", items) if isinstance(items, dict) else items
    ctx.rec(label, [s.get("id") for s in items or [] if isinstance(s, dict)])


def _side(ctx, sid, question, label="side.create", wait=True):
    mark = len(ctx.server.events)
    status, body = ctx.call(label, "POST", f"/api/experimental/session/{sid}/side", {"question": question})
    thread = (body.get("data") or {}).get("id") if isinstance(body, dict) and status == 200 else None
    if thread and wait:
        ctx.wait_idle(thread, start=mark)
    return thread, mark


def _thread(ctx, flag):
    """A question opens a thread: its title, fork and metadata, the notice and the question in it, what the model was
    sent (the main session's tools, then `handoff`), the hand-off queued on the main session and answered there, the
    routes that list and describe threads, metadata that can't set or clear the mark, a fork of a thread that is no
    thread, and the thread deleted with its session."""
    sid = _start(ctx, [
        {"match": "First question", "text": "First answer"},
        {"match": "<side-thread>", "tools": [{"name": "handoff", "args": {"message": "Use the other approach"}, "id": "call_handoff"}]},
        {"match": "<side-thread>", "text": "Passed on"},
        {"match": "<handoff>", "text": "Taking the other approach."},
        {"match": "Main follow-up", "text": "Still here."},
    ], flag, permission={"handoff": "allow"})
    ctx.prompt(sid, "First question")
    main_mark = len(ctx.server.events)
    thread, _ = _side(ctx, sid, "Why that\n  approach?")
    # The hand-off wakes the main session once the thread's tool has run.
    ctx.wait_idle(sid, start=main_mark)
    ctx.prompt(sid, "Main follow-up")
    ctx.call("thread.get", "GET", f"/api/session/{thread}")
    _messages(ctx, "thread.messages", thread)
    _messages(ctx, "main.messages", sid)
    _requests(ctx, [("main", sid), ("thread", thread)])
    _prefix(ctx, thread, sid)
    ctx.call("side.list", "GET", f"/api/experimental/session/{sid}/side")
    ctx.call("side.list.thread", "GET", f"/api/experimental/session/{thread}/side")
    ctx.call("side.metadata.thread", "GET", f"/api/experimental/session/{thread}/side/metadata")
    ctx.call("side.metadata.main", "GET", f"/api/experimental/session/{sid}/side/metadata")
    _listed(ctx, "session.list")
    _listed(ctx, "session.list.forks", "?parentID=null")
    # Metadata can't clear the mark, and never shows it.
    ctx.call("thread.metadata.set", "PATCH", f"/api/session/{thread}", {"metadata": {"note": "keep", SIDE_KEY: False}})
    ctx.call("thread.get.after", "GET", f"/api/session/{thread}")
    ctx.call("side.metadata.thread.after", "GET", f"/api/experimental/session/{thread}/side/metadata")
    # A fork of a thread is an ordinary session, which metadata can't mark either.
    promoted = ctx.data("thread.fork", "POST", f"/api/session/{thread}/fork", {})
    promoted = promoted.get("id") if isinstance(promoted, dict) else None
    if promoted:
        ctx.call("promoted.metadata", "GET", f"/api/experimental/session/{promoted}/side/metadata")
        ctx.call("promoted.metadata.set", "PATCH", f"/api/session/{promoted}", {"metadata": {"note": "keep", SIDE_KEY: True}})
        ctx.call("promoted.get", "GET", f"/api/session/{promoted}")
        ctx.call("promoted.metadata.after", "GET", f"/api/experimental/session/{promoted}/side/metadata")
        _listed(ctx, "session.list.promoted")
    ctx.call("side.list.after", "GET", f"/api/experimental/session/{sid}/side")
    # Deleting the session deletes its threads; the promoted fork is its own session.
    ctx.call("main.delete", "DELETE", f"/api/session/{sid}")
    ctx.call("thread.get.deleted", "GET", f"/api/session/{thread}")
    if promoted:
        ctx.call("promoted.get.kept", "GET", f"/api/session/{promoted}")
    time.sleep(1)
    _events(ctx)


def _asks(ctx, flag):
    """Under a blanket allow the hand-off still asks, with the message to approve: once sends it, and a reject ends
    the thread's turn and sends nothing. In between, the thread's edits and agents other than `explore` are refused
    whatever the rules allow, while it reads; the main session is refused nothing."""
    sid = _start(ctx, [
        {"match": "First question", "text": "First answer"},
        {"match": "<side-thread>", "tools": [{"name": "handoff", "args": {"message": "Rename foo to render"}, "id": "call_one"}]},
        {"match": "<side-thread>", "tools": [
            {"name": "write", "args": {"path": "$PROJECT/made.txt", "content": "made\n"}, "id": "call_write"}]},
        {"match": "<side-thread>", "tools": [
            {"name": "edit", "args": {"path": "$PROJECT/notes.txt", "oldString": "one", "newString": "two"}, "id": "call_edit"}]},
        {"match": "<side-thread>", "tools": [
            {"name": "subagent", "args": {"agent": "general", "description": "Change it", "prompt": "Change the file"}, "id": "call_general"}]},
        {"match": "<side-thread>", "tools": [{"name": "read", "args": {"path": "$PROJECT/notes.txt"}, "id": "call_read"}]},
        {"match": "<side-thread>", "tools": [{"name": "handoff", "args": {"message": "And delete bar"}, "id": "call_two"}]},
        {"match": "<handoff>", "text": "Renaming."},
        {"match": "Now write", "tools": [
            {"name": "write", "args": {"path": "$PROJECT/main.txt", "content": "main\n"}, "id": "call_main_write"}]},
        {"match": "Now write", "text": "Written."},
    ], flag, permission={"*": "allow"})
    ctx.prompt(sid, "First question")
    main_mark = len(ctx.server.events)
    thread, mark = _side(ctx, sid, "Rename it to render", wait=False)
    decisions = iter(["once", "reject"])
    answer_permissions(ctx, thread, mark, lambda request: next(decisions, "reject"))
    ctx.wait_idle(sid, start=main_mark)
    _messages(ctx, "thread.messages", thread)
    ctx.prompt(sid, "Now write")
    _messages(ctx, "main.messages", sid)
    ctx.call("inbox.main", "GET", f"/api/session/{sid}/inbox")
    ctx.rec("files", {name: os.path.exists(os.path.join(ctx.project, name)) for name in ("made.txt", "main.txt")})
    with open(os.path.join(ctx.project, "notes.txt")) as f:
        ctx.rec("notes.txt", f.read())
    _requests(ctx, [("main", sid), ("thread", thread)])
    _events(ctx)


def _refusals(ctx, flag):
    """What the routes refuse: a thread of a session with nothing to copy (400 `empty_session`), of a session that
    doesn't exist (404), an empty or missing question (400); listing and describing a session that doesn't exist
    (404); and a session with no threads, an ordinary fork and a subagent, which are no threads."""
    sid = _start(ctx, [{"match": "First question", "text": "First answer"}], flag)
    ctx.call("side.create.empty", "POST", f"/api/experimental/session/{sid}/side", {"question": "Anything?"})
    ctx.call("side.create.missing", "POST", f"/api/experimental/session/{MISSING}/side", {"question": "Anything?"})
    ctx.call("side.create.no-question", "POST", f"/api/experimental/session/{sid}/side", {"question": ""})
    ctx.call("side.create.no-body", "POST", f"/api/experimental/session/{sid}/side", {})
    ctx.call("side.create.number", "POST", f"/api/experimental/session/{sid}/side", {"question": 5})
    ctx.call("side.create.bad-id", "POST", "/api/experimental/session/nope/side", {"question": "Anything?"})
    ctx.call("side.list.missing", "GET", f"/api/experimental/session/{MISSING}/side")
    ctx.call("side.metadata.missing", "GET", f"/api/experimental/session/{MISSING}/side/metadata")
    ctx.call("side.list.none", "GET", f"/api/experimental/session/{sid}/side")
    ctx.call("side.metadata.none", "GET", f"/api/experimental/session/{sid}/side/metadata")
    ctx.prompt(sid, "First question")
    fork = ctx.data("fork", "POST", f"/api/session/{sid}/fork", {})
    fork = fork.get("id") if isinstance(fork, dict) else None
    ctx.call("side.metadata.fork", "GET", f"/api/experimental/session/{fork}/side/metadata")
    ctx.call("side.list.fork", "GET", f"/api/experimental/session/{fork}/side")
    child = ctx.data("child", "POST", "/api/session", {"parentID": sid})
    child = child.get("id") if isinstance(child, dict) else None
    ctx.call("side.metadata.child", "GET", f"/api/experimental/session/{child}/side/metadata")
    # Metadata can't make a fork a thread, whichever way the key is spelled out.
    ctx.call("fork.metadata.set", "PATCH", f"/api/session/{fork}", {"metadata": {SIDE_KEY: True, "a": 1}})
    ctx.call("fork.get", "GET", f"/api/session/{fork}")
    ctx.call("side.metadata.fork.after", "GET", f"/api/experimental/session/{fork}/side/metadata")
    ctx.call("side.list.after", "GET", f"/api/experimental/session/{sid}/side")
    created = ctx.data("create.marked", "POST", "/api/session", {"metadata": {SIDE_KEY: True, "b": 2}, "location": {"directory": ctx.project}})
    created = created.get("id") if isinstance(created, dict) else None
    ctx.call("side.metadata.created", "GET", f"/api/experimental/session/{created}/side/metadata")
    _listed(ctx, "session.list")
    plugins = ctx.data("plugins", "GET", "/api/plugin", record=False)
    ids = [p.get("id") for p in plugins or [] if isinstance(p, dict)]
    at = ids.index("opencode.tool.question") if "opencode.tool.question" in ids else -1
    ctx.rec("plugin.after-question", ids[at + 1] if 0 <= at < len(ids) - 1 else None)


def _summary(ctx, flag):
    """A thread copies the history from the latest summary on; two threads list newest first, and a thread's own
    thread lists under it; none is in the session list, and deleting the session deletes them all."""
    sid = _start(ctx, [
        {"match": "Before summary", "text": "Answer one"},
        {"text": "## Objective\n- Side summary"},
        {"match": "After summary", "text": "Answer two"},
        {"match": "What next?", "text": "Next is this."},
        {"match": "And then?", "text": "Then that."},
        {"match": "Deeper?", "text": "Deeper still."},
    ], flag)
    ctx.prompt(sid, "Before summary")
    mark = len(ctx.server.events)
    ctx.call("compact", "POST", f"/api/session/{sid}/compact", {})
    ctx.wait_idle(sid, start=mark)
    ctx.prompt(sid, "After summary")
    first, _ = _side(ctx, sid, "What next?")
    _messages(ctx, "first.messages", first)
    second, _ = _side(ctx, sid, "And then?   " + "x" * 90)
    ctx.call("second.get", "GET", f"/api/session/{second}")
    nested, _ = _side(ctx, first, "Deeper?")
    ctx.call("side.list", "GET", f"/api/experimental/session/{sid}/side")
    ctx.call("side.list.first", "GET", f"/api/experimental/session/{first}/side")
    ctx.call("side.metadata.nested", "GET", f"/api/experimental/session/{nested}/side/metadata")
    _listed(ctx, "session.list")
    _listed(ctx, "session.list.all", f"?directory={ctx.project}")
    _requests(ctx, [("main", sid), ("first", first), ("second", second), ("nested", nested)])
    ctx.call("main.delete", "DELETE", f"/api/session/{sid}")
    for label, thread in (("first", first), ("second", second), ("nested", nested)):
        ctx.call(f"{label}.get.deleted", "GET", f"/api/session/{thread}")
    _listed(ctx, "session.list.after")


def _register(body, name, doc, flags=("", "config")):
    for flag in flags:
        suffix = {"": "", "config": "_flag", "env": "_env"}[flag]

        def run(ctx, flag=flag):
            body(ctx, flag)

        run.__name__ = f"side270_{name}{suffix}"
        run.__doc__ = doc + {"": " `side_threads` off.", "config": " `side_threads` on in the config.",
                             "env": " `side_threads` on through `OPENCODE_FLAGS`."}[flag]
        scenario("side270")(run)


_register(_thread, "thread", "A thread with a hand-off, start to end.", flags=("", "config", "env"))
_register(_asks, "asks", "A hand-off that asks, and what a thread is refused.")
_register(_refusals, "refusals", "What the three routes refuse, and what is no thread.")
_register(_summary, "summary", "A thread after a summary, and threads of threads.")
