"""opencode 2.7.0's permissions (batch S7 of the 2.7.0 catch-up): `read` and `edit` rules and managed policy
statements that name an absolute path match a file asked for by its path relative to the project (#75588), the
request keeping the relative path; the session and worktree tools ask before they act (`opencode_session_rename`,
`_move`, `_create`, `_prompt`, `_interrupt`, `edit` for `worktree_create`, `external_directory` for a session created
outside the project; #77044, #77048, #77050); and a permission answered twice is gone the second time (#75987).

Compared against the official 2.7.0 binary. Not observable here: a reply whose rules can't be saved (the database
would have to fail), two replies racing each other, Windows path rules and environment names, and the default
shell following `SHELL` (the server would have to change its own environment): ocd's own tests cover those. No
scenario turns on `all` or `machines`."""
import os
import time

from parity.codemode230 import execute
from parity.harness import TERMINAL
from parity.registry import scenario
from parity.tools245 import _tool_results
from parity.tools264 import _llm_tool_results


def _answer(ctx, sid, mark, decide=lambda data: "once", timeout=120):
    """Answers every permission the turn asks until the session is idle, and returns what was asked. `decide` gives
    the decision, or the whole reply (a rejection with feedback)."""
    answered, asked = set(), []

    def next_event(e):
        if e.get("type") == "permission.asked":
            return e["data"]["id"] not in answered
        return e.get("type") in TERMINAL and e.get("data", {}).get("sessionID") == sid

    deadline = time.time() + timeout
    while time.time() < deadline:
        ev = ctx.server.wait_event(next_event, timeout=max(0.1, deadline - time.time()), start=mark)
        if ev is None or ev.get("type") != "permission.asked":
            break
        data = ev["data"]
        answered.add(data["id"])
        asked.append({k: data.get(k) for k in ("action", "resources", "save", "metadata", "message")})
        decision = decide(data)
        ctx.call("permission.reply", "POST", f"/api/session/{data['sessionID']}/permission/{data['id']}/reply",
                 decision if isinstance(decision, dict) else {"decision": decision}, record=False)
    ctx.wait_idle(sid, start=mark, timeout=max(1, deadline - time.time()))
    return asked


def _turn(ctx, script, text, config_extra, files=None, git_repo=False, decide=lambda data: "once"):
    ctx.set_script(script)
    ctx.make_project(files=files, config_extra=config_extra, git_repo=git_repo)
    ctx.start()
    sid = ctx.create_session()
    mark = len(ctx.server.events)
    ctx.prompt(sid, text, wait=False)
    ctx.rec("asked", _answer(ctx, sid, mark, decide=decide))
    return sid


def _read(path, call):
    return {"name": "read", "id": call, "args": {"path": path}}


def _write(path, call):
    return {"name": "write", "id": call, "args": {"path": path, "content": "new\n"}}


@scenario("permission270", hold_for_title=0)
def permission270_absolute_rules(ctx):
    """Rules naming absolute paths under the project: a relative `read` of the denied file is refused, one that asks
    is asked for by its relative path, and an `edit` under a denied folder is refused; the last matching rule wins
    whichever way it is written. Files outside the rules are read and written without asking."""
    root = ctx.project
    permission = {
        "*": "allow",
        "read": {"*": "allow", f"{root}/secret.txt": "deny", f"{root}/ask.txt": "ask",
                 f"{root}/private/*": "deny", f"{root}/private/public.txt": "allow", "private/again.txt": "deny"},
        "edit": {"*": "allow", f"{root}/locked/*": "deny", f"{root}/locked/open.txt": "allow"},
    }
    sid = _turn(ctx, [
        {"tools": [_read("secret.txt", "call_secret")]},
        {"tools": [_read("./sub/../secret.txt", "call_dotted")]},
        {"tools": [_read("ask.txt", "call_ask")]},
        {"tools": [_read("private/a.txt", "call_private")]},
        {"tools": [_read("private/public.txt", "call_public")]},
        {"tools": [_read("private/again.txt", "call_again")]},
        {"tools": [_read("plain.txt", "call_plain")]},
        {"tools": [_write("locked/a.txt", "call_locked")]},
        {"tools": [_write("locked/open.txt", "call_open")]},
        {"tools": [_write("free.txt", "call_free")]},
        {"text": "Done."},
    ], "read them", {"permission": permission}, files={
        "secret.txt": "secret\n", "ask.txt": "ask\n", "plain.txt": "plain\n", "sub/keep.txt": "x\n",
        "private/a.txt": "a\n", "private/public.txt": "public\n", "private/again.txt": "again\n",
        "locked/keep.txt": "x\n",
    })
    ctx.rec("results", _tool_results(ctx, sid))
    ctx.rec("llm.tool-results", _llm_tool_results(ctx))
    ctx.rec("written", sorted(name for name in ("locked/a.txt", "locked/open.txt", "free.txt")
                              if os.path.exists(os.path.join(root, name))))


