"""opencode 2.7.0's session runner (batch S4 of the 2.7.0 catch-up), against the 2.7.0 binary.

- A location reload no longer ends a turn that waits for a permission: the cancelled call fails with
  `tool.interrupted`, a "Continuing after reload" message follows and the turn goes on (#76358).
- A `tool-calls` finish without a tool call counts as an empty response, like an empty `stop`.
- The title is asked for once the primary model is resolved, so an unavailable model gets no title request; and its
  variant is chosen against the model's default variant when the session selected none.
- `Generate.text` and a session's generate send an output limit (#75506); OpenAI's own provider gets none.
- A location that closes announces its rejected permissions and cancelled forms without a location.
- The free usage limit of a workspace that has OpenCode Go has its own text.
- Where `experimental.job.updated` falls at the end of a shell or script job the turn waited for: the order each
  binary publishes in, by stream position, for one call, two at once, a failing command, a script, and a Git project.

No scenario turns on `machines`."""
import json
import os
import time

from parity.codemode230 import execute
from parity.cli264 import FREE_LIMIT_GO_ACTIVE
from parity.image import boot_global
from parity.media246 import MP4, WAV
from parity.registry import scenario

FULL = {"experimental": {"full_codemode": True}}
ASK = {"permissions": [{"action": "read", "resource": "*", "effect": "ask"},
                       {"action": "shell", "resource": "*", "effect": "ask"}]}


def _quiet(event):
    """Everything but text deltas, throttled progress, `session.created` (the binary's version) and the
    instructions' hashes."""
    kind = event.get("type", "")
    return not kind.endswith(".delta") and kind not in (
        "session.created", "session.instructions.updated", "session.tool.progress", "shell.created", "shell.exited")


def _messages(ctx, sid, label="messages"):
    ctx.call(label, "GET", f"/api/session/{sid}/message")


def _asked(ctx, start):
    return ctx.wait_for("permission.asked", start=start, timeout=60)


def _reply(ctx, ev, decision="once"):
    data = ev["data"]
    ctx.call("permission.reply", "POST", f"/api/session/{data['sessionID']}/permission/{data['id']}/reply",
             {"decision": decision})


def _reload(ctx):
    ctx.call("reload", "POST", "/api/location/reload")


def _reloaded_ask(ctx, tools, config):
    """A turn whose call waits for a permission while its location reloads; the model then asks again and is
    allowed."""
    ctx.set_script([{"tools": [tools("call_first")]}, {"tools": [tools("call_second")]}, {"text": "Done."}])
    ctx.make_project(files={"note.txt": "a note\n"}, config_extra=config)
    ctx.start()
    sid = ctx.create_session(title="Reload")
    start = len(ctx.server.events)
    ctx.prompt(sid, "run it", wait=False)
    first = _asked(ctx, start)
    ctx.rec("asked", first is not None)
    again = len(ctx.server.events)
    _reload(ctx)
    second = _asked(ctx, again)
    ctx.rec("asked.again", second is not None)
    if second:
        _reply(ctx, second)
    ctx.wait_idle(sid, start=start)
    _messages(ctx, sid)
    ctx.record_events(filt=lambda e: _quiet(e) and e.get("type", "").startswith(("session.", "permission.")))
    ctx.record_llm()


@scenario("runner270", hold_for_title=0, timeout=240)
def runner270_reload_asked_tool(ctx):
    """A direct read waits for its permission when the location reloads."""
    _reloaded_ask(ctx, lambda cid: {"name": "read", "args": {"path": "note.txt"}, "id": cid}, ASK)


@scenario("runner270", hold_for_title=0, timeout=240)
def runner270_reload_asked_shell(ctx):
    """A shell command waits for its permission when the location reloads."""
    _reloaded_ask(ctx, lambda cid: {"name": "shell", "args": {"command": "echo hi"}, "id": cid}, ASK)


