"""opencode 2.7.0's OpenCode API from Code Mode (batch S10 of the 2.7.0 catch-up; #76688, #76081, #75959, #75802,
#77067, #77063): `fetch("opencode:///api/...")` inside `execute` reaches the server's own routes in process, signed
in, under the `opencode_api` permission. Which URLs, methods, headers and bodies are refused and in what order, the
curated routes (each one called) and the routes outside them, what is asked, what "Allow always" saves, a reject, a
directory outside the project, what a response looks like to the script, `plan`'s deny, an automation's script (no API
there), the OpenCode skill's API section and files, and a config that still sets the removed `opencode_api` flag.

Compared against the official 2.7.0 binary. Every `opencode:` URL stays inside the binary under test; the only other
server is the mock on loopback."""
import base64
import json
import os
import re
import shutil
import time

from parity.codemode230 import execute
from parity.harness import PASSWORD, git
from parity.registry import scenario
from parity.sessions import boot
from parity.tui270 import ENTER, Tui, grep, opened, seed, slash_ready
from parity.webfetch270 import _conversation, _outputs, rule

# What a refused call gives a script, and a whole response.
TRY = ("const attempt = (url, init) => fetch(url, init).then((r) => ['sent', r.status], "
       "(e) => [e instanceof TypeError ? 'TypeError' : e?.name, e?.message ?? String(e)])\n")
# The status and the shape (not the values) of each call's answer.
SHAPE = r"""
const shape = (v, depth = 2) => Array.isArray(v) ? (v.length && depth ? [shape(v[0], depth - 1)] : [])
  : v && typeof v === 'object' ? (depth ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, shape(v[k], depth - 1)])) : 'object')
  : v === null ? 'null' : typeof v
const call = async (method, path, body) => {
  const init = { method }
  if (body !== undefined) init.body = typeof body === 'string' ? body : JSON.stringify(body)
  const r = await fetch(`opencode://${path}`, init)
  const text = await r.text()
  let value
  try { value = JSON.parse(text) } catch { value = text === '' ? 'empty' : 'text' }
  return { status: r.status, value }
}
const out = []
const row = async (method, path, body, show) => {
  const { status, value } = await call(method, path, body)
  out.push([`${method} ${path.split('?')[0]}`, status, status >= 400 ? [value?._tag, value?.message] : show ? show(value) : shape(value)])
  return value
}
"""


def _run(ctx, programs, label="calls", text="call the API", sid=None, **session):
    """Each program in its own `execute` call, one turn; records how each call ended."""
    ctx.set_script([{"tools": [execute(code, f"call_{label}_{i}")]} for i, code in enumerate(programs)]
                   + [{"text": "Done."}])
    sid = sid or ctx.create_session(f"{label}.create", **session)
    ctx.prompt(sid, text, label=f"{label}.prompt")
    _outputs(ctx, sid, label)
    return sid


def _asked(ctx, sid, decide, mark, count):
    """Answers the next `count` permission requests of a session with `decide` (one reply body per request, or one
    for all) and records each request."""
    seen = []
    for index in range(count):
        ev = ctx.wait_for("permission.asked", start=mark, timeout=30,
                          pred=lambda e: e["data"].get("id") not in [s["id"] for s in seen])
        if not ev:
            ctx.rec("asked.missing", index)
            return
        seen.append(ev["data"])
        ctx.rec(f"asked.{index}", {k: ev["data"].get(k) for k in
                                   ("action", "resources", "save", "metadata", "aliases", "source")})
        reply = decide[index] if isinstance(decide, list) else decide
        ctx.call(f"reply.{index}", "POST", f"/api/session/{sid}/permission/{ev['data']['id']}/reply", reply)


