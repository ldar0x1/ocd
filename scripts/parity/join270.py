"""opencode 2.7.0 with 2.6.4's `subagent_join` and `codemode_shell_timeout` for everyone (batch S2 of the 2.7.0
catch-up; #75744): a subagent reports once, when the work it owns is done, and never lists running work; the whole
definitions of `subagent` and `shell`, offered directly and in Code Mode; the Code Mode shell's `timeout` (10 minutes
unless given, 0 for none) and `persistent`; `cancel` telling finished, idle and unknown work apart; a closed
`agent()` child the `subagent` tool refuses; and rows an older version left behind a restart. Every project still sets
both old keys to `false`: 2.7.0 drops them like any key it doesn't know.

Compared against the official 2.7.0 binary. Not observable here: the 10-minute default itself (ocd's tests cover it).
No scenario turns on `all` or `machines`. The parent's and the child's requests race each other, so the requests are
recorded per session, as the `subagent` group does."""
import json
import os
import re
import sqlite3
import time

from parity.artifact import database
from parity.automation import boot, create, created_id, wait_status
from parity.codemode230 import execute
from parity.codemodeagents245 import children, record_child
from parity.codemodeagents246 import _run
from parity.fullcodemode264 import _events
from parity.harness import Server
from parity.loop import run_prompt
from parity.registry import scenario
from parity.subagent230 import (child_of, free_port, launch, no_deltas, quiet, record, reports,
                                service_env, wait_reports)

GONE = {"subagent_join": False, "codemode_shell_timeout": False}
OFF = {"experimental": GONE}
FULL = {"experimental": {**GONE, "full_codemode": True}}
AGENTS = {"experimental": {**GONE, "codemode_agents": True}, "permission": {"subagent": "allow"}}
ROW = ("INSERT INTO job (notification_id, id, session_id, child_session_id, kind, title, status, output, recovery, "
       "time_created, time_updated) VALUES (?, ?, ?, ?, 'subagent', ?, ?, ?, ?, 1, 1)")


# A command that runs until the scenario releases it, so a slow machine can't end it early; only its output says `-2`.
WAIT = "while [ ! -e release ]; do sleep 0.1; done; echo shell-done-$((1+1))"


def _release(ctx):
    with open(os.path.join(ctx.project, "release"), "w") as f:
        f.write("go")


def _tools(ctx, label, names):
    """The named tools, whole, as the model saw them in the first request."""
    first = ctx.mock.main_requests()[0]["body"]
    ctx.rec(label, [t for t in first.get("tools", []) if t.get("function", {}).get("name") in names])


def _events_of(event):
    return no_deltas(event) and event.get("type") != "session.created"


def _wait_requests(ctx, count, timeout=30):
    deadline = time.time() + timeout
    while len(ctx.mock.main_requests()) < count and time.time() < deadline:
        time.sleep(0.05)


def _results(ctx, sid, name, label):
    messages = ctx.data("messages", "GET", f"/api/session/{sid}/message", record=False)
    ctx.rec(label, [part.get("state") for m in messages or [] if m.get("type") == "assistant"
                    for part in m.get("content", []) if part.get("type") == "tool" and part.get("name") == name])


@scenario("join270")
def join270_definitions(ctx):
    """`subagent` and `shell` as offered directly: the whole description, input schema and order of the inputs."""
    run_prompt(ctx, [{"text": "Hi."}], config_extra=OFF, events=_events,
               after=lambda ctx, sid: _tools(ctx, "tools", ["subagent", "shell"]))