@scenario("runner270", hold_for_title=0, timeout=240)
def runner270_reload_asked_script(ctx):
    """The same ask from inside an `execute` program, with `full_codemode`: the program's call is what fails."""
    _reloaded_ask(ctx, lambda cid: execute("return await tools.read({ path: \"note.txt\" })", cid), {**ASK, **FULL})


@scenario("runner270", hold_for_title=0, timeout=240)
def runner270_reload_question(ctx):
    """The question tool waits for its answer when the location reloads; the model asks again and the form is
    cancelled, which still ends the turn."""
    args = {"questions": [{"question": "Which?", "header": "Pick", "options": [
        {"label": "One", "description": "first"}, {"label": "Two", "description": "second"}]}]}
    ctx.set_script([{"tools": [{"name": "question", "args": args, "id": "call_first"}]},
                    {"tools": [{"name": "question", "args": args, "id": "call_second"}]}, {"text": "Done."}])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session(title="Question")
    start = len(ctx.server.events)
    ctx.prompt(sid, "ask me", wait=False)
    ctx.rec("asked", ctx.wait_for("form.created", start=start, timeout=60) is not None)
    again = len(ctx.server.events)
    _reload(ctx)
    second = ctx.wait_for("form.created", start=again, timeout=30)
    ctx.rec("asked.again", second is not None)
    if second:
        form = second["data"].get("form") or second["data"]
        ctx.call("form.cancel", "DELETE", f"/api/session/{sid}/form/{form['id']}")
    ctx.wait_idle(sid, start=start)
    _messages(ctx, sid)
    ctx.record_events(filt=lambda e: _quiet(e) and e.get("type", "").startswith(("session.", "form.")))
    ctx.record_llm()


@scenario("runner270", hold_for_title=0, timeout=240)
def runner270_reload_declined(ctx):
    """A declined permission still ends the turn: only the reload's cancel continues it."""
    ctx.set_script([{"tools": [{"name": "read", "args": {"path": "note.txt"}, "id": "call_first"}]}, {"text": "Next."}])
    ctx.make_project(files={"note.txt": "a note\n"}, config_extra=ASK)
    ctx.start()
    sid = ctx.create_session(title="Declined")
    start = len(ctx.server.events)
    ctx.prompt(sid, "run it", wait=False)
    asked = _asked(ctx, start)
    if asked:
        _reply(ctx, asked, "reject")
    ctx.wait_idle(sid, start=start)
    _messages(ctx, sid)
    ctx.prompt(sid, "go on")
    _messages(ctx, sid, "messages.next")
    ctx.record_llm()


@scenario("runner270", hold_for_title=0, timeout=240)
def runner270_reload_in_flight(ctx):
    """A reload while the model's answer is on its way: the answer's call runs on the location the step borrowed, and
    the turn goes on."""
    ctx.set_script([
        {"delay": 4, "tools": [{"name": "read", "args": {"path": "note.txt"}, "id": "call_first"}]},
        {"text": "Done."},
    ])
    ctx.make_project(files={"note.txt": "a note\n"})
    ctx.start()
    sid = ctx.create_session(title="In flight")
    start = len(ctx.server.events)
    ctx.prompt(sid, "read it", wait=False)
    deadline = time.time() + 30
    while time.time() < deadline and not ctx.mock.main_requests():
        time.sleep(0.05)
    _reload(ctx)
    ctx.wait_idle(sid, start=start)
    _messages(ctx, sid)
    ctx.record_llm()


@scenario("runner270", hold_for_title=0)
def runner270_empty_tool_calls(ctx):
    """Three answers in a row finish `tool_calls` with no call: two nudges, then the turn fails. A next turn whose
    first answer is empty and second isn't goes through."""
    empty = {"finish": "tool_calls"}
    ctx.set_script([empty, empty, empty, empty, {"text": "Here."}])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session(title="Empty")
    ctx.prompt(sid, "first")
    _messages(ctx, sid)
    ctx.prompt(sid, "second")
    _messages(ctx, sid, "messages.next")
    ctx.record_events(filt=_quiet)
    ctx.record_llm()