@scenario("api270", hold_for_title=0)
def api270_refused_urls(ctx):
    """What is refused before anything is asked: a URL that isn't a canonical `opencode:///api/...`, the
    `auth_token` query, an unknown method, a route outside the list, HEAD and OPTIONS; and the order of the checks."""
    boot(ctx)
    urls = [
        "opencode://api/session", "opencode:x@evil.com/api/info", "opencode:///openapi.json", "opencode:/api/info",
        "opencode:api/info", "OPENCODE:///api/info", " opencode:///api/info", "opencode:////api/info",
        "opencode:////opencode.local/api/info", "opencode://localhost/api/info", "opencode://u:p@/api/session",
        "opencode://u:p@h/api/session", "opencode://h:99999/api/session", "opencode://a b/api/session",
        "opencode:///api", "opencode:///api/", "opencode:///", "opencode:///api/session/", "opencode:///api//session",
        "opencode:///api/session;foo", "opencode:///api/%73ession", "opencode:///api/%2e%2e/openapi.json",
        "opencode:///api/session/../../openapi.json", "opencode:///api/session\\..\\permission/request",
        "opencode:///api/agent/bad%zz", "opencode:///api/agent/bad%", "opencode:///api/agent/bad%FF",
        "opencode:///api/agent/a%7Eb", "opencode:///api/info?auth_token=abc", "opencode:///api/info?a=1&auth_token=",
        "opencode:///api/info??auth_token=1", "opencode:///api/info?auth%5Ftoken=1",
        "opencode:///api/info#?auth_token=1",
    ]
    methods = ['"*"', '"FOO"', '"POST "', '""', "200", "null", '"head"', '"OPTIONS"', '"get"', "undefined", "{}",
               '"TRACE"', '"CONNECT"']
    routes = [
        ("GET", "credential"), ("POST", "pair"), ("POST", "experimental/generate"), ("GET", "CREDENTIAL"),
        ("GET", "SESSION"), ("GET", "vcs-extra"), ("HEAD", "session"), ("OPTIONS", "info"), ("GET", "nothing/here"),
        ("DELETE", "session"), ("PUT", "info"), ("GET", "session/ses_x/export"), ("POST", "session/ses_x/shell"),
        ("GET", "config"), ("GET", "event"), ("POST", "session/ses_x/permission/per_x/reply"), ("GET", "..%2fopenapi.json"),
        ("GET", "provider-extra/x"), ("GET", "auth"), ("POST", "mcp"), ("GET", "session/ses_x/message/msg_x/more/%3Bx"),
    ]
    _run(ctx, [
        TRY + f"const out = []\nfor (const url of {json.dumps(urls)}) out.push([url, ...await attempt(url)])\nreturn out",
        TRY + f"const out = []\nfor (const method of [{', '.join(methods)}]) "
              "out.push([String(method), ...await attempt('opencode:///api/info', { method })])\nreturn out",
        TRY + f"const out = []\nfor (const [method, path] of {json.dumps(routes)}) "
              "out.push(await attempt(`opencode:///api/${path}`, { method }))\nreturn out",
        # Which check comes first.
        TRY + """const gone = AbortSignal.abort(), own = AbortSignal.abort(new RangeError('mine')), text = AbortSignal.abort('why')
        return [
          await attempt('opencode:///nope', { signal: 1, method: 'FOO' }),
          await attempt('opencode:///api/info?auth_token=1', { method: 'FOO' }),
          await attempt('opencode:///api/credential', { method: 'FOO', signal: gone }),
          await attempt('opencode:///api/credential', { signal: gone }),
          await attempt('opencode:///api/info', { signal: own }),
          await attempt('opencode:///api/info', { signal: text }),
          await attempt('opencode:///api/credential', { headers: { 'bad header': '1' } }),
          await attempt('opencode:///api/session', { method: 'POST', headers: { 'bad header': '1' }, body: { a: 1 } }),
          // Its text names `file()`, which full Code Mode gets in batch S25.
          (await attempt('opencode:///api/session', { method: 'POST', body: { a: 1 } }))[0],
          await attempt('opencode:///api/info', { body: { a: 1 }, headers: { 'bad header': '1' } }),
        ]""",
    ], permissions=[rule("opencode_api", "*", "deny")])


@scenario("api270", hold_for_title=0)
def api270_refused_bodies(ctx):
    """A session's permissions can't be set (whatever the body is made of), a relative directory is refused, and a
    body no JSON reads goes through to the server."""
    boot(ctx, config_extra={"permission": {"opencode_api": "allow"}})
    payload = json.dumps({"title": "x", "permissions": [rule("*", "*", "allow")]})
    _run(ctx, [
        TRY + f"const text = {json.dumps(payload)}, out = []\n" + """
        for (const [method, path] of [['POST', 'session'], ['PATCH', `session/${sessionID}`]])
          for (const body of [text, '\\uFEFF' + text, '\\uFEFF\\uFEFF' + text, new TextEncoder().encode(text), new TextEncoder().encode(text).buffer,
                              new URLSearchParams({ permissions: '[]' }), '{"permissions":null}', '[{"permissions":1}]'])
            out.push(await attempt(`opencode:///api/${path}`, { method, body }))
        return out""",
        TRY + """const out = []
        for (const dir of ['sub', '~/x', './a', '..', ' /tmp'])
          out.push(await attempt(`opencode:///api/vcs?location[directory]=${encodeURIComponent(dir)}`))
        out.push(await attempt('opencode:///api/vcs', { headers: { 'x-opencode-directory': 'sub%2Fdir' } }))
        out.push(await attempt('opencode:///api/session', { method: 'POST', body: JSON.stringify({ location: { directory: 'sub' } }) }))
        out.push(await attempt('opencode:///api/worktree', { method: 'DELETE', body: JSON.stringify({ projectID: 'x', directory: 'sub' }) }))
        out.push(await attempt('opencode:///api/project/x', { method: 'PATCH', body: JSON.stringify({ canonical: 'sub' }) }))
        return out""",
        TRY + """return [
          await attempt('opencode:///api/session', { method: 'POST', body: '{bad' }),
          await attempt('opencode:///api/session', { method: 'POST', body: 123 }),
          await attempt('opencode:///api/session', { method: 'POST', body: 'plain', headers: { 'content-type': 'text/plain' } }),
          await attempt('opencode:///api/session', { method: 'POST' }),
          await attempt('opencode:///api/session', { method: 'POST', body: '' }),
          await attempt('opencode:///api/session', { method: 'POST', body: new Uint8Array() }),
          await attempt(`opencode:///api/session/${sessionID}`, { method: 'PATCH', body: new URLSearchParams({ title: 'x' }) }),
        ]""",
    ])


