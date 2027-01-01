"""opencode 2.7.0's tool lists updated in place (batch S24 of the 2.7.0 catch-up, opt-in `tool_updates`), against the
2.7.0 binary. A model's `compatibility.supportsToolUpdates` says which changes (`add`, `remove`, `replace`) its API
takes partway through a conversation. With the flag on, a session's first tool list stays at the head of every request
and later changes go out where they happened: `tool_addition` / `tool_removal` system messages on Anthropic Messages,
`additional_tools` input items on OpenAI Responses, `removed_tools` / `added_tools` of a `system_input` step on Google
Interactions. With it off, or without the list, a request carries its current tools at the top level.

The tools change by switching between agents: `build` has them all, `lean` may not `grep` or `glob`, `solo` has only
the `read` tool, `short` may start no subagent but one, which rewrites the subagent tool's description (a redefinition).

Every scenario runs with the flag on and off. What is compared: each request's tools, its changes in place and the
conversation around them, the beta header, and the `tool_state` and `tool_blob` rows after every step. A tool stands
as its name, and a definition that isn't the session's first of that name as `name#2`, `name#3`: other batches of the
catch-up still port descriptions and schemas. The definition of `question` is compared whole, with its stored hash.

The mock is every provider; no scenario turns on `all` or `machines`."""
import glob
import hashlib
import json
import os
import sqlite3

from parity.ai251 import _model
from parity.registry import scenario

ALL = ["add", "remove", "replace"]
AGENTS = {
    "lean": {"mode": "primary", "system": "You are lean.", "permissions": [
        {"action": "grep", "resource": "*", "effect": "deny"}, {"action": "glob", "resource": "*", "effect": "deny"}]},
    "solo": {"mode": "primary", "system": "You are solo.", "permissions": [
        {"action": "*", "resource": "*", "effect": "deny"}, {"action": "read", "resource": "*", "effect": "allow"}]},
    "short": {"mode": "primary", "system": "You are short.", "permissions": [
        {"action": "subagent", "resource": "general", "effect": "deny"}]},
}


def _config(ctx, updates, flag, experimental=None, **extra):
    """Three providers, each with a model whose config names the changes it takes, and a second Anthropic model."""
    compatibility = {} if updates is None else {"compatibility": {"supportsToolUpdates": updates}}
    base = f"http://127.0.0.1:{ctx.mock.port}/v1"

    def provider(package, models, **settings):
        return {"name": package, "package": f"@opencode/ai/providers/{package}", "models": models,
                "settings": {"baseURL": base, "apiKey": "test", **settings}}

    system = {"compatibility": {**compatibility.get("compatibility", {}), "supportsSystemUpdates": True}}
    return {
        "experimental": {**({"tool_updates": True} if flag else {}), **(experimental or {})},
        "agents": AGENTS,
        "permissions": [{"action": "*", "resource": "*", "effect": "allow"}],
        "providers": {
            "anth": provider("anthropic", {"claude-opus-5": _model(**compatibility), "claude-opus-5-5": _model(**compatibility)}),
            "oai": provider("openai/responses", {"gpt-6-astra": _model(**compatibility)}),
            "goog": provider("google/interactions", {"gemini-4-neon": _model(**system)}),
        },
        **extra,
    }


def _start(ctx, model, flag, script, updates=ALL, **config):
    ctx.set_script(script)
    ctx.make_project(config_extra={"model": model, **_config(ctx, updates, flag, **config)}, files={"notes.txt": "one\n"})
    ctx.start()
    return ctx.create_session(title="Fixed")


class _Names:
    """Names for definitions: a tool's name, with a number once another definition of that name was seen."""
    def __init__(self):
        self.seen = {}

    def __call__(self, name, definition):
        known = self.seen.setdefault(name, [])
        key = json.dumps(definition, sort_keys=True)
        if key not in known:
            known.append(key)
        at = known.index(key) + 1
        return name if at == 1 else f"{name}#{at}"


def _shrink(value, names):
    """`value` with every tool definition as its name."""
    if isinstance(value, list):
        return [_shrink(v, names) for v in value]
    if not isinstance(value, dict):
        return value
    if isinstance(value.get("name"), str) and ("input_schema" in value or "parameters" in value or "format" in value):
        return names(value["name"], {k: v for k, v in value.items() if k != "cache_control"})
    return {k: _shrink(v, names) for k, v in value.items() if k != "cache_control"}