@scenario("join270", timeout=120)
def join270_codemode_definitions(ctx):
    """With full Code Mode, `tools.shell`: the block the catalog lists (signature and text) and what `search` gives for
    it (`subagent` stays a direct tool: nothing for it), then the direct `subagent`."""
    code = "\n".join([
        "const find = (path) => search({ query: path, limit: 50 }).items.find((item) => item.path === `tools.${path}` || item.path === path)",
        "return { shell: find(\"shell\"), subagent: find(\"subagent\") }",
    ])

    def after(ctx, sid):
        body = ctx.mock.main_requests()[0]["body"]
        system = "\n".join(m["content"] for m in body.get("messages", []) if m.get("role") == "system"
                           and isinstance(m.get("content"), str))
        for name in ("shell", "subagent"):
            entry = re.search(r"^- tools\.%s\(.*?(?=^- tools\.|\n\n|\Z)" % name, system, re.S | re.M)
            ctx.rec(f"catalog.{name}", entry.group(0) if entry else None)
        _tools(ctx, "tools", ["subagent"])

    run_prompt(ctx, [{"tools": [execute(code, "call_search")]}, {"text": "Done."}], text="find the shell",
               config_extra=FULL, events=_events, after=after)


@scenario("join270")
def join270_held_report(ctx):
    """a child starts a background shell and ends its turn: nothing reaches the parent while it runs, then one
    `completed` report holds both turns' final texts."""
    ctx.set_script([
        launch("start the tests", "CHILD-J: run the tests", description="Run tests"),
        {"match": "working in the background", "text": "Launched the tests."},
        {"match": "CHILD-J: run the tests", "tools": [{"name": "shell", "id": "call_shell", "args": {
            "command": WAIT, "background": True, "description": "Run tests"}}]},
        {"match": "CHILD-J", "text": "Tests started."},
        {"match": "shell-done-2", "text": "Tests passed."},
        {"match": "Tests passed.", "text": "Noted the tests."},
    ])
    ctx.make_project(config_extra=OFF)
    ctx.start()
    sid = ctx.create_session(title="Held report")
    ctx.prompt(sid, "start the tests")
    _wait_requests(ctx, 4)
    quiet(ctx, gap=1.0, timeout=3)
    ctx.rec("reports.while_running", len(reports(ctx, sid)))
    ctx.call("jobs.while_running", "GET", "/api/experimental/job")
    _release(ctx)
    wait_reports(ctx, sid, 1, timeout=30)
    record(ctx, sid, child_of(ctx, sid), events=False)
    ctx.record_events(filt=_events_of)


@scenario("join270", timeout=120)
def join270_nested_reports(ctx):
    """a grandchild leaves a shell running: it and the child above it are both held, and each reports once when the
    shell's result has gone up the tree."""
    ctx.set_script([
        {"match": "Child saw the review.", "text": "Parent saw it all."},
        {"match": "Grandchild saw them pass.", "text": "Child saw the review."},
        {"match": "shell-done-2", "text": "Grandchild saw them pass."},
        {"match": "call_shell", "text": "Grandchild started the tests."},
        {"match": "call_nested", "text": "Child launched the review."},
        {"match": "call_launch", "text": "Launched."},
        {"match": "GRAND-N: run the tests", "tools": [{"name": "shell", "id": "call_shell", "args": {
            "command": WAIT, "background": True, "description": "Run tests"}}]},
        {"match": "CHILD-N: delegate the review", "tools": [{"name": "subagent", "id": "call_nested", "args": {
            "agent": "general", "description": "Review", "prompt": "GRAND-N: run the tests"}}]},
        launch("start the review", "CHILD-N: delegate the review", description="Delegate"),
    ])
    ctx.make_project(config_extra=OFF)
    ctx.start()
    sid = ctx.create_session(title="Nested")
    ctx.prompt(sid, "start the review")
    _wait_requests(ctx, 6)
    quiet(ctx, gap=1.0, timeout=3)
    child = child_of(ctx, sid)
    grandchild = child_of(ctx, child) if child else None
    ctx.rec("reports.while_running", [len(reports(ctx, s)) for s in (sid, child) if s])
    _release(ctx)
    wait_reports(ctx, sid, 1, timeout=40)
    for label, session in (("parent", sid), ("child", child), ("grandchild", grandchild)):
        if session:
            ctx.call(f"{label}.messages", "GET", f"/api/session/{session}/message")
    ctx.call("jobs", "GET", "/api/experimental/job")