@scenario("api270", hold_for_title=0, timeout=240)
def api270_routes(ctx):
    """Every route of the list that changes nothing outside the session, with its status and the shape of its answer;
    then what a script does with them: child sessions, titles, forks, prompts, automations, blobs, worktrees."""
    boot(ctx, files={"a.txt": "alpha\n"}, git_repo=True, config_extra={"permission": {"opencode_api": "allow"}})
    reads = [
        "session", "session?limit=1&order=asc", "session/active", "session/${sessionID}", "session/${sessionID}/context",
        "session/${sessionID}/diff", "session/${sessionID}/inbox", "session/${sessionID}/message",
        "session/${sessionID}/message?limit=1", "session/${sessionID}/form", "session/${sessionID}/permission", "form",
        "permission/request", "experimental/automation", "experimental/job", "location", "project", "worktree?projectID=x",
        "vcs", "vcs/status", "vcs/branch", "vcs/base", "vcs/diff?mode=git", "info", "agent", "agent/build", "agent/nope", "command",
        "model/default", "provider/mock", "provider/nope", "reference", "mcp", "mcp/resource", "plugin",
        "experimental/blob", "experimental/blob/nope", "session/ses_nope", "session/nope", "session/ses_nope/message",
        "session/${sessionID}/message/msg_nope", "session/${sessionID}/form/frm_nope", "session/${sessionID}/permission/per_nope",
        "experimental/automation/aut_nope", "experimental/generate/video/nope",
    ]
    rows = "\n".join(f"await row('GET', `/api/{path}`)" for path in reads)
    sid = _run(ctx, [
        SHAPE + rows + "\nreturn out",
        SHAPE + """
        await row('GET', '/api/skill', undefined, (v) => v.data.map((s) => s.id).sort())
        await row('GET', '/api/model', undefined, (v) => Object.keys(v))
        await row('GET', '/api/provider', undefined, (v) => Object.keys(v))
        return out""",
        SHAPE + """
        const child = await row('POST', '/api/session', { title: 'child', parentID: sessionID }, (v) => [v.data.title, v.data.parentID === sessionID])
        const id = child.data.id
        await row('PATCH', `/api/session/${id}`, { title: 'renamed' })
        await row('GET', `/api/session/${id}`, undefined, (v) => v.data.title)
        await row('POST', `/api/session/${id}/agent`, { agent: 'plan' })
        await row('POST', `/api/session/${id}/model`, { model: { providerID: 'mock', id: 'm1' } })
        await row('POST', `/api/session/${id}/synthetic`, { text: 'a note', description: 'note' })
        await row('POST', `/api/session/${id}/interrupt`)
        await row('POST', `/api/session/${id}/fork`, {})
        await row('POST', `/api/session/${id}/command`, { name: 'nope', text: '/nope' })
        await row('PATCH', `/api/session/${id}/inbox/msg_nope`, { delivery: 'queue' })
        await row('DELETE', `/api/session/${id}/inbox/msg_nope`)
        await row('POST', `/api/session/${id}/form/frm_nope/reply`, { answer: {} })
        await row('POST', `/api/experimental/session/${id}/wait`)
        await row('DELETE', `/api/session/${id}`)
        await row('GET', `/api/session/${id}`)
        return out""",
        SHAPE + """
        const made = await row('POST', '/api/experimental/automation', { type: 'prompt', description: 'later', prompt: 'hi', trigger: { type: 'at', time: 4102444800000 }, sessionID })
        await row('GET', '/api/experimental/automation', undefined, (v) => v.data?.length)
        const id = made?.data?.id ?? 'aut_none'
        await row('GET', `/api/experimental/automation/${id}`)
        await row('POST', `/api/experimental/automation/${id}/pause`)
        await row('POST', `/api/experimental/automation/${id}/resume`)
        await row('PATCH', `/api/experimental/automation/${id}`, { description: 'other' })
        await row('DELETE', `/api/experimental/automation/${id}`)
        await row('POST', '/api/experimental/job/job_nope/cancel')
        await row('POST', '/api/location/reload')
        await row('POST', '/api/vcs/init')
        await row('POST', '/api/worktree/refresh', { projectID: 'nope' })
        await row('PATCH', '/api/project/nope', { name: 'x' })
        await row('POST', '/api/experimental/mcp/nope/connect')
        await row('POST', '/api/experimental/mcp/nope/disconnect')
        await row('POST', '/api/experimental/generate/text', { prompt: 1 })
        await row('POST', '/api/experimental/generate/image', {})
        await row('POST', '/api/experimental/generate/speech', {})
        await row('POST', '/api/experimental/generate/transcription', {})
        await row('POST', '/api/experimental/generate/video', {})
        await row('POST', '/api/experimental/generate/decisions', {})
        return out""",
        # A blob, sent as bytes and read back as bytes.
        """
        const made = await fetch('opencode:///api/experimental/blob?mime=text%2Fplain&filename=n.txt', { method: 'POST', body: new TextEncoder().encode('blob text') })
        const text = await made.text()
        let id; try { id = JSON.parse(text).data?.id ?? JSON.parse(text).id } catch {}
        const read = await fetch(`opencode:///api/experimental/blob/${id}/content`)
        const gone = await fetch(`opencode:///api/experimental/blob/${id}`, { method: 'DELETE' })
        return [made.status, made.status >= 400 ? text : 'made', read.status, read.headers.get('content-type'), await read.text(), gone.status]""",
        # A generation by the session's own model and by a route of its own.
        SHAPE + """
        await row('POST', `/api/session/${sessionID}/generate`, { prompt: 'one line' }, (v) => v)
        await row('POST', '/api/experimental/generate/text', { prompt: 'a line', model: { providerID: 'mock', id: 'm1' } }, (v) => v)
        return out""",
    ])
    ctx.call("session", "GET", f"/api/session/{sid}")