def _requests(ctx, label="requests", sessions=None):
    """Each request: its top-level tools, its conversation (the leading system prompt left out), whether the Code Mode
    line is in the prompt, and the in-place beta."""
    names, out = _Names(), []
    for r in ctx.mock.main_requests():
        body, headers = r["body"], {k.lower(): v for k, v in r["headers"].items()}
        if not isinstance(body, dict):
            out.append(body)
            continue
        entry = {k: _shrink(body[k], names) for k in ("tools", "tool_choice") if k in body}
        items = _shrink(body.get("messages", body.get("input", [])), names)
        # OpenAI's system prompt is a developer message with the prompt texts.
        entry["conversation"] = ["<prompt>" if isinstance(m, dict) and m.get("role") in ("developer", "system")
                                 and "tool_addition" not in json.dumps(m) and len(json.dumps(m)) > 2000 else _summary(m) for m in items]
        entry["codemode line"] = "Batch everything a decision needs into one script" in json.dumps(
            body.get("system", body.get("system_instruction", body.get("input"))))
        entry["inline-tools"] = "inline-tools-2026-09-15" in headers.get("anthropic-beta", "")
        entry["session"] = headers.get("x-opencode-session-id") if sessions is None else sessions.get(headers.get("x-opencode-session-id"))
        out.append(entry)
    ctx.rec(label, out)


# Full Code Mode's own batch (S25) ports this line of the instruction update.
FILE_LINE = "\\n\\nfile(path) is no longer available in Code Mode scripts."


def _summary(message):
    text = json.dumps(message)
    if FILE_LINE in text:
        return json.loads(text.replace(FILE_LINE, ""))
    return "<compaction prompt>" if "You MUST summarize the conversation above" in text else message


def _database(ctx):
    for db in sorted(glob.glob(os.path.join(ctx.state, "data", "opencode", "opencode*.db"))):
        con = sqlite3.connect(db, timeout=10)
        if con.execute("SELECT 1 FROM sqlite_master WHERE name = 'tool_state'").fetchone():
            return con
        con.close()
    return None


def _state(ctx, label, sessions, blobs_too=False):
    """The `tool_state` rows of `sessions` ({id: name}), hashes as the names of the definitions stored for them; and with
    `blobs_too` how the definitions are stored."""
    con = _database(ctx)
    if con is None:
        ctx.rec(f"state.{label}", "no table")
        return
    try:
        blobs = dict(con.execute("SELECT hash, value FROM tool_blob ORDER BY rowid").fetchall())
        rows = con.execute("SELECT session_id, model, epoch_start, baseline, changes FROM tool_state").fetchall()
    finally:
        con.close()
    names = _Names()
    for value in blobs.values():
        definition = json.loads(value)
        names(definition.get("name", "?"), definition)

    def entry(pair):
        name, digest = pair
        value = blobs.get(digest)
        return f"{name}: missing" if value is None else names(name, json.loads(value))

    out = {}
    for session, model, epoch, baseline, changes in rows:
        out[sessions.get(session, session)] = {
            "model": model, "epoch_start": epoch, "baseline": [entry(p) for p in json.loads(baseline)],
            "changes": [{"after": c["after"], "add": [entry(p) for p in c["add"]], "remove": c["remove"]}
                        for c in json.loads(changes)]}
    ctx.rec(f"state.{label}", out)
    if not blobs_too:
        return
    ctx.rec("blobs", {
        "hashed": all(hashlib.sha256(value.encode()).hexdigest() == digest for digest, value in blobs.items()),
        "canonical": all(value == json.dumps(json.loads(value), sort_keys=True, separators=(",", ":"), ensure_ascii=False)
                         for value in blobs.values()),
        "keys": {names(d["name"], d): sorted(d) for d in map(json.loads, blobs.values())},
        "question": sorted([digest, value] for digest, value in blobs.items() if json.loads(value).get("name") == "question"),
    })


def _agent(ctx, sid, agent):
    ctx.call(f"agent.{agent}", "POST", f"/api/session/{sid}/agent", {"agent": agent})