@scenario("permission270", hold_for_title=0)
def permission270_absolute_policy(ctx):
    """Managed policy statements naming absolute paths: `tool.use` refuses a relative read and edit,
    `experimental.tool.auto` makes an allowed edit ask every time (`metadata.required`, nothing to save), and
    `experimental.permission.save` drops what an asked edit would save. A wildcard before the project folder matches
    too. The saved approvals afterwards hold only the edit that could be saved."""
    root = ctx.project
    policies = [
        {"action": "tool.use", "resource": f"read:{root}/secret.txt", "effect": "deny"},
        {"action": "tool.use", "resource": f"edit:{root}/locked/*", "effect": "deny"},
        {"action": "tool.use", "resource": "read:*/wild/*", "effect": "deny"},
        {"action": "experimental.tool.auto", "resource": f"edit:{root}/auto.txt", "effect": "deny"},
        {"action": "experimental.permission.save", "resource": f"edit:{root}/nosave.txt", "effect": "deny"},
    ]
    permission = {"*": "allow", "edit": {"*": "allow", "nosave.txt": "ask", "save.txt": "ask"}}
    sid = _turn(ctx, [
        {"tools": [_read("secret.txt", "call_secret")]},
        {"tools": [_read("wild/key.txt", "call_wild")]},
        {"tools": [_read("plain.txt", "call_plain")]},
        {"tools": [_write("locked/a.txt", "call_locked")]},
        {"tools": [_write("auto.txt", "call_auto")]},
        {"tools": [_write("nosave.txt", "call_nosave")]},
        {"tools": [_write("save.txt", "call_save")]},
        {"tools": [_write("free.txt", "call_free")]},
        {"text": "Done."},
    ], "edit them", {"permission": permission, "policies": policies}, files={
        "secret.txt": "secret\n", "plain.txt": "plain\n", "wild/key.txt": "key\n", "locked/keep.txt": "x\n",
    }, decide=lambda data: "always")
    ctx.rec("results", _tool_results(ctx, sid))
    ctx.rec("llm.tool-results", _llm_tool_results(ctx))
    ctx.call("permission.saved", "GET", "/api/permission/saved")


SESSION_ACTIONS = ("opencode_session_rename", "opencode_session_move", "opencode_session_create",
                   "opencode_session_prompt", "opencode_session_interrupt")


def _session_program():
    return "\n".join([
        "const out = {}",
        "const run = async (name, call) => { out[name] = await call().then((v) => v, (e) => `${e.name}: ${e.message}`) }",
        "await run('blank', () => tools.opencode.session.rename({ title: '   ' }))",
        "await run('rename', () => tools.opencode.session.rename({ title: 'Renamed here' }))",
        "await run('create', async () => {",
        "  const made = await tools.opencode.session.create({ title: 'side', directory: 'sub', prompt: 'hello there' })",
        "  out.side = made.sessionID",
        "  return [made.sessionID.startsWith('ses_'), made.directory.endsWith('/sub')]",
        "})",
        "await run('missing', () => tools.opencode.session.create({ directory: 'nowhere' }))",
        "await run('prompt', () => tools.opencode.session.prompt({ sessionID: out.side, text: 'one more', queue: true }))",
        "await run('unknown', () => tools.opencode.session.prompt({ sessionID: 'ses_missing', text: 'hi' }))",
        "await run('interrupt', () => tools.opencode.session.interrupt({ sessionID: out.side }))",
        "await run('self', () => tools.opencode.session.interrupt({ sessionID }))",
        "await run('move', () => tools.opencode.session.move({ directory: 'sub' }))",
        "delete out.side",
        "return out",
    ])


def _sessions(ctx):
    sessions = ctx.data("sessions.raw", "GET", "/api/session", record=False)
    items = sessions.get("items", sessions) if isinstance(sessions, dict) else sessions
    return sorted(((s.get("title") or ""), (s.get("location") or {}).get("directory")) for s in items or [])