@scenario("api270", hold_for_title=0)
def api270_prompt_another(ctx):
    """A script prompts another session and waits for it, then reads its answer."""
    boot(ctx, config_extra={"permission": {"opencode_api": "allow"}})
    code = """
    const json = async (path, init) => { const r = await fetch(`opencode:///api/${path}`, init); return r.status === 204 ? 204 : r.json() }
    const made = await json('session', { method: 'POST', body: JSON.stringify({ title: 'worker' }) })
    const id = made.data.id
    const sent = await json(`session/${id}/prompt`, { method: 'POST', body: JSON.stringify({ text: 'do the work' }) })
    const waited = await json(`experimental/session/${id}/wait`, { method: 'POST' })
    const messages = await json(`session/${id}/message`)
    return [Object.keys(sent.data ?? sent).sort(), waited, messages.data.map((m) => [m.type, m.text ?? m.content?.map?.((c) => c.text)])]
    """
    ctx.set_script([{"tools": [execute(code, "call_worker")]}, {"text": "The work is done."}, {"text": "All done."}])
    sid = ctx.create_session()
    ctx.prompt(sid, "start a worker")
    _outputs(ctx, sid, "calls")
    ctx.data("sessions", "GET", "/api/session")


@scenario("api270", hold_for_title=0)
def api270_response(ctx):
    """The response a script gets: its URL, status text, type and headers, its body read whole, in chunks and twice,
    a clone, a redirect, an event-free 204, a 404; and the headers of the request the script may not set."""
    boot(ctx, config_extra={"permission": {"opencode_api": "allow"}})
    _run(ctx, [
        """const r = await fetch('opencode:///api/info', { headers: { authorization: 'Basic spoof', cookie: 'a=b', host: 'evil.example', origin: 'https://evil.example', 'x-keep': 'yes' } })
        const head = [r.url, r.status, r.statusText, r.ok, r.type, r.redirected, r.bodyUsed]
        const headers = [...r.headers].map(([k, v]) => [k, k === 'content-length' ? 'n' : v]).sort()
        const copy = r.clone()
        const keys = Object.keys(await r.json()).sort()
        return [head, headers, keys, r.bodyUsed, Object.keys(JSON.parse(await copy.text())).sort(), await r.text().catch((e) => e.message)]""",
        """const r = await fetch(`opencode:///api/session/${sessionID}/message`)
        let size = 0; for await (const chunk of r.body) size += chunk.length
        const empty = await fetch(`opencode:///api/session/${sessionID}/agent`, { method: 'POST', body: JSON.stringify({ agent: 'build' }) })
        const missing = await fetch('opencode:///api/session/ses_missing')
        return [size > 0, [empty.status, empty.statusText, empty.body === null, [...empty.headers].sort(), await empty.text()],
                [missing.status, missing.ok, [...missing.headers].map(([k]) => k).sort(), await missing.json()]]""",
        """const big = await fetch('opencode:///api/agent', { headers: { 'accept-encoding': 'gzip' } })
        const list = (await big.json()).data
        return [[...big.headers].map(([k, v]) => [k, k === 'content-length' || k === 'etag' ? 'n' : v]).sort(), Array.isArray(list)]""",
        """const c = new AbortController()
        const waiting = fetch(`opencode:///api/experimental/session/${sessionID}/wait`, { method: 'POST', signal: c.signal })
        const info = await fetch('opencode:///api/info')
        c.abort()
        const first = await waiting.catch((e) => [e instanceof DOMException, e.name, e.message])
        const d = new AbortController()
        const again = fetch(`opencode:///api/experimental/session/${sessionID}/wait`, { method: 'POST', signal: d.signal })
        await fetch('opencode:///api/info')
        d.abort('why')
        const second = await again.catch((e) => [typeof e, e?.name, e?.message, String(e)])
        const t = await fetch(`opencode:///api/experimental/session/${sessionID}/wait`, { method: 'POST', signal: AbortSignal.timeout(200) }).catch((e) => [e.name, e.message])
        return [info.status, first, second, t]""",
    ])


