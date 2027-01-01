"""opencode 2.7.0 without the `webfetch` tool (batch S9 of the 2.7.0 catch-up; #75741, #75747, #76528, #76531,
#77063): what the model is offered and told (`execute`'s description with and without `fetch`, the Code Mode catalog's
header and `## Runtime API`), a model that still calls `webfetch`, what the tool did done with `fetch()` inside
`execute` under the `webfetch` permission, the `explore` agent running `execute`, a session recorded with `webfetch`
calls by an older release, and the texts of a failed script (the `inputs` hint, input-block errors, the calls that
already ran).

Compared against the official 2.7.0 binary. Every URL a scenario fetches is the mock's, on loopback."""
import json
import time

from parity.codemode230 import execute
from parity.registry import scenario
from parity.sessions import boot


def call(name, args, id):
    return {"name": name, "args": args, "id": id}


def rule(action, resource, effect):
    return {"action": action, "resource": resource, "effect": effect}


def _quiet(event):
    """The durable events without `session.created` (it carries the binary's version) and the instructions' hashes,
    which cover prompt texts other batches of the catch-up port. Ephemeral events are left out: how many progress rows
    a script's requests to a loopback mock get is a race."""
    return bool((event.get("durable") or {}).get("aggregateID")) and event.get("type") not in (
        "session.created", "session.instructions.updated")


def _system(body):
    parts = []
    for message in body.get("messages", []):
        if message.get("role") != "system":
            continue
        content = message.get("content", "")
        parts.append(content if isinstance(content, str) else "".join(p.get("text", "") for p in content))
    return "\n".join(parts)


# Left out of the tools a request offers: the free OpenCode provider of 2.7.0's bundled catalog has no image or video
# models, so 2.7.0 offers neither tool here; ocd still bundles 2.6.7's catalog until batch S13 of the catch-up.
_S13_MEDIA_TOOLS = ("generate_image", "generate_video")


def _offer(ctx, label, request=0):
    """What one model request offered: the tool names, the `execute` tool as defined, and the frame of the Code Mode
    catalog instruction (its header up to `search`'s signature and the titles of its sections; the tools listed under
    them belong to other batches)."""
    requests = ctx.mock.main_requests()
    if callable(request):
        body = next((r["body"] for r in requests if isinstance(r["body"], dict) and request(r["body"])), None)
    else:
        body = requests[request]["body"] if len(requests) > request else None
    if not isinstance(body, dict):
        ctx.rec(label, "no request")
        return
    tools = [t.get("function", {}) for t in body.get("tools") or []]
    system = _system(body)
    # The instruction's own title line; other prompt texts mention Code Mode in passing.
    at = ("\n" + system).find("\n# Code Mode\n")
    catalog = None
    if at >= 0:
        lines = system[at:].split("\n")
        end = next((i for i, line in enumerate(lines) if line.startswith("- search(")), None)
        if end is not None:
            rest = lines[end + 1:]
            stop = next((i for i, line in enumerate(rest) if line.startswith("# ")), len(rest))
            catalog = {"header": "\n".join(lines[:end]),
                       # The catalog's own sections; full Code Mode's `## file(path) in Code Mode` after them is S25's.
                       "sections": [line for line in rest[:stop]
                                    if line in ("## Runtime API", "## Tools", "## Namespaces")]}
    ctx.rec(label, {
        "tools": sorted(t.get("name", "?") for t in tools if t.get("name") not in _S13_MEDIA_TOOLS),
        "execute": next((t for t in tools if t.get("name") == "execute"), None),
        "catalog": catalog,
    })


def _conversation(ctx, label, only=None):
    """The messages of each model request after the system prompt, with the names of the tools offered."""
    out = []
    for r in ctx.mock.main_requests():
        body = r["body"]
        if not isinstance(body, dict) or (only and not only(body)):
            continue
        out.append({"messages": [m for m in body.get("messages", []) if m.get("role") != "system"],
                    "tools": sorted(t.get("function", {}).get("name", "?") for t in body.get("tools") or []
                                    if t.get("function", {}).get("name") not in _S13_MEDIA_TOOLS)})
    ctx.rec(label, out)


