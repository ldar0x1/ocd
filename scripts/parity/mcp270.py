"""2.7.0's MCP changes (batch S18 of the 2.7.0 catch-up): event types a server only lets clients poll, and their titles
(#75813, #75818); a tool's schema reaches the model in one canonical key order (#75516); a `resources/read` answer that
isn't valid fails that read alone with a plain text (#76605); a local server that missed the version probe gets a fresh
process (#70483); a list change announced before the client listened is not lost (#76125); reconnecting a server whose
connection is shared lists it again (#76647); a client registration the authorization server rejects is forgotten
(#76199); a tool's view is not shown for a server without resources (#72689); and client-hosted servers offer their
skills (#77016).

Every server is a local fake: the Streamable HTTP one defined here (2026-07-28), the stdio ones of `fake_mcp_modern.py`
and `fake_mcp_late.py`, `mcpapps251`'s, `mcpauth267`'s pair and `clientmcp231`'s scripted client."""
import json
import os
import sys
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from parity import clientmcp231, mcpapps251, mcpauth267
from parity.codemode230 import execute
from parity.mcp264 import HINTS, PNG, SERVER_INFO, SUBSCRIPTION, _key_order, _settled, _tool_outputs
from parity.mcpopt231 import SERVER, _automation_rows, _emit, _lines
from parity.registry import scenario

LATE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fake_mcp_late.py")
# Every key out of order, `required` lists unsorted, and values whose own order means something.
SCHEMA = {
    "required": ["zone", "area"],
    "additionalProperties": False,
    "$defs": {"point": {"required": ["y", "x"], "type": "object",
                        "properties": {"y": {"type": "number"}, "x": {"type": "number"}}}},
    "properties": {
        "zone": {"enum": ["west", "east"], "description": "Where", "type": "string"},
        "area": {"default": {"z": 1, "a": {"c": 1, "b": 2}}, "type": "object", "required": ["q", "b"],
                 "properties": {"q": {"type": "string"}, "b": {"type": "string"}}},
        "10": {"type": "string"}, "9": {"type": "string"},
        "required": {"type": "array", "items": {"type": "string", "minLength": 1}},
        "Upper": {"const": {"y": 1, "x": 2}}, "é": {"examples": [{"b": 1, "a": 2}]},
        "at": {"anyOf": [{"$ref": "#/$defs/point"}, {"type": "null"}]},
    },
    "description": "A place",
    "type": "object",
}
READS = {
    "docs://ok": {"contents": [{"uri": "docs://ok", "text": "Fine."}]},
    "docs://no-contents": {},
    "docs://neither": {"contents": [{"uri": "docs://neither", "mimeType": "text/plain"}]},
    "docs://blob": {"contents": [{"uri": "docs://blob", "mimeType": "image/png", "blob": "not base64!"}]},
    "docs://no-hints": {"contents": [{"uri": "docs://no-hints", "text": "No cache hints."}]},
    "docs://image": {"contents": [{"uri": "docs://image", "mimeType": "image/png", "blob": PNG}]},
}