PROMPT = ("try { const r = await fetch(`opencode:///api/session/${sessionID}/synthetic`, { method: 'POST', "
          "body: JSON.stringify({ text: 'from a script' }) }); return ['sent', r.status] } "
          "catch (e) { return ['failed', e instanceof Error, e.name, e.message, String(e)] }")


@scenario("api270", hold_for_title=0)
def api270_ask_always(ctx):
    """The `opencode_api` ask: the method and path as its resource, the list's pattern to save, the request as its
    input. "Allow always" covers that route for any session and not its other methods."""
    boot(ctx)
    # `opencode_api` has no rule of its own: what the default rules say is checked as well.
    sid = ctx.create_session()
    ctx.set_script([
        {"tools": [execute(PROMPT, "call_one")]}, {"tools": [execute(PROMPT, "call_two")]},
        {"tools": [execute(f"const r = await fetch(`opencode:///api/session/${{sessionID}}?{'x' * 20}=1`); return r.status", "call_three")]},
        {"text": "Done."}])
    mark = len(ctx.server.events)
    ctx.prompt(sid, "note it", wait=False, label="default.prompt")
    ctx.wait_idle(sid, start=mark, timeout=40)
    _outputs(ctx, sid, "default")


@scenario("api270", hold_for_title=0)
def api270_ask(ctx):
    """With `opencode_api: ask`: allowed once, always, and rejected with and without feedback."""
    boot(ctx, config_extra={"permission": {"opencode_api": "ask"}})
    sid = ctx.create_session()
    other = ctx.create_session("other.create")
    long = ("try { const r = await fetch('opencode:///api/session?order=asc', { method: 'post', headers: { 'content-type': 'application/json' }, "
            "body: JSON.stringify({ title: 't'.repeat(600) }) }); return r.status } catch (e) { return [e.name, e.message] }")
    binary = ("try { const r = await fetch('opencode:///api/experimental/blob', { method: 'POST', body: new Uint8Array(1234) }); "
              "return 'sent' } catch (e) { return [e.name, e.message] }")
    ctx.set_script([{"tools": [execute(PROMPT, "call_one")]}, {"tools": [execute(long, "call_long")]},
                    {"tools": [execute(binary, "call_binary")]}, {"text": "Done."}])
    mark = len(ctx.server.events)
    ctx.prompt(sid, "note it", wait=False, label="once.prompt")
    _asked(ctx, sid, [{"decision": "once"}, {"decision": "reject"},
                      {"decision": "reject", "message": "not that way"}], mark, 3)
    ctx.wait_idle(sid, start=mark)
    _outputs(ctx, sid, "once")
    ctx.call("saved.none", "GET", "/api/permission/saved")
    ctx.set_script([{"tools": [execute(PROMPT, "call_always")]}, {"tools": [execute(PROMPT, "call_again")]},
                    {"text": "Done."}])
    mark = len(ctx.server.events)
    ctx.prompt(sid, "note it again", wait=False, label="always.prompt")
    _asked(ctx, sid, {"decision": "always"}, mark, 1)
    ctx.wait_idle(sid, start=mark)
    ctx.call("saved", "GET", "/api/permission/saved")
    # The saved route covers another session; another route of it is asked for.
    get = ("const r = await fetch(`opencode:///api/session/${sessionID}`); return r.status")
    ctx.set_script([{"tools": [execute(PROMPT, "call_other")]}, {"tools": [execute(get, "call_get")]},
                    {"text": "Stopped."}])
    mark = len(ctx.server.events)
    ctx.prompt(other, "note it there", wait=False, label="other.prompt")
    _asked(ctx, other, {"decision": "reject"}, mark, 1)
    ctx.wait_idle(other, start=mark)
    _outputs(ctx, other, "other")
    _conversation(ctx, "llm")


@scenario("api270", hold_for_title=0)
def api270_rules(ctx):
    """Rules name a route by method and path: a denied one is refused without asking (also through an encoded
    spelling), the rest is allowed; the query takes no part."""
    boot(ctx, config_extra={"permission": {"opencode_api": {
        "*": "allow", "POST /api/session": "deny", "DELETE *": "deny", "GET /api/session/*/message*": "deny",
        "GET /api/agent/b:c": "deny"}}})
    _run(ctx, [TRY + """return [
      await attempt('opencode:///api/session', { method: 'POST', body: '{}' }),
      await attempt('opencode:///api/session?x=1', { method: 'post', body: '{}' }),
      await attempt('opencode:///api/session'),
      await attempt(`opencode:///api/session/${sessionID}`, { method: 'DELETE' }),
      await attempt(`opencode:///api/session/${sessionID}/message`),
      await attempt(`opencode:///api/session/${sessionID}/context`),
      await attempt('opencode:///api/agent/b%3ac'),
      await attempt('opencode:///api/agent/a/../b%3Ac?y'),
      await attempt('opencode:///api/info'),
    ]"""])