def _google(match, text):
    """An Interactions reply."""
    return {"match": match, "raw": [
        {"event_type": "step.start", "index": 0, "step": {"type": "model_output", "content": []}},
        {"event_type": "step.delta", "index": 0, "delta": {"type": "text", "text": text}},
        {"event_type": "step.stop", "index": 0},
        {"event_type": "interaction.completed", "interaction": {"id": "int_1", "status": "completed"}}]}


STEPS = [("build", "p-one"), ("lean", "p-two"), ("build", "p-three"), ("short", "p-four"), ("solo", "p-five"),
         ("solo", "p-six")]


def _walk(ctx, sid, steps=STEPS):
    """One prompt per agent, switching before it, with the rows after each."""
    agent = "build"
    for name, prompt in steps:
        if name != agent:
            _agent(ctx, sid, name)
            agent = name
        ctx.prompt(sid, prompt, label=f"prompt.{prompt}")
        _state(ctx, prompt, {sid: "main"}, blobs_too=prompt == "p-six")


def _changes(ctx, model, flag, google=False, updates=ALL, tool=True):
    """Tools removed, added again, redefined and removed for good over six turns, the second of them with a call."""
    reply = _google if google else (lambda match, text: {"match": match, "text": text})
    script = [reply(prompt, f"re {prompt}") for _, prompt in STEPS]
    if tool and not google:
        script.insert(1, {"match": "p-two", "tools": [{"name": "read", "args": {"path": "$PROJECT/notes.txt"}, "id": "call_read"}]})
    sid = _start(ctx, model, flag, script, updates=updates)
    _walk(ctx, sid)
    _requests(ctx)


def _lifecycle(ctx, flag):
    """What resets or trims the record: a fork of the whole history and one that ends before a change, a revert that
    takes a change back, a variantless model switch and the way back, and a compaction; each followed by a prompt."""
    words = ["p-one", "p-two", "p-three", "f-whole", "f-part", "r-after", "m-other", "m-back", "c-after"]
    script = [{"match": w, "text": f"re {w}"} for w in words]
    script.insert(8, {"match": "You MUST summarize the conversation above", "text": "## Objective\n- Answer"})
    sid = _start(ctx, "anth/claude-opus-5", flag, script)
    _walk(ctx, sid, STEPS[:3])
    names = {sid: "main"}
    page = ctx.data("messages", "GET", f"/api/session/{sid}/message?order=asc", record=False)
    items = page.get("items", page) if isinstance(page, dict) else page
    prompts = {m.get("text"): m.get("id") for m in items or [] if m.get("type") == "user"}

    for label, body, prompt in [("whole", {}, "f-whole"), ("part", {"before": prompts.get("p-two")}, "f-part")]:
        fork = ctx.data(f"fork.{label}", "POST", f"/api/session/{sid}/fork", body)
        fork = fork.get("id") if isinstance(fork, dict) else None
        names[fork] = label
        _state(ctx, f"fork.{label}", names)
        ctx.prompt(fork, prompt, label=f"prompt.{prompt}")
        _state(ctx, f"fork.{label}.prompted", names)

    ctx.call("revert.stage", "POST", f"/api/session/{sid}/revert/stage", {"messageID": prompts.get("p-three"), "files": False})
    _state(ctx, "revert.staged", names)
    ctx.call("revert.commit", "POST", f"/api/session/{sid}/revert/commit", {})
    _state(ctx, "revert.committed", names)
    ctx.prompt(sid, "r-after", label="prompt.r-after")
    _state(ctx, "revert.prompted", names)

    for model, prompt in [("claude-opus-5-5", "m-other"), ("claude-opus-5", "m-back")]:
        ctx.call(f"model.{model}", "POST", f"/api/session/{sid}/model", {"model": {"providerID": "anth", "id": model}})
        _state(ctx, f"{prompt}.switched", names)
        ctx.prompt(sid, prompt, label=f"prompt.{prompt}")
        _state(ctx, prompt, names)

    _agent(ctx, sid, "lean")
    mark = len(ctx.server.events)
    ctx.call("compact", "POST", f"/api/session/{sid}/compact", {})
    ctx.wait_idle(sid, start=mark)
    _state(ctx, "compacted", names)
    ctx.prompt(sid, "c-after", label="prompt.c-after")
    _state(ctx, "c-after", names)
    _requests(ctx, sessions=names)