def _prompt(ctx, sid, script, text, label):
    ctx.set_script(script)
    ctx.prompt(sid, text, label=f"{label}.prompt")


def _outputs(ctx, sid, label):
    """Each tool call of the session with how it ended, oldest first: the text the model gets, or the error."""
    _, body = ctx.call("messages", "GET", f"/api/session/{sid}/message", record=False)
    messages = body.get("data", body) if isinstance(body, dict) else body
    out = []
    for message in reversed(messages if isinstance(messages, list) else []):
        for part in message.get("content", []) if isinstance(message.get("content"), list) else []:
            if part.get("type") != "tool":
                continue
            state = part.get("state", {})
            out.append({"id": part.get("id"), "name": part.get("name"), "status": state.get("status"),
                        "content": state.get("content"), "error": state.get("error"),
                        "calls": (state.get("metadata") or {}).get("toolCalls")})
    ctx.rec(label, out)


@scenario("webfetch270", hold_for_title=0)
def webfetch270_offer(ctx):
    """No `webfetch` tool is offered; `execute`'s description offers `fetch` unless the rules deny every `webfetch`,
    where a program's `fetch` is refused; with `execute` denied there is no way to fetch; the catalog's new header."""
    base = f"http://127.0.0.1:{ctx.mock.port}"
    ctx.mock.routes["/page"] = (200, "fetched page\n")
    fetch = f'return await fetch("{base}/page").then((r) => r.text(), (e) => [e.name, e.message])'
    boot(ctx)
    cases = [
        ("default", None),
        ("fetch.denied", [rule("webfetch", "*", "deny")]),
        ("fetch.scoped", [rule("webfetch", f"{base}/secret", "deny")]),
        ("fetch.reopened", [rule("webfetch", "*", "deny"), rule("webfetch", f"{base}/*", "allow")]),
        ("fetch.asked", [rule("webfetch", "*", "ask"), rule("webfetch", f"{base}/*", "allow")]),
        ("execute.denied", [rule("execute", "*", "deny")]),
        ("all.denied", [rule("*", "*", "deny"), rule("execute", "*", "allow")]),
    ]
    for label, permissions in cases:
        body = {"permissions": permissions} if permissions else {}
        sid = ctx.create_session(f"{label}.create", **body)
        _prompt(ctx, sid, [{"tools": [execute(fetch, "call_fetch")]}, {"text": "Done."}], "fetch", label)
        _offer(ctx, f"{label}.offer")
        _outputs(ctx, sid, f"{label}.calls")
        ctx.rec(f"{label}.fetched", [r["path"] for r in ctx.mock.requests if r["kind"] == "GET"])
    plugins = ctx.data("plugins", "GET", "/api/plugin", record=False)
    ids = [p.get("id") for p in plugins] if isinstance(plugins, list) else plugins
    ctx.rec("plugins.webfetch", [i for i in ids if "fetch" in str(i)] if isinstance(ids, list) else ids)


@scenario("webfetch270", hold_for_title=0)
def webfetch270_leftover_plugin(ctx):
    """A config that still turns the removed `opencode.tool.webfetch` plugin off (or names it) loads as before."""
    ctx.set_script([{"text": "Done."}])
    ctx.make_project(config_extra={"plugins": ["-opencode.tool.webfetch", "-opencode.tool.glob"]})
    ctx.start()
    sid = ctx.create_session()
    ctx.prompt(sid, "hello")
    _offer(ctx, "offer")
    ctx.call("messages", "GET", f"/api/session/{sid}/message")