@scenario("api270", hold_for_title=0)
def api270_directories(ctx):
    """A directory outside the project, named in the query, the header or the body, asks `external_directory` first;
    the project's own folder and its worktrees do not; the answer comes from the named directory."""
    boot(ctx, files={"a.txt": "alpha\n", "sub/b.txt": "b\n"}, git_repo=True,
         config_extra={"permission": {"opencode_api": "allow", "external_directory": "ask"}})
    outside = os.path.join(ctx.work, "outside")
    second = os.path.join(ctx.work, "second")
    linked = os.path.join(ctx.work, "linked")
    for d in (outside, second):
        os.makedirs(d, exist_ok=True)
    if os.path.isdir(linked):
        shutil.rmtree(linked)
    git(ctx.project, "worktree", "add", "-q", "-b", "side", linked)
    where = ("const where = async (url, init) => { try { const r = await fetch(url, init); const v = await r.json(); "
             "return [r.status, v.directory ?? v.data?.location?.directory ?? v._tag ?? v] } catch (e) { return [e.name, e.message] } }\n")
    sid = ctx.create_session()
    project = ctx.data("project", "GET", "/api/location", record=False)
    pid = (project.get("project") or {}).get("id") if isinstance(project, dict) else None
    ctx.data("refreshed", "POST", "/api/worktree/refresh", {"projectID": pid}, record=False)
    inside = (where + f"return [await where('opencode:///api/location'), await where('opencode:///api/location?location[directory]={ctx.project}/sub'), "
              f"await where('opencode:///api/location', {{ headers: {{ 'x-opencode-directory': encodeURIComponent('{ctx.project}/sub') }} }}), "
              "await where('opencode:///api/location?location[directory]='), "
              "await where('opencode:///api/location', { headers: { 'x-opencode-directory': '  ' } })]")
    tree = where + f"return await where('opencode:///api/location?location[directory]={linked}')"
    query = where + f"return await where('opencode:///api/location?location[directory]={outside}')"
    both = where + (f"return await where('opencode:///api/location?location[directory]={outside}&location[directory]={second}', "
                    f"{{ headers: {{ 'x-opencode-directory': encodeURIComponent('{second}') }} }})")
    made = where + (f"return await where('opencode:///api/session', {{ method: 'POST', body: JSON.stringify({{ location: {{ directory: '{outside}' }} }}) }})")
    ctx.set_script([{"tools": [execute(code, f"call_{name}")]} for name, code in
                    [("inside", inside), ("tree", tree), ("query", query), ("both", both), ("made", made)]]
                   + [{"text": "Done."}])
    mark = len(ctx.server.events)
    ctx.prompt(sid, "look around", wait=False)
    seen = 0
    deadline = time.time() + 40
    replies = [{"decision": "once"}, {"decision": "reject", "message": "stay here"}, {"decision": "reject"},
               {"decision": "once"}, {"decision": "once"}]
    done = None
    asked = []
    while time.time() < deadline and done is None:
        for ev in ctx.server.events[mark:]:
            if ev.get("type") == "permission.asked" and ev["data"]["id"] not in asked:
                asked.append(ev["data"]["id"])
                ctx.rec(f"asked.{seen}", {k: ev["data"].get(k) for k in ("action", "resources", "save", "metadata")})
                ctx.call(f"reply.{seen}", "POST", f"/api/session/{sid}/permission/{ev['data']['id']}/reply",
                         replies[min(seen, len(replies) - 1)])
                seen += 1
            if ev.get("type") in ("session.idle", "session.execution.settled") or (
                    ev.get("type") == "session.status" and ev["data"].get("status") == "idle"):
                done = ev
        time.sleep(0.2)
    ctx.wait_idle(sid, start=mark)
    _outputs(ctx, sid, "calls")


@scenario("api270", hold_for_title=0)
def api270_plan(ctx):
    """`plan` denies `opencode_api`: every allowed route is refused without asking, a route outside the list keeps its
    own text; `GET /api/agent` shows the rule. `build` and `explore` have none."""
    boot(ctx)
    # A location's agents are there once its plugins ran.
    deadline = time.time() + 30
    while time.time() < deadline:
        agents = ctx.data("agents", "GET", "/api/agent", record=False)
        if any(agent.get("id") == "plan" for agent in agents or []):
            break
        time.sleep(0.2)
    ctx.rec("rules", {a.get("id"): [r for r in a.get("permissions") or [] if r.get("action") in
                                    ("opencode_api", "execute", "question", "edit")] for a in agents or []})
    _run(ctx, [TRY + """return [await attempt('opencode:///api/info'), await attempt('opencode:///api/session', { method: 'POST', body: '{}' }),
      await attempt('opencode:///api/credential'), await attempt('opencode:///nope')]"""], label="plan", agent="plan")
    _conversation(ctx, "llm")