# The title is held for: one that commits while the step writes its events is dropped (`TitleChanged`), in both.
@scenario("runner270")
def runner270_title_after_model(ctx):
    """A prompt to an untitled session whose model isn't available fails without a title request; the same session on
    the working model is titled."""
    ctx.set_script([{"text": "Hello."}])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session(model={"providerID": "mock", "id": "gone"})
    ctx.prompt(sid, "hello")
    time.sleep(2)
    ctx.rec("requests.unavailable", [r["kind"] for r in ctx.mock.requests if r["kind"] in ("main", "title")])
    _messages(ctx, sid)
    ctx.call("model", "POST", f"/api/session/{sid}/model", {"model": {"providerID": "mock", "id": "m1"}})
    ctx.prompt(sid, "hello again")
    ctx.rec("requests", sorted(r["kind"] for r in ctx.mock.requests if r["kind"] in ("main", "title")))
    _messages(ctx, sid, "messages.next")
    _, session = ctx.call("session.get", "GET", f"/api/session/{sid}", record=False)
    ctx.rec("title", (session.get("data") or {}).get("title"))


@scenario("runner270", hold_for_title=0)
def runner270_title_request_order(ctx):
    """A new session's first step asks the provider before its title does; the answer is slow, so the title lands in
    the middle of the step."""
    ctx.set_script([{"text": "Hello.", "delay": 3}])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session()
    ctx.prompt(sid, "hello")
    ctx.rec("requests", [r["kind"] for r in ctx.mock.requests if r["kind"] in ("main", "title")])
    _messages(ctx, sid)
    ctx.record_events(filt=_quiet)


def _catalog(port):
    compatible = "@opencode/ai/providers/openai-compatible"

    def model(mid, default):
        reasoning = {"supported": True, "effort": ["low", "medium", "high"]}
        if default:
            reasoning["default"] = {"type": "effort", "value": default}
        return {"id": mid, "type": "chat", "name": mid, "release_date": "2026-01-01",
                "modalities": {"input": ["text"], "output": ["text"]},
                "capabilities": {"tools": {"supported": True}, "reasoning": reasoning},
                "limit": {"context": 128000, "output": 8192},
                "api": {"chat-completions": {"base_url": f"http://127.0.0.1:{port}/v1",
                                             "sdk": {"opencodeai": compatible}}}}

    return {"think": {"id": "think", "name": "Think", "env": ["THINK_KEY"], "models": {
        "high": model("high", "high"), "low": model("low", "low"), "plain": model("plain", None)}}}


@scenario("runner270", hold_for_title=0)
def runner270_title_variant(ctx):
    """The title's variant beside a session that selected none, for a model whose default variant is `high` (the title
    takes `low`), `low` (nothing is lower) and one without a default; then `high` selected by name, and `default`."""
    from parity.catalog264 import CATALOG_PATH as path
    from parity.catalog251 import _wait_models
    ctx.set_script([])
    ctx.make_project(config={"model": "think/high"})
    ctx.mock.routes[path] = (200, json.dumps(_catalog(ctx.mock.port)))
    ctx.env_extra.update({"THINK_KEY": "test", "OPENCODE_DISABLE_MODELS_FETCH": "0",
                          "OPENCODE_MODELS_URL": f"http://127.0.0.1:{ctx.mock.port}"})
    ctx.start()
    ctx.booted()
    ctx.rec("listed", _wait_models(ctx, lambda models: any(m.get("providerID") == "think" for m in models)))
    for model, variant in (("high", None), ("low", None), ("plain", None), ("plain", "high"), ("high", "default")):
        mark = len(ctx.mock.requests)
        sid = ctx.create_session(label=f"create.{model}.{variant}", model={
            "providerID": "think", "id": model, **({"variant": variant} if variant else {})})
        ctx.prompt(sid, "hello", label=f"prompt.{model}.{variant}")
        ctx.rec(f"sent.{model}.{variant}", sorted(
            [r["kind"], r["body"].get("model"), r["body"].get("reasoning_effort")]
            for r in ctx.mock.requests[mark:] if r["kind"] in ("main", "title")))