@scenario("webfetch270")
def webfetch270_missing_tool(ctx):
    """A model that still calls `webfetch` (alone, beside another call, and where `execute` is denied too) is told the
    tool does not exist, and nothing is requested."""
    base = f"http://127.0.0.1:{ctx.mock.port}"
    ctx.mock.routes["/page"] = (200, "fetched page\n")
    boot(ctx, files={"a.txt": "alpha\n"}, config_extra={"permission": {"*": "allow"}})
    script = [
        {"tools": [call("webfetch", {"url": f"{base}/page", "format": "text"}, "call_one")]},
        {"tools": [call("read", {"path": "a.txt"}, "call_read"),
                   call("webfetch", {"url": f"{base}/page"}, "call_two")]},
        {"tools": [call("WebFetch", {"url": f"{base}/page"}, "call_cased")]},
        {"text": "Done."},
    ]
    sid = ctx.create_session()
    _prompt(ctx, sid, script, "fetch", "default")
    ctx.call("default.messages", "GET", f"/api/session/{sid}/message")
    ctx.record_events("default.events", filt=_quiet, race_sort=("session.tool.success", "session.tool.failed"))
    ctx.record_llm("default.llm")
    ctx.rec("default.fetched", [r["path"] for r in ctx.mock.requests if r["kind"] == "GET"])
    denied = ctx.create_session("denied.create", permissions=[rule("execute", "*", "deny")])
    _prompt(ctx, denied, script[:1] + script[-1:], "fetch", "denied")
    _outputs(ctx, denied, "denied.calls")
    _conversation(ctx, "denied.llm")
    ctx.rec("denied.fetched", [r["path"] for r in ctx.mock.requests if r["kind"] == "GET"])


@scenario("webfetch270")
def webfetch270_fetch(ctx):
    """What the tool did, with `fetch()`: a text page, an HTML page (as it is: nothing converts it to Markdown), a
    redirect chain, a redirect to a denied URL and to a `file:` URL, a fragment, credentials, a closed port, a 404
    and a 500, each under the `webfetch` rules."""
    base = f"http://127.0.0.1:{ctx.mock.port}"
    html = "<html><head><title>T</title></head><body><h1>Title</h1><p>Some <b>bold</b> text.</p></body></html>"
    ctx.mock.routes["/page"] = (200, "fetched page\n")
    ctx.mock.routes["/html"] = (200, html, {"content-type": "text/html; charset=utf-8"})
    ctx.mock.routes["/r1"] = (302, "", {"location": "/r2"})
    ctx.mock.routes["/r2"] = (301, "", {"location": f"{base}/page#frag"})
    ctx.mock.routes["/to-secret"] = (307, "", {"location": "/secret"})
    ctx.mock.routes["/secret"] = (200, "secret\n")
    ctx.mock.routes["/to-file"] = (308, "", {"location": "file:///etc/hostname"})
    ctx.mock.routes["/missing"] = (404, {"error": "nope"})
    ctx.mock.routes["/broken"] = (500, {"error": "down"})
    shape = "(e) => ({ failed: [e?.name ?? typeof e, e?.message ?? String(e)] })"
    get = (f"const get = (url, init) => fetch(url, init).then(async (r) => "
           f"({{ status: r.status, url: r.url, redirected: r.redirected, type: r.headers.get('content-type'), "
           f"text: await r.text() }}), {shape})")
    programs = [
        f'{get}\nreturn [await get("{base}/page"), await get("{base}/html"), await get("{base}/page#top")]',
        f'{get}\nreturn [await get("{base}/r1"), await get("{base}/to-secret"), await get("{base}/to-file"), '
        f'await get("{base}/r1", {{ redirect: "manual" }})]',
        f'{get}\nreturn [await get("http://user:pw@127.0.0.1:{ctx.mock.port}/page"), await get("{base}/secret"), '
        f'await get("{base}/missing"), await get("{base}/broken")]',
        f'{get}\nconst closed = await get("http://127.0.0.1:9/closed")\n'
        'return [Object.keys(closed), closed.failed?.[0], typeof closed.failed?.[1]]',
        # An uncaught refusal ends the script; the request that already ran is listed.
        f'await fetch("{base}/page")\nawait fetch("{base}/secret")',
    ]
    permission = {"webfetch": {"*": "allow", f"{base}/secret": "deny"}}
    boot(ctx, [{"tools": [execute(code, f"call_{i}")]} for i, code in enumerate(programs)] + [{"text": "Done."}],
         config_extra={"permission": permission})
    sid = ctx.create_session()
    ctx.prompt(sid, "fetch them")
    ctx.call("messages", "GET", f"/api/session/{sid}/message")
    ctx.record_events(filt=_quiet)
    ctx.record_llm()
    ctx.rec("fetched", [r["path"] for r in ctx.mock.requests if r["kind"] == "GET"])