# A request with a body, one without, and one that names a directory: the prompt's title and lines.
SHOWN = ["const r = await fetch('opencode:///api/session?order=asc', { method: 'post', body: JSON.stringify({ title: 'made' }) })\n"
         "return r.status",
         "const r = await fetch('opencode:///api/info')\nreturn r.status",
         "const r = await fetch('opencode:///api/vcs/status', { headers: { 'x-opencode-directory': '$PROJECT' } })\nreturn r.status"]


def _shown(ctx, tui, label, sent):
    """The prompt's rows that belong to the request, once they stand still (the rest of the screen may keep moving)."""
    deadline, rows = time.time() + 60, None
    while time.time() < deadline:
        time.sleep(0.4)
        last, rows = rows, grep(tui.lines(), "OpenCode API", "Request:", "Directory:", "Body:", "Allow once", "Permission required")
        if rows == last and any("Request:" in row and sent in row for row in rows):
            break
    ctx.rec(label, [row.rstrip("█ ") for row in rows])


def _prompts(ctx, args, mini=False):
    script = [{"tools": [execute(code, f"call_{i}")]} for i, code in enumerate(SHOWN)]
    sid = seed(ctx, "Prompts", [], config_extra={"permission": {"opencode_api": "ask"}})
    ctx.set_script([*script, {"text": "All sent."}])
    tui = Tui(ctx, [*args, "--session", sid], cols=170, rows=50)
    try:
        opened(ctx, tui)
        if not mini:
            slash_ready(tui)
        tui.type("send them")
        tui.send(ENTER)
        for i, sent in enumerate(["order=asc", "/api/info", "/api/vcs/status"]):
            _shown(ctx, tui, f"prompt.{i}", sent)
            tui.send(ENTER)
        ctx.rec("end", grep(tui.wait("All sent.", still=0), "All sent."))
    finally:
        tui.close()


@scenario("api270", hold_for_title=0, timeout=240)
def api270_tui_prompt(ctx):
    """The permission prompt in the TUI: its title, the request, the directory and the body."""
    _prompts(ctx, [])


@scenario("api270", hold_for_title=0, timeout=240)
def api270_mini_prompt(ctx):
    """The same prompt in Mini."""
    _prompts(ctx, ["mini"], mini=True)


@scenario("api270", hold_for_title=0)
def api270_automation(ctx):
    """An automation's script has no OpenCode API: the URL and the method are checked first, then it is unavailable."""
    boot(ctx, config_extra={"permission": {"*": "allow"}})
    sid = ctx.create_session()
    code = TRY + """return { state: [await attempt('opencode:///api/info'), await attempt('opencode:///nope'),
      await attempt('opencode:///api/credential'), await attempt('opencode:///api/info', { method: 'FOO' })] }"""
    _, made = ctx.call("create", "POST", "/api/experimental/automation", {
        "sessionID": sid, "name": "api", "trigger": {"type": "every", "every": "15 seconds"},
        "action": {"type": "code", "code": code}}, record=False)
    aid = made["data"]["id"]
    deadline, state = time.time() + 90, None
    while state is None and time.time() < deadline:
        time.sleep(0.5)
        state = (ctx.data("get", "GET", f"/api/experimental/automation/{aid}", record=False) or {}).get("state")
    ctx.rec("state", state)
    ctx.call("delete", "DELETE", f"/api/experimental/automation/{aid}")


@scenario("api270", hold_for_title=0)
def api270_skill(ctx):
    """The OpenCode skill: its text with the API section, its files read by the model (`skill://opencode/api.md` and
    every file it lists), and one that isn't there."""
    boot(ctx, config_extra={"permission": {"*": "allow"}})
    sid = ctx.create_session()
    skills = ctx.data("skills", "GET", "/api/skill", record=False)
    ctx.rec("skill", next((s for s in skills if s.get("id") == "opencode"), None))
    # The files the index names; each binary's own index, so a file one of them lacks shows.
    ctx.set_script([{"tools": [{"name": "read", "args": {"path": "skill://opencode/api.md"}, "id": "call_index"}]},
                    {"text": "Done."}])
    ctx.prompt(sid, "read the index", label="index.prompt")
    text = json.dumps(ctx.data("messages", "GET", f"/api/session/{sid}/message", record=False))
    files = re.findall(r"## (api/[a-z/]+\.md)", text)
    ctx.rec("files", files)
    _outputs(ctx, sid, "index")
    ctx.set_script([{"tools": [{"name": "read", "args": {"path": f"skill://opencode/{f}"}, "id": f"call_{f}"}
                               for f in files + ["api/nope.md", "SKILL.md", "api.ts"]]}, {"text": "Done."}])
    again = ctx.create_session("again.create")
    ctx.prompt(again, "read the files", label="files.prompt")
    _outputs(ctx, again, "read")
    for f in ["api.md", "api/session/index.md", "nope.md"]:
        ctx.call(f"file.{f}", "GET", f"/api/experimental/skill/opencode/file/{f}")
    ctx.set_script([{"tools": [{"name": "skill", "args": {"id": "opencode"}, "id": "call_skill"}]}, {"text": "Done."}])
    loaded = ctx.create_session("loaded.create")
    ctx.prompt(loaded, "load the skill", label="loaded.prompt")
    _outputs(ctx, loaded, "loaded")