@scenario("permission270", hold_for_title=0, timeout=240)
def permission270_session_tools_ask(ctx):
    """The session tools ask before they act, each under its own action, with the session or directory as the
    resource, `*` to save and the call's input as metadata. What fails before the ask still fails without one (a
    blank title, an unknown session, a session interrupting itself); a missing directory is asked for first."""
    permission = {"*": "allow", **{action: "ask" for action in SESSION_ACTIONS}}
    sid = _turn(ctx, [
        {"tools": [execute(_session_program(), "call_sessions")]},
        {"text": "Done."},
        {"text": "Side answer."},
        {"text": "Side again."},
    ], "work on sessions", {"permission": permission}, files={"sub/keep.txt": "x\n"})
    ctx.rec("llm.tool-results", _llm_tool_results(ctx)[:1])
    ctx.rec("sessions", _sessions(ctx))
    ctx.call("session.get", "GET", f"/api/session/{sid}")


@scenario("permission270", hold_for_title=0, timeout=240)
def permission270_session_tools_deny(ctx):
    """The same program with every session action denied: each tool leaves the Code Mode catalog, so a call is an
    unknown tool, nothing is asked, and nothing is renamed, created or moved."""
    permission = {"*": "allow", **{action: "deny" for action in SESSION_ACTIONS}}
    sid = _turn(ctx, [
        {"tools": [execute(_session_program(), "call_sessions")]},
        {"text": "Done."},
    ], "work on sessions", {"permission": permission}, files={"sub/keep.txt": "x\n"})
    ctx.rec("llm.tool-results", _llm_tool_results(ctx)[:1])
    ctx.rec("sessions", _sessions(ctx))
    ctx.call("session.get", "GET", f"/api/session/{sid}")


RENAME_TWICE = "\n".join([
    "const first = await tools.opencode.session.rename({ title: 'First name' })",
    "const second = await tools.opencode.session.rename({ title: 'Second name' })",
    "return [first, second]",
])


@scenario("permission270", hold_for_title=0, timeout=240)
def permission270_session_tools_default(ctx):
    """The default `build` agent allows every action it has no rule for, the session actions included: nothing is
    asked and nothing is saved."""
    sid = _turn(ctx, [
        {"tools": [execute(RENAME_TWICE, "call_rename")]},
        {"text": "Done."},
    ], "rename twice", {"permission": {"execute": "allow"}}, decide=lambda data: "always")
    ctx.rec("llm.tool-results", _llm_tool_results(ctx)[:1])
    ctx.call("permission.saved", "GET", "/api/permission/saved")
    ctx.call("session.get", "GET", f"/api/session/{sid}")


@scenario("permission270", hold_for_title=0, timeout=240)
def permission270_session_rename_always(ctx):
    """`opencode_session_rename` set to ask: "Allow always" saves `*` for the action, and the next rename goes
    through unasked."""
    sid = _turn(ctx, [
        {"tools": [execute(RENAME_TWICE, "call_rename")]},
        {"text": "Done."},
    ], "rename twice", {"permission": {"*": "allow", "opencode_session_rename": "ask"}}, decide=lambda data: "always")
    ctx.rec("llm.tool-results", _llm_tool_results(ctx)[:1])
    ctx.call("permission.saved", "GET", "/api/permission/saved")
    ctx.call("session.get", "GET", f"/api/session/{sid}")


@scenario("permission270", hold_for_title=0, timeout=240)
def permission270_session_create_outside(ctx):
    """A session created outside the project asks `external_directory` for the folder first, then
    `opencode_session_create`; with `external_directory` denied it is refused before either."""
    outside = os.path.join(os.path.dirname(ctx.project), "outside270")
    os.makedirs(outside, exist_ok=True)
    code = "\n".join([
        f"const made = await tools.opencode.session.create({{ title: 'out', directory: {outside!r} }})",
        "  .then((v) => [v.sessionID.startsWith('ses_'), v.directory.endsWith('/outside270')], (e) => `${e.name}: ${e.message}`)",
        "return made",
    ])
    permission = {"*": "allow", "external_directory": "ask", "opencode_session_create": "ask"}
    _turn(ctx, [
        {"tools": [execute(code, "call_outside")]},
        {"text": "Done."},
    ], "make one outside", {"permission": permission})
    ctx.rec("llm.tool-results", _llm_tool_results(ctx)[:1])
    ctx.rec("sessions", [title for title, _ in _sessions(ctx)])