@scenario("webfetch270")
def webfetch270_always(ctx):
    """"Allow always" on a `fetch` ask saves the site (`origin` and `origin/*`), so another page of the site is
    fetched without asking; a rejected ask ends the script."""
    base = f"http://127.0.0.1:{ctx.mock.port}"
    ctx.mock.routes["/a?x=1"] = (200, "page a\n")
    ctx.mock.routes["/a"] = (200, "page a\n")
    ctx.mock.post_routes["/b"] = (200, {"posted": True})
    boot(ctx, [
        {"tools": [execute(f'return await (await fetch("{base}/a?x=1#top")).text()', "call_a")]},
        {"tools": [execute(f'return await (await fetch("{base}/b", {{ method: "POST", body: "data" }})).status',
                           "call_b")]},
        {"text": "Done."},
    ], config_extra={"permission": {"webfetch": "ask"}})
    sid = ctx.create_session()
    mark = len(ctx.server.events)
    ctx.prompt(sid, "fetch", wait=False)
    ev = ctx.wait_for("permission.asked", start=mark, timeout=30)
    if ev:
        ctx.rec("asked", {k: ev["data"].get(k) for k in ("action", "resources", "save", "metadata")})
        ctx.call("permission.reply", "POST", f"/api/session/{sid}/permission/{ev['data']['id']}/reply",
                 {"decision": "always"})
    ctx.wait_idle(sid, start=mark)
    ctx.call("permission.saved", "GET", "/api/permission/saved")
    _outputs(ctx, sid, "calls")
    # Another site's page is asked again; a reject ends the script like a declined tool call.
    other = f"http://localhost:{ctx.mock.port}/a"
    ctx.set_script([{"tools": [execute(f'return await (await fetch("{other}")).text()', "call_other")]},
                    {"text": "Stopped."}])
    mark = len(ctx.server.events)
    ctx.prompt(sid, "another", label="another.prompt", wait=False)
    ev = ctx.wait_for("permission.asked", start=mark, timeout=30)
    if ev:
        ctx.rec("another.asked", {k: ev["data"].get(k) for k in ("action", "resources", "save")})
        ctx.call("another.reply", "POST", f"/api/session/{sid}/permission/{ev['data']['id']}/reply",
                 {"decision": "reject"})
    ctx.wait_idle(sid, start=mark)
    _outputs(ctx, sid, "another.calls")
    ctx.record_events(filt=_quiet)


def _decide(ctx, sid, script, text, label, reply):
    """One prompt whose script asks once, answered with `reply`."""
    ctx.set_script(script)
    mark = len(ctx.server.events)
    ctx.prompt(sid, text, label=f"{label}.prompt", wait=False)
    ev = ctx.wait_for("permission.asked", start=mark, timeout=30)
    if ev:
        ctx.rec(f"{label}.asked", {k: ev["data"].get(k) for k in ("action", "resources", "save")})
        ctx.call(f"{label}.reply", "POST", f"/api/session/{sid}/permission/{ev['data']['id']}/reply", reply)
    else:
        ctx.rec(f"{label}.asked", None)
    ctx.wait_idle(sid, start=mark)


