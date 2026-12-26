"""opencode 2.6.7's failed-tool text (#72674, batch S6 of the 2.6.7 catch-up): a failed tool stores and shows its
cause's message, cut to the tool output limits, and the tool's own message only when the cause has none. These
scenarios fail the file tools on files and folders this user can't open or write, glob and grep in a folder it can't
list, the shell in a missing working directory, webfetch on a closed port and on HTTP errors, a missing skill and
subagent session, and a Code Mode tool called at the top level (the repair note comes first, then the resolved
message), and record each failed call's stored type and message and what the model was sent for it.

Compared against the official 2.6.7 binary. No scenario turns on `all` or `machines`."""
import os
import re
import stat

from parity.registry import scenario

PORT = re.compile(r"127\.0\.0\.1:\d+")


def _failures(ctx, sid):
    """Each tool part of the session: tool, status, and the stored error's type and message."""
    _, page = ctx.call("messages", "GET", f"/api/session/{sid}/message", record=False)
    out = []
    for message in (page or {}).get("data", []):
        for part in message.get("content") or []:
            if part.get("type") != "tool":
                continue
            state = part.get("state") or {}
            error = state.get("error")
            entry = {"tool": part.get("tool") or part.get("name"), "status": state.get("status")}
            if isinstance(error, dict):
                entry["type"] = error.get("type")
                entry["error"] = PORT.sub("127.0.0.1:<port>", error.get("message") or "")
            out.append(entry)
    return out


def _model_saw(ctx):
    """What the model was sent for each tool call."""
    out = []
    for request in ctx.mock.main_requests():
        for message in (request.get("body") or {}).get("messages") or []:
            if message.get("role") == "tool":
                content = message.get("content")
                out.append(PORT.sub("127.0.0.1:<port>", content) if isinstance(content, str) else content)
    return out


def _run(ctx, calls, files=None, setup=None, config_extra=None, prompt="go"):
    turns = [{"tools": [{"name": name, "id": f"call_{i}", "args": args}]} for i, (name, args) in enumerate(calls)]
    ctx.set_script(turns + [{"text": "Done."}])
    extra = {"shell": "/bin/bash", "permission": {"*": "allow"}}
    extra.update(config_extra or {})
    ctx.make_project(files=files or {}, config_extra=extra)
    locked = setup(ctx.project) if setup else []
    try:
        ctx.start()
        sid = ctx.create_session()
        mark = len(ctx.server.events)
        ctx.prompt(sid, prompt, wait=False)
        ctx.wait_idle(sid, start=mark, timeout=120)
        ctx.rec("failures", _failures(ctx, sid))
        ctx.rec("llm.tool-results", _model_saw(ctx))
    finally:
        # Open everything again, so the project can be removed and recreated for the other binary.
        for path in locked:
            os.chmod(path, stat.S_IRWXU)


def _lock(project):
    """locked.txt and lockeddir/ can't be opened; rodir/ can't be written into."""
    paths = []
    for name, mode in [("locked.txt", 0), ("lockeddir", 0), ("rodir", stat.S_IRUSR | stat.S_IXUSR)]:
        path = os.path.join(project, name)
        os.chmod(path, mode)
        paths.append(path)
    return paths


FILES = {"locked.txt": "secret\n", "lockeddir/inner.txt": "inner\n", "rodir/existing.txt": "old\n",
         "blocker": "a file, not a folder\n"}


@scenario("errors267", hold_for_title=0, timeout=240)
def errors267_file_tools(ctx):
    """read, write and edit on a file this user can't open, a folder it can't list or write into, and a path through
    a regular file: the local file system's failure has no message of its own, so each keeps the tool's message, type
    `tool.execution`."""
    if os.geteuid() == 0:
        ctx.rec("skipped", "running as root, permissions are not enforced")
        return
    calls = [
        ("read", {"path": "locked.txt"}),
        ("read", {"path": "lockeddir"}),
        ("read", {"path": "lockeddir/inner.txt"}),
        ("write", {"path": "$PROJECT/blocker/x.txt", "content": "x\n"}),
        ("write", {"path": "$PROJECT/rodir/new.txt", "content": "x\n"}),
        ("write", {"path": "$PROJECT/locked.txt", "content": "x\n"}),
        ("edit", {"path": "$PROJECT/locked.txt", "oldString": "secret", "newString": "public"}),
        ("edit", {"path": "$PROJECT/rodir/existing.txt", "oldString": "old", "newString": "new"}),
    ]
    _run(ctx, calls, files=FILES, setup=_lock)


@scenario("errors267", hold_for_title=0, timeout=240)
def errors267_search_shell(ctx):
    """glob and grep in a folder this user can't list, and the shell in a missing working directory and in a path
    that is a file."""
    if os.geteuid() == 0:
        ctx.rec("skipped", "running as root, permissions are not enforced")
        return
    calls = [
        ("glob", {"pattern": "*.txt", "path": "lockeddir"}),
        ("grep", {"pattern": "inner", "path": "lockeddir"}),
        ("glob", {"pattern": "*.txt", "path": "blocker"}),
        ("shell", {"command": "true", "workdir": "nope"}),
        ("shell", {"command": "true", "workdir": "blocker"}),
    ]
    _run(ctx, calls, files=FILES, setup=_lock)


@scenario("errors267", hold_for_title=0, timeout=240)
def errors267_fetch_skill(ctx):
    """webfetch on a closed port and on an HTTP 404 and 500, a skill that doesn't exist, a subagent session that
    doesn't exist, and an MCP resource on a server that isn't there."""
    ctx.mock.routes["/missing"] = (404, {"error": "nope"})
    ctx.mock.routes["/broken"] = (500, {"error": "down"})
    base = f"http://127.0.0.1:{ctx.mock.port}"
    calls = [
        ("webfetch", {"url": "http://127.0.0.1:9/closed", "format": "text"}),
        ("webfetch", {"url": f"{base}/missing", "format": "text"}),
        ("webfetch", {"url": f"{base}/broken", "format": "text"}),
        ("skill", {"id": "nope"}),
        ("subagent", {"description": "Resume", "prompt": "go on", "agent": "general",
                      "sessionID": "ses_000000000000aaaaaaaaaaaaaa"}),
        ("opencode_read_mcp_resource", {"server": "nowhere", "uri": "file:///x"}),
    ]
    _run(ctx, calls)