@scenario("join270", timeout=120)
def join270_failed_child(ctx):
    """a child whose turn fails while its shell still runs reports the failure at once, without the running shell."""
    ctx.set_script([
        launch("start the work", "CHILD-F: try it", description="Try it"),
        {"match": "working in the background", "text": "Launched."},
        {"match": "CHILD-F: try it", "tools": [{"name": "shell", "id": "call_shell", "args": {
            "command": "sleep 60; echo late", "background": True, "description": "Wait"}}]},
        {"match": "call_shell", "status": 400, "body": {"error": {"message": "bad request from the mock"}}},
        {"match": "state=\"error\"", "text": "Noted the failure."},
        {"match": "state=\\\"error\\\"", "text": "Noted the failure."},
    ])
    ctx.make_project(config_extra=OFF)
    ctx.start()
    sid = ctx.create_session(title="Failed child")
    ctx.prompt(sid, "start the work")
    wait_reports(ctx, sid, 1, timeout=30)
    ctx.rec("reports", [{k: m.get(k) for k in ("text", "metadata")} for m in reports(ctx, sid)])
    ctx.call("jobs", "GET", "/api/experimental/job")


@scenario("join270", timeout=240)
def join270_cancel(ctx):
    """the `cancel` tool on a held child (stopped with its script, nothing reported) and on IDs of nothing, of another
    session and of its child; then on the same child again (already idle) and on the child's own script."""
    # `cancel` needs full Code Mode, under which the child's shell is started by a script.
    shell = "const r = await tools.shell({ command: \"sleep 120; echo late\", persistent: false })\nreturn r.output"
    ctx.set_script([
        launch("start the tests", "CHILD-C: run the tests", description="Run tests"),
        {"match": "working in the background", "text": "Launched the tests."},
        {"match": "CHILD-C: run the tests",
         "tools": [{"name": "execute", "args": {"code": shell, "background": True}, "id": "call_script"}]},
        {"match": "call_script", "text": "Tests started."},
    ])
    ctx.make_project(config_extra=FULL)
    ctx.start()
    other = ctx.create_session(label="other.create", title="Other")
    other_child = ctx.create_session(label="other.child", parentID=other, title="Other child")
    sid = ctx.create_session(title="Cancel")
    ctx.prompt(sid, "start the tests", timeout=60)
    _wait_requests(ctx, 4)
    quiet(ctx, gap=1.0, timeout=5)
    child = child_of(ctx, sid) or "ses_unknown"
    _, jobs = ctx.call("jobs.held", "GET", "/api/experimental/job")
    scripts = [j["id"] for j in (jobs or {}).get("data", []) if j.get("kind") == "codemode"]
    for round_, ids in (("first", [child, "sh_none", "ses_none", other, other_child]), ("second", [child, *scripts])):
        ctx.set_script([
            {"tools": [{"name": "cancel", "args": {"ids": ids}, "id": f"call_cancel_{round_}"}]},
            {"text": "Cancelled."},
        ])
        mark = len(ctx.server.events)
        ctx.prompt(sid, f"cancel {round_}", label=f"cancel.{round_}", timeout=60)
        ctx.wait_idle(sid, start=mark, timeout=30, settle=2.0)
    _results(ctx, sid, "cancel", "cancel")
    ctx.rec("reports", len(reports(ctx, sid)))
    ctx.call("jobs.after", "GET", "/api/experimental/job")