@scenario("permission270", hold_for_title=0, timeout=240)
def permission270_session_create_outside_denied(ctx):
    """`external_directory` denied: a session outside the project is refused before `opencode_session_create` asks."""
    outside = os.path.join(os.path.dirname(ctx.project), "outside270")
    os.makedirs(outside, exist_ok=True)
    code = "\n".join([
        f"return await tools.opencode.session.create({{ title: 'out', directory: {outside!r} }})",
        "  .then((v) => 'made', (e) => `${e.name}: ${e.message}`)",
    ])
    permission = {"*": "allow", "external_directory": "deny", "opencode_session_create": "ask"}
    _turn(ctx, [
        {"tools": [execute(code, "call_outside")]},
        {"text": "Done."},
    ], "make one outside", {"permission": permission})
    ctx.rec("llm.tool-results", _llm_tool_results(ctx)[:1])
    ctx.rec("sessions", [title for title, _ in _sessions(ctx)])


def _catalog(ctx, permission, git_repo=True,
             decide=lambda data: {"decision": "reject", "message": "Not in this repository."}):
    code = "\n".join([
        "const names = search({ query: 'worktree', limit: 10 }).items.map((item) => item.path).sort()",
        "const made = await Promise.resolve().then(() => tools.opencode.worktree_create({ name: 'side270' }))",
        "  .then(() => 'made', (e) => `${e.name}: ${e.message}`)",
        "return { names, made }",
    ])
    _turn(ctx, [
        {"tools": [execute(code, "call_worktree")]},
        {"text": "Done."},
    ], "make a worktree", {"permission": permission}, git_repo=git_repo, decide=decide)
    ctx.rec("llm.tool-results", _llm_tool_results(ctx)[:1])


@scenario("permission270", hold_for_title=0, timeout=240)
def permission270_worktree_create_asks(ctx):
    """`worktree_create` asks `edit` for the project directory before it makes anything (`*` to save); rejected with
    feedback, the program gets the feedback as the error and no worktree is made."""
    _catalog(ctx, {"*": "allow", "edit": "ask"})


@scenario("permission270", hold_for_title=0, timeout=240)
def permission270_worktree_create_hidden(ctx):
    """`edit` denied: `worktree_create` leaves the Code Mode catalog with `worktree_remove`, and a call the model
    makes anyway is an unknown tool."""
    _catalog(ctx, {"*": "allow", "edit": "deny"})


@scenario("permission270", hold_for_title=0, timeout=240)
def permission270_worktree_create_absolute_rule(ctx):
    """An `edit` rule naming the project's absolute path decides `worktree_create`, whose request names the directory
    by its relative resource (`.`): denied, without asking."""
    _catalog(ctx, {"*": "allow", "edit": {"*": "allow", ctx.project: "deny"}})


@scenario("permission270", hold_for_title=0)
def permission270_reply_twice(ctx):
    """A permission answered once is gone: the second reply is the not-found error, and the pending list is empty."""
    ctx.set_script([{"tools": [_read("ask.txt", "call_ask")]}, {"text": "Done."}])
    ctx.make_project(files={"ask.txt": "ask\n"},
                     config_extra={"permission": {"*": "allow", "read": {"*": "allow", f"{ctx.project}/ask.txt": "ask"}}})
    ctx.start()
    sid = ctx.create_session()
    mark = len(ctx.server.events)
    ctx.prompt(sid, "read it", wait=False)
    ev = ctx.wait_for("permission.asked", start=mark, timeout=30)
    if ev is None:
        ctx.rec("asked", None)
        return
    data = ev["data"]
    ctx.rec("asked", {k: data.get(k) for k in ("action", "resources", "save", "metadata")})
    path = f"/api/session/{sid}/permission/{data['id']}/reply"
    ctx.call("reply.first", "POST", path, {"decision": "once"})
    ctx.call("reply.second", "POST", path, {"decision": "always"})
    ctx.call("permission.list", "GET", f"/api/session/{sid}/permission")
    ctx.wait_idle(sid, start=mark)
    ctx.call("permission.saved", "GET", "/api/permission/saved")
    ctx.rec("results", _tool_results(ctx, sid))