@scenario("api270", hold_for_title=0)
def api270_skill_denied(ctx):
    """The API section and its files are left out where the config denies every `opencode_api` or every `execute`; a
    deny of some routes, or of an agent, leaves them in."""
    ctx.set_script([{"text": "Done."}])
    ctx.make_project()
    cases = {
        "api": {"opencode_api": "deny"}, "execute": {"execute": "deny"}, "all": {"*": "deny"},
        "some": {"opencode_api": {"POST *": "deny"}}, "reopened": {"opencode_api": {"*": "deny", "GET *": "allow"}},
        "ask": {"opencode_api": "ask"},
    }
    for name, permission in cases.items():
        os.makedirs(os.path.join(ctx.project, name, ".git"), exist_ok=True)
        with open(os.path.join(ctx.project, name, "opencode.json"), "w") as f:
            json.dump({"permission": permission}, f)
    os.makedirs(os.path.join(ctx.project, "agent", ".git"), exist_ok=True)
    with open(os.path.join(ctx.project, "agent", "opencode.json"), "w") as f:
        json.dump({"agents": {"build": {"permissions": [rule("opencode_api", "*", "deny")]}}}, f)
    ctx.start()
    ctx.booted()
    for name in [*cases, "agent"]:
        directory = os.path.join(ctx.project, name)
        ctx.server.request("GET", "/api/agent", headers={"x-opencode-directory": directory})
        time.sleep(1.5)
        _, _, body = ctx.server.request("GET", "/api/skill", headers={"x-opencode-directory": directory})
        skill = next((s for s in body.get("data") or [] if s.get("id") == "opencode"), None) or {}
        ctx.rec(f"{name}.api", "## [API]" in (skill.get("content") or ""))
        status, _, _ = ctx.server.request("GET", "/api/experimental/skill/opencode/file/api.md",
                                          headers={"x-opencode-directory": directory})
        ctx.rec(f"{name}.file", status)


@scenario("api270", hold_for_title=0)
def api270_flag_gone(ctx):
    """A config that still sets the removed `opencode_api` flag (on, off, or to something else) loads: the key is
    dropped, and the API is there whatever it says; so it is with `OPENCODE_FLAGS=-opencode_api`."""
    ctx.env_extra = {"OPENCODE_FLAGS": "-opencode_api"}
    boot(ctx, config_extra={"experimental": {"opencode_api": False, "portkey": True},
                            "permission": {"opencode_api": "allow"}})
    for name, value in [("on", True), ("text", "yes")]:
        os.makedirs(os.path.join(ctx.project, name, ".git"), exist_ok=True)
        with open(os.path.join(ctx.project, name, "opencode.json"), "w") as f:
            json.dump({"experimental": {"opencode_api": value, "portkey": False}}, f)
    _run(ctx, [TRY + "return await attempt('opencode:///api/info')"])
    for label, directory in [("root", ctx.project), *((n, os.path.join(ctx.project, n)) for n in ("on", "text"))]:
        _, _, body = ctx.server.request("GET", "/api/config", headers={"x-opencode-directory": directory})
        entries = body.get("data", body) if isinstance(body, dict) else body
        ctx.rec(f"{label}.experimental", [(e.get("info") or {}).get("experimental") for e in entries]
                if isinstance(entries, list) else entries)
        ctx.call(f"{label}.flags", "GET", "/api/experimental/flag", headers={"x-opencode-directory": directory})


@scenario("api270", hold_for_title=0, timeout=180)
def api270_gate(ctx):
    """The server's own gate is for scripts only: a client with the password calls routes outside the list, and the
    `auth_token` query is read as `URL.searchParams` reads it."""
    boot(ctx)
    ctx.booted()
    ctx.call("credential", "GET", "/api/credential")
    good = base64.b64encode(f"opencode:{PASSWORD}".encode()).decode()
    ctx.call("token", "GET", f"/api/info?auth_token={good}", auth=False)
    ctx.call("token.doubled", "GET", f"/api/info??auth_token={good}", auth=False)
    ctx.call("token.bad", "GET", "/api/info?auth_token=bad")
    ctx.call("token.doubled.bad", "GET", "/api/info??auth_token=bad")