@scenario("join270", timeout=240)
def join270_closed_child(ctx):
    """an `agent()` child is closed once its script has its answer: the `subagent` tool refuses its ID before it
    switches the child's agent or prompts it."""
    sid = _run(ctx, AGENTS, "\n".join([
        "const r = await agent(\"CHILD-TASK: look around\", { label: \"Looker\", agent: \"general\" })",
        "return JSON.stringify([\"SCRIPT-DONE\", r])",
    ]), [{"match": "CHILD-TASK: look around", "text": "Looked."}])
    kids = children(ctx, sid)
    ctx.rec("children", len(kids))
    if not kids:
        return
    ctx.set_script([
        {"tools": [{"name": "subagent", "id": "call_again", "args": {
            "agent": "explore", "description": "Look again", "prompt": "Look again", "sessionID": kids[0]}}]},
        {"text": "It is closed."},
    ])
    ctx.prompt(sid, "ask it again", timeout=60)
    _results(ctx, sid, "subagent", "subagent")
    session = ctx.data("child.session", "GET", f"/api/session/{kids[0]}", record=False)
    ctx.rec("child.agent", (session or {}).get("agent"))
    record_child(ctx, "child", kids[0])


@scenario("join270", timeout=120)
def join270_codemode_shell(ctx):
    """A Code Mode shell's `timeout`: one that passes (stopped, thrown with the output so far), 0 (none), one past the
    old two-hour maximum, and values that are refused; the output's keys; and `persistent: true`, which returns a job
    at once and ignores its timeout."""
    code = "\n".join([
        "const run = (input) => tools.shell(input).then((r) => ({ keys: Object.keys(r), status: r.status, output: r.output }), (e) => e.message)",
        "const out = {}",
        "out.stopped = await run({ command: \"printf partial; sleep 30\", timeout: 1000 })",
        "out.none = await run({ command: \"printf quick\", timeout: 0 })",
        "out.long = await run({ command: \"printf long\", timeout: 7200001 })",
        "out.huge = await run({ command: \"printf huge\", timeout: 9007199254740991 })",
        "out.default = await run({ command: \"printf plain\" })",
        "out.negative = await run({ command: \"printf no\", timeout: -1 })",
        "out.fraction = await run({ command: \"printf no\", timeout: 1.5 })",
        "out.text = await run({ command: \"printf no\", timeout: \"5000\" })",
        "const served = await run({ command: \"sleep 60\", persistent: true, timeout: 200 })",
        "out.served = { keys: served.keys, status: served.status, first: String(served.output).split(\"\\n\")[0].replace(/sh_\\w+/g, \"<shell>\") }",
        "return out",
    ])

    def after(ctx, sid):
        time.sleep(1)
        jobs = ctx.data("jobs", "GET", "/api/experimental/job", record=False)
        items = jobs if isinstance(jobs, list) else (jobs or {}).get("data", [])
        shells = [j for j in items or [] if j.get("kind") == "shell"]
        ctx.rec("jobs", [(j.get("status"), j.get("persistent")) for j in shells])
        for job in shells:
            ctx.call("cancel.quiet", "POST", f"/api/experimental/job/{job['id']}/cancel?quiet=true")
        _results(ctx, sid, "execute", "execute")

    ctx.set_script([{"tools": [execute(code, "call_shells")]}, {"text": "Done."}])
    ctx.make_project(config_extra=FULL)
    ctx.start()
    sid = ctx.create_session()
    ctx.prompt(sid, "run the shells", timeout=90)
    after(ctx, sid)


@scenario("join270", timeout=120)
def join270_direct_shell(ctx):
    """The direct shell: a timeout that stops the command, 0, a value past the old maximum, one that is refused, and
    `persistent: true` with `background: false`, which runs in the background all the same."""
    calls = [
        ("call_stopped", {"command": "printf partial; sleep 30", "timeout": 1000}),
        ("call_none", {"command": "printf quick", "timeout": 0}),
        ("call_long", {"command": "printf long", "timeout": 7200001}),
        ("call_negative", {"command": "printf no", "timeout": -1}),
        ("call_serve", {"command": "sleep 60", "persistent": True, "background": False, "timeout": 200}),
    ]
    ctx.set_script([*[{"tools": [{"name": "shell", "id": i, "args": {**args, "description": "Run"}}]} for i, args in calls],
                    {"text": "Done."}])
    ctx.make_project(config_extra=OFF)
    ctx.start()
    sid = ctx.create_session()
    ctx.prompt(sid, "run the shells", timeout=90)
    time.sleep(1)
    _, jobs = ctx.call("jobs", "GET", "/api/experimental/job")
    for job in (jobs or {}).get("data", []):
        ctx.call("cancel.quiet", "POST", f"/api/experimental/job/{job['id']}/cancel?quiet=true")
    ctx.call("messages", "GET", f"/api/session/{sid}/message")