class FakeHttp:
    """Logs every request's method, offers `place` and `echo` (and what `added` names), and answers reads from
    `READS`. While `refuse` is set every request gets that status."""

    def __init__(self):
        fake = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                pass

            def send(self, status, body=None):
                data = b"" if body is None else json.dumps(body).encode()
                self.send_response(status)
                if body is not None:
                    self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self):
                return self.send(405)

            def do_DELETE(self):
                return self.send(200)

            def listen(self, mid):
                self.send_response(200)
                self.send_header("content-type", "text/event-stream")
                self.end_headers()
                ack = {"jsonrpc": "2.0", "method": "notifications/subscriptions/acknowledged",
                       "params": {"notifications": {}, "_meta": {SUBSCRIPTION: mid}}}
                self.wfile.write(f"data: {json.dumps(ack)}\n\n".encode())
                self.wfile.flush()
                self.close_connection = True
                try:
                    self.rfile.read(1)
                except OSError:
                    pass

            def do_POST(self):
                msg = json.loads(self.rfile.read(int(self.headers.get("content-length") or 0)) or b"{}")
                method, mid, params = msg.get("method"), msg.get("id"), msg.get("params") or {}
                with fake.lock:
                    fake.log.append(method)
                    added, refuse = list(fake.added), fake.refuse
                if refuse:
                    return self.send(refuse)
                if mid is None:
                    return self.send(202)
                if method == "subscriptions/listen":
                    return self.listen(mid)

                def ok(result):
                    return self.send(200, {"jsonrpc": "2.0", "id": mid,
                                           "result": {**result, "resultType": "complete", "_meta": SERVER_INFO}})

                if method == "server/discover":
                    return ok({"supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}, "resources": {}}, **HINTS})
                if method == "tools/list":
                    tools = [{"name": "place", "description": "Find a place", "inputSchema": SCHEMA}]
                    tools += [{"name": n, "description": n, "inputSchema": {"type": "object"}} for n in ["echo", *added]]
                    return ok({"tools": tools, **HINTS})
                if method == "tools/call":
                    return ok({"content": [{"type": "text", "text": "echoed"}]})
                if method == "resources/list":
                    return ok({"resources": [{"uri": uri, "name": uri} for uri in READS], **HINTS})
                if method == "resources/templates/list":
                    return ok({"resourceTemplates": [], **HINTS})
                if method == "resources/read":
                    uri = params.get("uri")
                    return ok({**READS[uri], **({} if uri == "docs://no-hints" else HINTS)})
                return self.send(200, {"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "Method not found"}})

        self.lock = threading.Lock()
        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.httpd.daemon_threads = True
        self.url = f"http://127.0.0.1:{self.httpd.server_address[1]}/mcp"
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()
        self.reset()

    def reset(self):
        with self.lock:
            self.log, self.added, self.refuse = [], [], None

    def counts(self, *methods):
        with self.lock:
            return {method: self.log.count(method) for method in methods}


_FAKE = None


def fake():
    global _FAKE
    if _FAKE is None:
        _FAKE = FakeHttp()
    _FAKE.reset()
    return _FAKE


def _remote(**extra):
    return {"docs": {"type": "remote", "url": _FAKE.url, "oauth": False, "codemode": False, **extra}}


def _offered(request):
    return {t["function"]["name"]: t["function"] for t in (request["body"].get("tools") or []) if "function" in t}


@scenario("mcp270", timeout=150)
def mcp270_tool_schema_order(ctx):
    """A tool whose schema has every key out of order, nested `required` lists unsorted, number-like and non-ASCII
    property names, a property called `required`, and `enum`, `const`, `default` and `examples` values: the schema the
    model is offered, and the key order of every object in it."""
    fake()
    ctx.set_script([{"text": "Done."}])
    ctx.make_project(config_extra={"mcp": {"servers": _remote()}, "permission": {"*": "allow"}})
    ctx.start()
    sid = ctx.create_session()
    ctx.rec("servers", _settled(ctx, ctx.project))
    ctx.prompt(sid, "where", timeout=60)
    place = _offered(ctx.mock.main_requests()[0]).get("docs_place", {})
    ctx.rec("parameters", place.get("parameters"))
    ctx.rec("parameters.order", _key_order(place.get("parameters")))


@scenario("mcp270", hold_for_title=0, timeout=150)
def mcp270_invalid_resource_reads(ctx):
    """`read_mcp_resource` on results without `contents`, with a part that is neither text nor a blob, with a blob that
    isn't Base64 and without the 2026-07-28 cache hints, between two good reads: what the tool calls and the next model
    request say, and a tool of the same server called afterwards; then the same through an MCP App's resource route."""
    fake()
    ctx.env_extra["OPENCODE_FLAGS"] = "mcp_apps"
    ctx.set_script([
        *({"tools": [{"name": "opencode_read_mcp_resource", "id": f"call_{i}", "args": {"server": "docs", "uri": uri}}]}
          for i, uri in enumerate(READS)),
        {"tools": [{"name": "docs_echo", "id": "call_echo", "args": {}}]},
        {"text": "Read."},
    ])
    ctx.make_project(config_extra={"mcp": {"servers": _remote()}, "permission": {"*": "allow"}})
    ctx.start()
    sid = ctx.create_session()
    ctx.rec("servers", _settled(ctx, ctx.project))
    ctx.prompt(sid, "read them all", timeout=90)
    ctx.rec("tools", _tool_outputs(ctx, sid))
    last = ctx.mock.main_requests()[-1]["body"]
    ctx.rec("llm.results", [m for m in last.get("messages", []) if m.get("role") in ("tool", "user")][1:])
    ctx.rec("reads", _FAKE.counts("resources/read"))
    for uri in ("docs://ok", "docs://neither"):
        ctx.call(f"app.{uri}", "POST", f"/api/experimental/mcp/docs/app/resource?directory={urllib.parse.quote(ctx.project)}",
                 {"sessionID": sid, "uri": uri})


@scenario("mcp270", timeout=150)
def mcp270_shared_reconnect_lists_again(ctx):
    """Two Locations share one connection to a server that then adds a tool without saying so. Disconnecting and
    connecting it in one Location lists the tools again, on the same connection, for both: each one's next model request
    offers the tool. Connecting while connected does it once more. OAuth is on with no login, so a 401 to the refresh
    leaves both waiting for a sign-in."""
    remote = fake()
    ctx.set_script([{"text": "One."}, {"text": "Two."}])
    ctx.make_project(config_extra={"mcp": {"servers": _remote(oauth={})}, "permission": {"*": "allow"}})
    other = os.path.join(ctx.project, "other")
    os.makedirs(other, exist_ok=True)
    ctx.start()
    here = ctx.create_session(title="Here")
    there = ctx.create_session(label="session.other", title="There", location={"directory": other})
    ctx.rec("project", _settled(ctx, ctx.project))
    ctx.rec("other", _settled(ctx, other))
    counted = ("server/discover", "tools/list")
    ctx.rec("requests", remote.counts(*counted))

    def post(label, action):
        ctx.call(label, "POST", f"/api/experimental/mcp/docs/{action}?directory={urllib.parse.quote(other)}",
                 headers={"x-opencode-directory": other})

    remote.added.append("extra")
    post("disconnect", "disconnect")
    post("connect", "connect")
    ctx.rec("requests.reconnected", remote.counts(*counted))
    remote.added.append("another")
    post("connect.again", "connect")
    ctx.rec("requests.connected_again", remote.counts(*counted))
    time.sleep(1)
    ctx.prompt(here, "what can you do?", timeout=60)
    ctx.prompt(there, "what can you do?", timeout=60)
    ctx.rec("offered", [sorted(n for n in _offered(r) if n.startswith("docs_")) for r in ctx.mock.main_requests()])
    remote.refuse = 401
    post("connect.refused", "connect")
    time.sleep(1)
    ctx.rec("refused", {"project": _settled(ctx, ctx.project), "other": _settled(ctx, other)})


@scenario("mcp270", timeout=240)
def mcp270_late_discovery(ctx):
    """Local servers that answer the version probe only after it has given up (its 5 s): one on 2026-07-28 alone, one
    that takes the late discovery for its handshake and refuses `initialize`, each private and with `pool: true`, and
    one pinned to 2026-07-28 that misses its first discovery. Each gets a fresh process and connects; the handshakes
    each saw, in order."""
    logs = os.path.join(ctx.state, "mcp")
    path = lambda name: os.path.join(logs, name)  # noqa: E731

    def local(name, mode, **extra):
        return {"type": "local", "command": [sys.executable, LATE, path(name), mode], "cwd": ctx.state,
                "timeout": {"startup": 20000}, **extra}

    servers = {"modern": local("modern", "modern"), "modern-pool": local("modern-pool", "modern", pool=True),
               "dual": local("dual", "dual"), "dual-pool": local("dual-pool", "dual", pool=True),
               "pinned": {**local("pinned", "pinned", protocol="2026-07-28"), "timeout": {"startup": 3000}}}
    ctx.set_script([])
    ctx.make_project(config_extra={"mcp": {"servers": servers}})
    os.makedirs(logs, exist_ok=True)
    ctx.start()
    ctx.create_session()
    ctx.rec("servers", _settled(ctx, ctx.project, timeout=90))
    ctx.rec("handshakes", {name: _lines(path(name)) for name in servers})


@scenario("mcp270", timeout=150)
def mcp270_change_while_listing(ctx):
    """A legacy server that announces a new tool while answering the first `tools/list` with the list from before: the
    client lists again and the model is offered both tools."""
    log = os.path.join(ctx.state, "lists")
    servers = {"late": {"type": "local", "command": [sys.executable, LATE, log, "announce"], "protocol": "legacy", "codemode": False}}
    ctx.set_script([{"text": "Done."}])
    ctx.make_project(config_extra={"mcp": {"servers": servers}, "permission": {"*": "allow"}})
    ctx.start()
    sid = ctx.create_session()
    ctx.rec("servers", _settled(ctx, ctx.project))
    time.sleep(1)
    ctx.prompt(sid, "what can you do?", timeout=60)
    ctx.rec("offered", sorted(n for n in _offered(ctx.mock.main_requests()[0]) if n.startswith("late_")))
    ctx.rec("server", _lines(log))


@scenario("mcp270", hold_for_title=0, timeout=180)
def mcp270_polled_events(ctx):
    """A server with a pushed type, a polled one with a `title` and one delivered by webhook alone:
    `list_mcp_events` gives the model the first two; an automation on the webhook one is refused, and one on the polled
    type polls with the trigger's arguments, fires on the event the next poll returns, and drops one its schema refuses
    while the cursor moves on. The polls are recorded without repeats."""
    files = os.path.join(ctx.state, "mcp")
    emit, params = os.path.join(files, "emit"), os.path.join(files, "params")
    servers = {"jobs": {"type": "local", "command": [sys.executable, SERVER, "--events", "--poll", f"--poll-emit={emit}",
                                                     f"--params-log={params}"]}}

    def create(event):
        return ('return await tools.automation.create({ name: "On poll", trigger: { type: "event", server: "jobs", '
                f'event: "{event}", args: {{ job: "j1" }} }}, action: {{ type: "prompt", prompt: "Report the job." }} }})')

    ctx.set_script([
        {"tools": [execute('return await tools.opencode.list_mcp_events({ server: "jobs" })', "call_list")]},
        {"tools": [execute(create("hook.only"), "call_hook")]},
        {"tools": [execute(create("job.polled"), "call_poll")]},
        {"text": "Watching."},
        {"text": "The job was polled."},
    ])
    ctx.make_project(config_extra={"mcp": {"servers": servers}, "permission": {"*": "allow"}, "automations": True})
    os.makedirs(files, exist_ok=True)
    ctx.start()
    sid = ctx.create_session(title="Polling")
    _settled(ctx, ctx.project)
    ctx.prompt(sid, "when job j1 is polled, report it", timeout=90)

    def polls():
        seen = []
        for line in _lines(params):
            entry = json.loads(line)
            if entry["method"] == "events/poll" and entry["params"] not in seen:
                seen.append(entry["params"])
        return seen

    deadline = time.time() + 20
    while time.time() < deadline and not polls():
        time.sleep(0.1)
    ctx.rec("rows.created", _automation_rows(ctx))
    mark = len(ctx.server.events)
    _emit(emit, {"eventId": "evt-1", "data": {"status": "done"}})
    ctx.wait_for("session.inbox.enqueued", timeout=30, start=mark)
    ctx.wait_idle(sid, start=mark, timeout=60)
    time.sleep(0.5)
    ctx.rec("rows.fired", _automation_rows(ctx))
    _emit(emit, {"eventId": "evt-2", "data": {"status": 2}})
    time.sleep(8)
    ctx.rec("rows.dropped", _automation_rows(ctx))
    ctx.rec("polls", polls())
    ctx.rec("opened", sorted({json.loads(line)["method"] for line in _lines(params)}))
    ctx.rec("tools", _tool_outputs(ctx, sid))
    ctx.record_llm()


@scenario("mcp270", timeout=150)
def mcp270_app_without_resources(ctx):
    """With `mcp_apps` on, a server that lists an MCP App's tools but offers no resources, in both eras: the app-only
    tool stays hidden, and a call to the one with a view completes without `metadata.mcpApp`."""
    remote = mcpapps251.fake()
    servers = {"charts": {"type": "remote", "url": remote.url("toolsonly"), "oauth": False, "codemode": False},
               "legacy": {"type": "remote", "url": remote.url("legacy-toolsonly"), "oauth": False, "codemode": False}}
    mcpapps251._boot(ctx, servers, [
        {"tools": [{"name": "charts_chart", "id": "call_1", "args": {}}]},
        {"tools": [{"name": "legacy_old", "id": "call_2", "args": {}}]},
        {"text": "Drawn."},
    ], config_extra={"permission": {"*": "allow"}})
    sid = ctx.create_session()
    ctx.prompt(sid, "chart it", timeout=60)
    ctx.rec("offered", mcpapps251._offered(ctx))
    ctx.rec("tools", mcpapps251._tool_states(ctx, sid))


def _rejected_client(ctx, mode):
    remote = mcpauth267.fakes()
    remote.registers, remote.token_mode = True, mode
    mcpauth267._start(ctx, remote)
    mcpauth267._wait_status(ctx, "needs_auth")
    # A registration names the redirect it was made for; the next login asks for the same port.
    mcpauth267._seed(ctx, remote, {"client": {"client_id": "dyn-old", "issuer": remote.auth_base,
                                              "redirect_uris": ["http://127.0.0.1:1/callback"]}})
    time.sleep(2)
    ctx.rec("status", mcpauth267._wait_status(ctx, "needs_auth"))
    mcpauth267._credentials(ctx, "credentials", remote)
    with remote.lock:
        ctx.rec("token.requests", list(remote.token_requests))
        ctx.rec("registered", remote.registered)


@scenario("mcp270", timeout=120)
def mcp270_rejected_client_is_forgotten(ctx):
    """A refresh refused with `invalid_client`: the login is invalidated and its registered client dropped."""
    _rejected_client(ctx, "invalid_client")


@scenario("mcp270", timeout=120)
def mcp270_unauthorized_client_is_forgotten(ctx):
    """A refresh refused with `unauthorized_client`: the same."""
    _rejected_client(ctx, "unauthorized_client")


@scenario("mcp270", timeout=120)
def mcp270_revoked_grant_keeps_the_client(ctx):
    """A refresh refused with `invalid_grant`: the login is invalidated and keeps its registered client."""
    _rejected_client(ctx, "invalid_grant")


@scenario("mcp270", hold_for_title=0, timeout=150)
def mcp270_client_hosted_skills(ctx):
    """A client hosting an MCP server with skills: what it is sent, the skill registered as `tui:deploy` and loaded by
    the model, one it confirms by address, a changed list after its notification, a second client under the name taking
    over with its own skill, and the first one's back once that one goes."""
    def skill(name):
        return f"---\nname: {name}\ndescription: Run {name}\n---\n# {name}\n\nRun it.\n"

    def skills(label):
        _, data = ctx.call(label, "GET", f"/api/skill?directory={urllib.parse.quote(ctx.project)}", record=False)
        rows = (data or {}).get("data", []) if isinstance(data, dict) else []
        ctx.rec(label, [row for row in rows if "tui:" in json.dumps(row)])

    ctx.set_script([
        {"tools": [{"name": "skill", "id": "call_1", "args": {"id": "tui:deploy"}}]},
        {"tools": [{"name": "skill", "id": "call_2", "args": {"id": "tui:skill://missing/SKILL.md"}}]},
        {"text": "Loaded."},
    ])
    ctx.make_project(config_extra={"permission": {"*": "allow"}})
    ctx.start()
    sid = ctx.create_session()
    ctx.settle("/api/skill")
    first = clientmcp231.Client(ctx, "tui", {"open_terminal": "opened"}, skills={"deploy": skill("deploy")})
    clientmcp231._settled(ctx, first)
    time.sleep(1)
    skills("skills")
    ctx.prompt(sid, "deploy", timeout=60)
    ctx.rec("tools", _tool_outputs(ctx, sid))
    ctx.rec("client.received", first.received)
    first.relist_skills({"deploy": skill("deploy"), "rollback": skill("rollback")})
    time.sleep(1.5)
    skills("skills.changed")
    second = clientmcp231.Client(ctx, "tui", {}, skills={"release": skill("release")})
    clientmcp231._settled(ctx, second)
    time.sleep(1)
    skills("skills.stacked")
    second.close()
    time.sleep(1.5)
    skills("skills.back")
    first.close()
    time.sleep(1.5)
    skills("skills.gone")