@scenario("webfetch270", timeout=240)
def webfetch270_declined(ctx):
    """A `fetch` ask the user rejects reaches the script as an error it may catch, and the turn goes on: uncaught,
    caught, rejected with a message, and caught then thrown again."""
    base = f"http://127.0.0.1:{ctx.mock.port}"
    ctx.mock.routes["/a"] = (200, "page a\n")
    boot(ctx, config_extra={"permission": {"webfetch": "ask"}})
    sid = ctx.create_session()
    caught = (f'try {{ await fetch("{base}/a") }} catch (e) '
              '{ return [e.name, e.message, e instanceof Error, Object.keys(e), String(e), e.stack] }')
    _decide(ctx, sid, [{"tools": [execute(f'return await (await fetch("{base}/a")).text()', "call_uncaught")]},
                       {"text": "Next."}], "fetch", "uncaught", {"decision": "reject"})
    _decide(ctx, sid, [{"tools": [execute(caught, "call_caught")]}, {"text": "Next."}], "again", "caught",
            {"decision": "reject"})
    _decide(ctx, sid, [{"tools": [execute(f'return await (await fetch("{base}/a")).text()', "call_corrected")]},
                       {"text": "Next."}], "once more", "corrected", {"decision": "reject", "message": "Use the docs."})
    rethrown = f'try {{ await fetch("{base}/a") }} catch (e) {{ console.log(e); throw e }}'
    _decide(ctx, sid, [{"tools": [execute(rethrown, "call_rethrown")]}, {"text": "Next."}], "and again", "rethrown",
            {"decision": "reject"})
    _outputs(ctx, sid, "calls")
    ctx.record_events(filt=_quiet)
    _conversation(ctx, "llm")
    ctx.rec("fetched", [r["path"] for r in ctx.mock.requests if r["kind"] == "GET"])


@scenario("webfetch270", timeout=240)
def webfetch270_declined_tool(ctx):
    """With `full_codemode`, a `tools.shell` ask the user rejects reaches the script the same way: uncaught, caught,
    and rejected with a message; so do a `Bun.file` read's ask and, with `codemode_agents`, the ask of an agent the
    script starts; a direct call's rejected ask still ends the turn."""
    boot(ctx, files={"a.txt": "alpha\n"},
         config_extra={"experimental": {"full_codemode": True, "codemode_agents": True},
                       "permission": {"shell": "ask", "read": "ask", "subagent": "ask"}})
    sid = ctx.create_session()
    run = 'return await tools.shell({ command: "echo hi" })'
    caught = 'try { await tools.shell({ command: "echo hi" }) } catch (e) { return [e.name, e.message] }'
    _decide(ctx, sid, [{"tools": [execute(run, "call_uncaught")]}, {"text": "Next."}], "run", "uncaught",
            {"decision": "reject"})
    _decide(ctx, sid, [{"tools": [execute(caught, "call_caught")]}, {"text": "Next."}], "again", "caught",
            {"decision": "reject"})
    _decide(ctx, sid, [{"tools": [execute(run, "call_corrected")]}, {"text": "Next."}], "once more", "corrected",
            {"decision": "reject", "message": "No shell."})
    seen = "catch (e) { return [e.name, e.message, String(e)] }"
    for label, code in (("file", 'return await Bun.file("a.txt").text()'),
                        ("file_caught", 'try { return await Bun.file("a.txt").text() } ' + seen),
                        ("agent", 'return await agent("say hi", { agent: "explore" })'),
                        ("agent_caught", 'try { return await agent("say hi", { agent: "explore" }) } ' + seen),
                        ("agent_start", 'try { return typeof (await agent.start({ agent: "explore" })) } ' + seen)):
        _decide(ctx, sid, [{"tools": [execute(code, f"call_{label}")]}, {"text": "Next."}], f"now {label}", label,
                {"decision": "reject"})
    _outputs(ctx, sid, "calls")
    ctx.record_events(filt=_quiet)
    # Where `execute` is denied the shell is a direct tool, and rejecting its ask ends the turn as before.
    direct = ctx.create_session("direct.create", permissions=[rule("execute", "*", "deny"), rule("shell", "*", "ask")])
    _decide(ctx, direct, [{"tools": [call("shell", {"command": "echo hi"}, "call_direct")]}, {"text": "Next."}], "run",
            "direct", {"decision": "reject"})
    _outputs(ctx, direct, "direct.calls")