@scenario("join270", hold_for_title=0, timeout=240)
def join270_automation_persistent(ctx):
    """a code automation's `tools.shell` refuses `persistent: true`, and takes a `timeout`."""
    boot(ctx)
    sid = ctx.create_session(title="Automations")
    _, created = create(ctx, "code", {
        "sessionID": sid, "name": "serve", "trigger": {"type": "every", "every": "1 hour"},
        "action": {"type": "code", "code": "\n".join([
            "const message = (e) => e.message",
            "const served = await tools.shell({ command: \"sleep 60\", persistent: true }).then(() => \"ran\", message)",
            "const stopped = await tools.shell({ command: \"printf partial; sleep 30\", timeout: 500 }).then(() => \"ran\", message)",
            "return { state: { served, stopped } }",
        ])}})
    aid = created_id(created)
    if aid:
        ctx.call("run", "POST", f"/api/experimental/automation/{aid}/run")
        ctx.rec("ran", wait_status(ctx, aid, lambda i: "running" not in i and i.get("lastOutcome") is not None, timeout=60))
    ctx.call("jobs", "GET", "/api/experimental/job")


@scenario("join270", timeout=240)
def join270_restart_rows(ctx):
    """the service starts over rows an older version left: a child still running without a cursor reports only its last
    answer, and a finished report saved with a list of running work goes out as `completed`, without the list."""
    ctx.set_script([
        {"match": "ROW-1: first", "text": "First answer."},
        {"match": "ROW-1: second", "text": "Latest answer."},
        {"match": "background-result", "text": "Noted."},
        {"match": "background-result", "text": "Noted."},
        {"match": "background-result", "text": "Noted."},
        {"match": "background-result", "text": "Noted."},
    ])
    ctx.make_project(config_extra=OFF)
    port = str(free_port())

    def serve():
        ctx.server = Server(ctx.binary, ctx.project, service_env(ctx), ctx.name, ["--service", "--port", port])
        ctx.server_url = ctx.server.url
        ctx.event_start = 0

    serve()
    sid = ctx.create_session(title="Rows")
    child = ctx.create_session(label="child.create", parentID=sid, title="Older child")
    done = ctx.create_session(label="done.create", parentID=sid, title="Finished child")
    ctx.prompt(child, "ROW-1: first", label="child.first")
    wait_reports(ctx, sid, 1)
    ctx.prompt(child, "ROW-1: second", label="child.second")
    wait_reports(ctx, sid, 2)
    ctx.stop()

    def recovery(session, title, **extra):
        return json.dumps({"kind": "subagent", "parentSessionID": sid, "childSessionID": session, "agent": "general",
                           "description": title, **extra})

    con = sqlite3.connect(database(ctx))
    try:
        con.execute(ROW, ("msg_000000000000aaaaaaaaaaaaaa", child, sid, child, "Older child", "running", None,
                          recovery(child, "Older child")))
        con.execute(ROW, ("msg_000000000000bbbbbbbbbbbbbb", done, sid, done, "Finished child", "completed", "Stored answer.",
                          recovery(done, "Finished child", outstanding=[
                              {"kind": "shell", "sessionID": done, "shellID": "sh_1", "command": "sleep 9"}])))
        con.commit()
    finally:
        con.close()
    serve()
    wait_reports(ctx, sid, 4)
    # Which of the two rows is delivered first is not fixed.
    ctx.rec("reports", sorted([m.get("text"), (m.get("metadata") or {}).get("state")] for m in reports(ctx, sid)))
    ctx.call("jobs", "GET", "/api/experimental/job")