def _side(ctx, flag):
    """A `/btw` side thread: with the flag on its requests repeat the main session's tools and add `handoff` after the
    copied history; off, `handoff` follows the main session's tools. The tool runs either way."""
    sid = _start(ctx, "anth/claude-opus-5", flag, [
        {"match": "First question", "text": "First answer"},
        {"match": "Main follow-up", "text": "Still here."},
        {"match": "<handoff>", "text": "Taking the other approach."},
        {"match": "<side-thread>", "tools": [{"name": "handoff", "args": {"message": "Use the other approach"}, "id": "call_handoff"}]},
        {"match": "<side-thread>", "text": "Passed on"},
        {"match": "<side-thread>", "text": "Again"},
    ], permissions=[{"action": "*", "resource": "*", "effect": "allow"}, {"action": "handoff", "resource": "*", "effect": "allow"}])
    ctx.prompt(sid, "First question")
    mark = len(ctx.server.events)
    status, body = ctx.call("side.create", "POST", f"/api/experimental/session/{sid}/side", {"question": "Why that approach?"})
    thread = (body.get("data") or {}).get("id") if status == 200 and isinstance(body, dict) else None
    ctx.wait_idle(thread, start=mark)
    ctx.wait_idle(sid, start=mark)
    names = {sid: "main", thread: "thread"}
    _state(ctx, "thread", names)
    ctx.prompt(thread, "And then?", label="prompt.thread")
    _state(ctx, "thread.prompted", names, blobs_too=True)
    requests = ctx.mock.main_requests()
    by = {name: [r for r in requests if {k.lower(): v for k, v in r["headers"].items()}.get("x-opencode-session-id") == session]
          for session, name in names.items()}
    _, page = ctx.call("thread.messages", "GET", f"/api/session/{thread}/message?order=asc", record=False)
    states = [p.get("state", {}).get("status") for m in (page.get("data") or []) if m.get("type") == "assistant"
              for p in m.get("content") or [] if p.get("type") == "tool"]
    ctx.rec("handoff", states)
    # The main session's and the thread's requests, each in order: the two run at once.
    keep = ctx.mock.main_requests
    for name, own in by.items():
        ctx.mock.main_requests = lambda own=own: own
        _requests(ctx, f"requests.{name}", names)
    ctx.mock.main_requests = keep


def _codemode(ctx, flag):
    """Full Code Mode: the system prompt's Code Mode line follows the recorded first list, so an agent without
    `execute` doesn't change the prompt's line with the flag on."""
    words = ["p-one", "p-two", "p-three"]
    agents = {**AGENTS, "plain": {"mode": "primary", "permissions": [{"action": "execute", "resource": "*", "effect": "deny"}]}}
    sid = _start(ctx, "anth/claude-opus-5", flag, [{"match": w, "text": f"re {w}"} for w in words],
                 experimental={"full_codemode": True}, agents=agents)
    _walk(ctx, sid, [("build", "p-one"), ("plain", "p-two"), ("build", "p-three")])
    _requests(ctx)


def _register(name, run):
    for suffix, flag in (("", False), ("_flag", True)):
        def fn(ctx, flag=flag):
            run(ctx, flag)
        fn.__name__ = f"toolupd270_{name}{suffix}"
        fn.__doc__ = f"{(run.__doc__ or name).strip().splitlines()[0]} (`tool_updates` {'on' if flag else 'off'})"
        scenario("toolupd270", hold_for_title=0, timeout=300)(fn)


def _wire(model, **options):
    def run(ctx, flag):
        _changes(ctx, model, flag, **options)
    run.__doc__ = f"Tools removed, added again and redefined on {model}"
    return run


_register("anthropic", _wire("anth/claude-opus-5"))
_register("responses", _wire("oai/gpt-6-astra"))
_register("interactions", _wire("goog/gemini-4-neon", google=True))
_register("partial", _wire("anth/claude-opus-5", updates=["add", "replace"]))
_register("unlisted", _wire("anth/claude-opus-5", updates=[]))
_register("lifecycle", _lifecycle)
_register("side", _side)
_register("codemode", _codemode)