@scenario("webfetch270")
def webfetch270_explore(ctx):
    """The `explore` agent allows `execute` in every build (its rule comes before `subagent`): its rules as listed, what
    a session of it is offered, a `fetch` it makes without asking, and the same as a subagent of `build`."""
    base = f"http://127.0.0.1:{ctx.mock.port}"
    ctx.mock.routes["/page"] = (200, "fetched page\n")
    code = (f'const page = await (await fetch("{base}/page")).text()\n'
            'return [page, search({}).items.map((item) => item.path), typeof tools.read]')
    boot(ctx, files={"a.txt": "alpha\n"})
    ctx.booted()
    agents = ctx.data("agents", "GET", "/api/agent", record=False)
    found = next((a for a in agents if a.get("id") == "explore"), None) if isinstance(agents, list) else agents
    ctx.rec("explore.permissions", found.get("permissions") if isinstance(found, dict) else found)
    sid = ctx.create_session("explore.create", agent="explore")
    _prompt(ctx, sid, [{"tools": [execute(code, "call_fetch")]},
                       {"tools": [call("read", {"path": "a.txt"}, "call_read")]},
                       {"text": "Found."}], "look", "explore")
    _offer(ctx, "explore.offer")
    _outputs(ctx, sid, "explore.calls")
    ctx.record_events("explore.events", filt=_quiet)
    ctx.record_llm("explore.llm")
    # As a subagent of `build`. The child runs beside its parent, so its turns are the ones matched by its system
    # prompt; the parent's own texts (the subagent tool's result, its report) belong to batch S2 and are left out.
    child = "You are a file search specialist."
    is_child = lambda body: child in _system(body)  # noqa: E731
    parent = ctx.create_session("parent.create")
    _prompt(ctx, parent, [
        {"tools": [call("subagent", {"description": "Look around", "prompt": "fetch the page", "agent": "explore"},
                        "call_sub")]},
        {"match": child, "tools": [execute(code, "call_child")]},
        {"match": child, "text": "The page says fetched page."},
        {"text": "Done."},
        {"text": "Done again."},
    ], "delegate", "parent")
    # The child may still be at work when its parent goes idle.
    deadline = time.time() + 60
    while time.time() < deadline and sum(1 for r in ctx.mock.main_requests()
                                         if isinstance(r["body"], dict) and is_child(r["body"])) < 2:
        time.sleep(0.2)
    time.sleep(1.0)
    _offer(ctx, "child.offer", request=is_child)
    _conversation(ctx, "child.llm", only=is_child)
    ctx.rec("fetched", [r["path"] for r in ctx.mock.requests if r["kind"] == "GET"])


SID = "ses_d31d99f6bffoldtranscriptaa"


def _old_messages(base):
    """A session as a 2.6.7-level release stored it: `webfetch` calls that completed (a text page, an HTML page as
    Markdown), failed (a 404, a denied URL) and one that never finished, and a `fetch` through `execute`."""
    def assistant(n, content, finish="tool-calls", completed=True):
        time = {"created": 1000 + n * 10, **({"completed": 1000 + n * 10 + 5} if completed else {})}
        return {"id": f"msg_{n:02d}oldtranscript{n:02d}aaaaaaaa", "type": "assistant", "agent": "build",
                "model": {"id": "m1", "providerID": "mock"}, "content": content, "time": time,
                **({"finish": finish, "cost": 0,
                    "tokens": {"input": 10, "output": 5, "reasoning": 0, "cache": {"read": 0, "write": 0}}}
                   if completed else {})}

    def tool(n, id, name, args, state):
        at = 1000 + n * 10
        return {"type": "tool", "id": id, "name": name, "executed": False, "state": {"input": args, **state},
                "time": {"created": at, "ran": at + 1, **({} if state["status"] == "running" else {"completed": at + 4})}}

    def done(text, content_type):
        return {"status": "completed", "content": [{"type": "text", "text": text}],
                "metadata": {"contentType": content_type, "truncated": False}}

    def failed(kind, message):
        return {"status": "error", "error": {"type": kind, "message": message}}

    return [
        {"id": "msg_00oldtranscript00aaaaaaaa", "type": "user", "text": "fetch them", "time": {"created": 1000}},
        assistant(1, [tool(1, "call_text", "webfetch", {"url": f"{base}/page", "format": "text"},
                           done("fetched page\n", "text/plain"))]),
        assistant(2, [tool(2, "call_html", "webfetch", {"url": f"{base}/html"},
                           done("# Title\n\nSome **bold** text.", "text/html; charset=utf-8"))]),
        assistant(3, [tool(3, "call_missing", "webfetch", {"url": f"{base}/missing", "format": "text"},
                           failed("unknown", f"StatusCode: non 2xx status code (404 GET {base}/missing)"))]),
        assistant(4, [tool(4, "call_denied", "webfetch", {"url": f"{base}/secret", "format": "text"},
                           failed("permission.rejected", "Permission denied: webfetch"))]),
        assistant(5, [tool(5, "call_execute", "execute", {"code": f'return await (await fetch("{base}/page")).text()'},
                           {"status": "completed", "content": [{"type": "text", "text": "fetched page\n"}],
                            "metadata": {"toolCalls": [{"tool": "fetch", "status": "completed",
                                                        "input": {"method": "GET", "url": f"{base}/page"}}],
                                         "truncated": False}})]),
        assistant(6, [{"type": "text", "text": "Fetched."}], finish="stop"),
    ]