def _generate_config(ctx):
    url = f"http://127.0.0.1:{ctx.mock.port}/v1"
    return {"model": "mock/m1", "providers": {
        "mock": {"name": "Mock", "package": "@opencode/ai/providers/openai-compatible",
                 "settings": {"baseURL": url, "apiKey": "test"}, "models": {
                     "m1": {"name": "Small", "limit": {"context": 100000, "output": 4096}},
                     "wide": {"name": "Wide", "limit": {"context": 400000, "output": 128000}},
                     "tight": {"name": "Tight", "limit": {"context": 20000, "output": 20000}},
                     "unknown": {"name": "No limits"}}},
        "openai": {"package": "@opencode/ai/providers/openai-compatible", "settings": {"baseURL": url, "apiKey": "test"},
                   "models": {"own": {"name": "Own", "limit": {"context": 100000, "output": 4096}}}}}}


@scenario("runner270", hold_for_title=0)
def runner270_generate_limits(ctx):
    """`POST /api/experimental/generate/text` and a session's generate: the output limit each request carries for a
    model with a small output, a wide one, one whose window the prompt narrows, one without limits, and a model of the
    `openai` provider."""
    boot_global(ctx, _generate_config(ctx))
    prompts = {"short": "Say hi.", "long": "word " * 9000}
    models = [("mock", "m1"), ("mock", "wide"), ("mock", "tight"), ("mock", "unknown"), ("openai", "own")]
    for provider, model in models:
        for name, prompt in prompts.items():
            mark = len(ctx.mock.requests)
            ctx.call(f"text.{model}.{name}", "POST", "/api/experimental/generate/text",
                     {"prompt": prompt, "model": {"providerID": provider, "id": model}})
            ctx.rec(f"text.{model}.{name}.sent", [
                {k: v for k, v in r["body"].items() if k not in ("messages", "tools")} for r in ctx.mock.requests[mark:]])
    for provider, model in models:
        sid = ctx.create_session(label=f"create.{model}", title="Generate", model={"providerID": provider, "id": model})
        mark = len(ctx.mock.requests)
        ctx.call(f"session.{model}", "POST", f"/api/session/{sid}/generate", {"prompt": "Summarize."})
        sent = [r["body"] for r in ctx.mock.requests[mark:]]
        # The window's room follows the estimate of the system prompt and tools, which name each binary's folders.
        field = "max_completion_tokens"
        ctx.rec(f"session.{model}.sent", [
            {**{k: v for k, v in b.items() if k not in ("messages", "tools", field)},
             field: b.get(field) if model != "tight" else type(b.get(field)).__name__} for b in sent])


@scenario("runner270", hold_for_title=0)
def runner270_go_active_text(ctx):
    """The free limit of a workspace that has OpenCode Go."""
    ctx.set_script([{"status": 429, "body": FREE_LIMIT_GO_ACTIVE}])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session(title="Go")
    ctx.prompt(sid, "hello")
    _messages(ctx, sid)


@scenario("runner270", hold_for_title=0)
def runner270_media_api_text(ctx):
    """Audio and video for a model that takes both, served through chat completions, which carries neither: what the
    model is told of the files it read."""
    ctx.set_script([{"tools": [{"name": "read", "args": {"path": "clip.wav"}, "id": "call_wav"}]},
                    {"tools": [{"name": "read", "args": {"path": "clip.mp4"}, "id": "call_mp4"}]}, {"text": "Done."}])
    ctx.make_project(config_extra={"providers": {"mock": {
        "name": "Mock", "package": "@opencode/ai/providers/openai-compatible",
        "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1", "apiKey": "test"},
        "models": {"m1": {"name": "Mock One", "limit": {"context": 100000, "output": 4096},
                          "capabilities": {"input": ["text", "image", "pdf", "audio", "video"]}}}}}})
    for name, data in (("clip.wav", WAV), ("clip.mp4", MP4)):
        with open(os.path.join(ctx.project, name), "wb") as f:
            f.write(data)
    ctx.start()
    sid = ctx.create_session(title="Media")
    ctx.prompt(sid, "listen and watch")
    ctx.record_llm()