@scenario("webfetch270")
def webfetch270_old_transcript(ctx):
    """A session an older release recorded with `webfetch` calls: listed as stored, replayed to the model with the
    calls and their results, forked and exported the same; a new `webfetch` call in it fails as an unknown tool."""
    base = f"http://127.0.0.1:{ctx.mock.port}"
    ctx.mock.routes["/page"] = (200, "fetched page\n")
    boot(ctx, config_extra={"permission": {"webfetch": "allow"}})
    template = ctx.data("template", "POST", "/api/session", {"location": {"directory": ctx.project}, "title": "Old"},
                        record=False)
    ctx.booted()
    ctx.call("import", "POST", "/api/experimental/session/import",
             {"info": {**template, "id": SID}, "location": {"directory": ctx.project}, "messages": _old_messages(base)})
    ctx.call("messages", "GET", f"/api/session/{SID}/message")
    ctx.call("context", "GET", f"/api/session/{SID}/context")
    _, exported = ctx.call("export", "GET", f"/api/experimental/session/{SID}/export", record=False)
    data = exported.get("data", exported) if isinstance(exported, dict) else exported
    ctx.rec("export.messages", data.get("messages") if isinstance(data, dict) else data)
    _prompt(ctx, SID, [
        {"tools": [call("webfetch", {"url": f"{base}/page", "format": "text"}, "call_again")]},
        {"tools": [execute(f'return await (await fetch("{base}/page")).text()', "call_fetch")]},
        {"text": "Done."},
    ], "again", "again")
    _outputs(ctx, SID, "again.calls")
    ctx.record_events("again.events", filt=_quiet)
    ctx.record_llm("again.llm")
    ctx.rec("again.fetched", [r["path"] for r in ctx.mock.requests if r["kind"] == "GET"])
    fork = ctx.data("fork", "POST", f"/api/session/{SID}/fork", {})
    if isinstance(fork, dict) and fork.get("id"):
        _outputs(ctx, fork["id"], "fork.calls")
        _prompt(ctx, fork["id"], [{"text": "Forked."}], "and the fork", "fork")
        ctx.record_llm("fork.llm")
    # A revert to before the old calls, staged and committed: the old messages go like any others.
    ctx.call("revert.stage", "POST", f"/api/session/{SID}/revert/stage",
             {"messageID": "msg_03oldtranscript03aaaaaaaa", "files": False})
    ctx.call("revert.commit", "POST", f"/api/session/{SID}/revert/commit", {})
    _outputs(ctx, SID, "reverted.calls")


@scenario("webfetch270")
def webfetch270_script_texts(ctx):
    """A failed script's texts: the hint for reading `inputs` without a block in that call (and when it is not given),
    an input block closed by a tag with trailing blanks, one never closed (after code, with a commented tag, inside a
    template literal or a block comment), and the calls that already ran."""
    base = f"http://127.0.0.1:{ctx.mock.port}"
    ctx.mock.routes["/page"] = (200, "fetched page\n")
    ctx.mock.post_routes["/page"] = (200, {"posted": True})
    programs = [
        "return inputs.foo",
        "return other.foo",
        "// @input: note <<'END'\nhi\nEND\nthrow new ReferenceError(\"Unknown identifier 'inputs'.\")",
        "throw new Error(\"ReferenceError: Unknown identifier 'inputs'.\")",
        "throw new ReferenceError(\"Unknown identifier 'inputs'.\")",
        "try { inputs } catch (e) { return [e.name, e.message] }",
        f'await fetch("{base}/page")\nreturn inputs.note',
        "// @input: body <<'END'\nhello\nEND  \t\nreturn inputs.body",
        "// @input: script <<'EOF'\ncat <<EOF\nEOF\necho done\nEOF \t",
        "// @input: body <<'END'\nconst x = 1\n// END\nEND\nreturn inputs.body",
        "// @input: body <<'END'\nhello\n// END\nreturn inputs.body",
        "const x = 1\n// @input: note <<'EOF'\nhello\nreturn x",
        "const x = 1\n// @input: note <<'EOF'\nhello\n  //  EOF \t\nreturn x",
        "const s = `\n// @input: note <<'EOF'\n`\nreturn s",
        "/*\n// @input: note <<'EOF'\n*/\nreturn typeof inputs",
        "const s = `a` + '`'\n// @input: note <<'EOF'\nreturn s",
        "const s = `\n// @input: note <<'EOF'\ntext\nEOF\n`\nreturn [s, inputs.note]",
        f'await fetch("{base}/page")\nawait fetch("{base}/page", {{ method: "POST", body: "x" }})\nthrow new Error("stop")',
    ]
    boot(ctx, [{"tools": [execute(code, f"call_{i}")]} for i, code in enumerate(programs)] + [{"text": "Done."}],
         config_extra={"permission": {"webfetch": "allow"}})
    sid = ctx.create_session()
    ctx.prompt(sid, "run them")
    _outputs(ctx, sid, "calls")
    ctx.record_events(filt=_quiet)
    ctx.record_llm()


@scenario("webfetch270", hold_for_title=0)
def webfetch270_full_texts(ctx):
    """With `full_codemode` and `codemode_repl`: `execute`'s description and `timeout` input with and without `fetch`,
    and the `inputs` hint in the REPL, where variables carry over and input blocks do not."""
    full = {"experimental": {"full_codemode": True, "codemode_repl": True}}
    ctx.set_script([])
    ctx.make_project(config_extra={**full, "permission": {"*": "allow"}})
    ctx.start()
    sid = ctx.create_session("repl.create")
    _prompt(ctx, sid, [
        {"tools": [execute("// @input: memo <<'END'\nhi\nEND\nconst kept = inputs.memo\nkept", "call_block")]},
        {"tools": [execute("[kept, typeof inputs]", "call_kept")]},
        {"tools": [execute("inputs.memo", "call_reused")]},
        {"text": "Done."},
    ], "repl", "repl")
    _offer(ctx, "repl.offer")
    _outputs(ctx, sid, "repl.calls")
    denied = ctx.create_session("denied.create", permissions=[rule("webfetch", "*", "deny")])
    _prompt(ctx, denied, [{"text": "Done."}], "hello", "denied")
    _offer(ctx, "denied.offer")
    # Full Code Mode without the REPL: each call is a fresh program.
    ctx.stop()
    with open(f"{ctx.project}/opencode.json") as f:
        config = json.load(f)
    config["experimental"]["codemode_repl"] = False
    with open(f"{ctx.project}/opencode.json", "w") as f:
        json.dump(config, f, indent=2)
    ctx.start()
    fresh = ctx.create_session("fresh.create")
    _prompt(ctx, fresh, [{"tools": [execute("return inputs.memo", "call_fresh")]}, {"text": "Done."}], "fresh", "fresh")
    _offer(ctx, "fresh.offer")
    _outputs(ctx, fresh, "fresh.calls")
    denied = ctx.create_session("fresh.denied.create", permissions=[rule("webfetch", "*", "deny")])
    _prompt(ctx, denied, [{"text": "Done."}], "hello", "fresh.denied")
    _offer(ctx, "fresh.denied.offer")