ORDER = ("session.tool.called", "session.tool.success", "session.tool.failed", "session.step.ended",
         "session.step.started", "session.usage.updated", "experimental.job.updated", "session.execution.succeeded")


def _order(ctx, sid):
    """The stream's order of the events around a job's end, without what differs by run."""
    out = []
    for e in ctx.events():
        kind, data = e.get("type"), e.get("data") or {}
        if kind not in ORDER:
            continue
        entry = [kind]
        if kind == "experimental.job.updated":
            job = data.get("job") or data.get("info") or data
            entry += [job.get("type") or job.get("kind"), job.get("status")]
        elif kind.startswith("session.tool."):
            entry.append(data.get("callID") or data.get("id"))
        out.append(" ".join(str(v) for v in entry))
    ctx.rec("order", out)


def _job_order(ctx, script, config=None, git_repo=False):
    ctx.set_script([*script, {"text": "Done."}])
    ctx.make_project(files={"note.txt": "a note\n"}, config_extra=config, git_repo=git_repo)
    ctx.start()
    sid = ctx.create_session(title="Order")
    ctx.prompt(sid, "run it")
    _order(ctx, sid)


def _shell(command, cid):
    return {"name": "shell", "args": {"command": command}, "id": cid}


@scenario("runner270", hold_for_title=0)
def runner270_job_order_shell(ctx):
    """One command, then one that fails, each alone in its step."""
    _job_order(ctx, [{"tools": [_shell("sleep 0.5; echo hi", "call_one")]}, {"tools": [_shell("sleep 0.5; exit 3", "call_two")]}])


@scenario("runner270", hold_for_title=0)
def runner270_job_order_parallel(ctx):
    """Two commands at once, one well after the other: the first's end is announced while the step still waits."""
    _job_order(ctx, [{"tools": [_shell("sleep 0.5; echo one", "call_one"), _shell("sleep 2; echo two", "call_two")]}])


@scenario("runner270", hold_for_title=0)
def runner270_job_order_git(ctx):
    """One command in a Git project, whose step takes a snapshot when it ends."""
    _job_order(ctx, [{"tools": [_shell("sleep 0.5; echo hi", "call_one")]}, {"tools": [_shell("sleep 0.5; echo hi > made.txt", "call_two")]}], git_repo=True)


@scenario("runner270", hold_for_title=0)
def runner270_job_order_streaming(ctx):
    """A command that ends while the model's answer is still arriving (Responses, whose call is complete before the
    answer is)."""
    events = ctx.mock.responses_events({"tools": [_shell("echo early", "call_one")]}, "main", "m1")
    at = next(i for i, e in enumerate(events) if e["type"] == "response.output_item.done")
    _job_order(ctx, [{"raw": [*events[:at + 1], 3, *events[at + 1:]]}], {"providers": {"mock": {
        "name": "Mock", "package": "@opencode/ai/providers/openai-compatible/responses",
        "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1", "apiKey": "test"},
        "models": {"m1": {"name": "Mock One", "limit": {"context": 100000, "output": 4096}}}}}})


@scenario("runner270", hold_for_title=0)
def runner270_job_order_full_direct(ctx):
    """With `full_codemode` and `execute` denied, so the shell is a direct tool: the job's end comes before the call's
    result."""
    _job_order(ctx, [{"tools": [_shell("echo hi", "call_one")]}, {"tools": [_shell("sleep 0.5; echo hi", "call_two")]}],
               {**FULL, "permissions": [{"action": "execute", "resource": "*", "effect": "deny"}]})


@scenario("runner270", hold_for_title=0)
def runner270_job_order_script(ctx):
    """With `full_codemode`: a program without a command, and one that runs a command."""
    _job_order(ctx, [
        {"tools": [execute("return await tools.read({ path: \"note.txt\" })", "call_read")]},
        {"tools": [execute("return (await tools.shell({ command: \"sleep 0.5; echo hi\" })).output", "call_shell")]},
    ], FULL)
