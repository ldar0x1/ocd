"""opencode 2.7.0's compaction changes, against the 2.7.0 binary.

- `compaction_jobs` graduated (#75467): every checkpoint stores the session's subagents and running background jobs,
  and the compaction prompt always uses the wording the flag used to select. A config or an `OPENCODE_FLAGS` that
  still names the flag changes nothing.
- A user's interrupt stops a background summary still being written, also when the session is idle (#76460); a
  finished one is kept for the next compaction.
- A `compaction.buffer` under the minimum reserve no longer becomes the summary request's output limit.
- Closing checkpoint tags inside a summary, the recent context and the list entries are escaped when the checkpoint
  is sent to the model.

The mock reports large prompt token counts so a short conversation crosses the limits: a 100k window compacts at 84k,
and with a first step measured at 30k a background summary starts at 57k (see `background.py`). A `hang` turn never
answers; the mock notes when its client gives the request up."""
import json
import os
import time

from parity.registry import scenario

SUMMARY = "You MUST summarize the conversation above"
UPDATE = "Update the existing checkpoint"
TEXT = "## Objective\n- Answer the questions"


def step(match, text, prompt_tokens, **extra):
    return {"match": match, "text": text, "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": 5}, **extra}


def _bodies(ctx):
    return [r["body"] for r in ctx.mock.main_requests() if isinstance(r.get("body"), dict)]


def _is_summary(body):
    text = json.dumps(body)
    return SUMMARY in text or UPDATE in text


def _wait(done, timeout=30):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if done():
            return True
        time.sleep(0.1)
    return False


def _conversation(body):
    return [m for m in body.get("messages", []) if m.get("role") != "system"]


def _events(event):
    """The events compaction decides. Left out: text deltas, `session.created` (it carries the binary's version) and
    the instructions' hashes, whose 2.7.0 prompt texts other batches of the catch-up port."""
    kind = event.get("type", "")
    return not kind.endswith(".delta") and kind not in ("session.created", "session.instructions.updated")


def _record(ctx, sid):
    """The stored messages, the events, and what the provider was asked: the turns' requests in order, then the
    summary requests in order (a background summary is sent beside a turn's request, so the two kinds are listed
    apart), and each hung request with whether its client gave it up."""
    ctx.call("messages", "GET", f"/api/session/{sid}/message")
    ctx.record_events(filt=_events)
    bodies = _bodies(ctx)
    ctx.rec("llm.turns", [_conversation(b) for b in bodies if not _is_summary(b)])
    ctx.rec("llm.summaries", [_conversation(b) for b in bodies if _is_summary(b)])
    ctx.rec("llm.hung", sorted(ctx.mock.hung, key=lambda h: h.get("match") or ""))


def _summaries(ctx):
    return sum(1 for b in _bodies(ctx) if _is_summary(b))


@scenario("compaction270", hold_for_title=0, timeout=240)
def compaction270_interrupt_idle(ctx):
    """An interrupt of an idle session stops the background summary the last turn left being written: the provider
    sees that request given up, no compaction event follows, and the next turn starts a summary of its own, which the
    compaction that comes due then swaps in."""
    ctx.set_script([
        step("first question", "First answer.", 30_000),
        step("second question", "Second answer.", 72_000),
        {"match": SUMMARY, "hang": True},
        {"match": SUMMARY, "text": TEXT, "usage": {"prompt_tokens": 70_000, "completion_tokens": 12}},
        # Answered after the summary beside it, so that summary's usage is recorded before the step's events.
        step("third question", "Third answer.", 90_000, delay=4),
        step("fourth question", "Fourth answer.", 20_000),
    ])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session(title="Interrupt while idle")
    ctx.prompt(sid, "first question")
    ctx.prompt(sid, "second question")
    ctx.rec("summary.started", _wait(lambda: _summaries(ctx) == 1))
    ctx.call("interrupt", "POST", f"/api/session/{sid}/interrupt")
    ctx.rec("summary.given-up", _wait(lambda: len(ctx.mock.hung) == 1))
    time.sleep(1)
    ctx.prompt(sid, "third question")
    ctx.prompt(sid, "fourth question")
    _record(ctx, sid)


@scenario("compaction270", hold_for_title=0, timeout=240)
def compaction270_interrupt_running(ctx):
    """An interrupt of a running turn stops both the turn's request and the background summary the turn before it
    started; the next turn starts a new summary and the compaction after it swaps that one in."""
    ctx.set_script([
        step("first question", "First answer.", 30_000),
        step("second question", "Second answer.", 72_000),
        {"match": SUMMARY, "hang": True},
        {"match": "third question", "hang": True},
        {"match": SUMMARY, "text": TEXT, "usage": {"prompt_tokens": 70_000, "completion_tokens": 12}},
        step("fourth question", "Fourth answer.", 90_000, delay=4),
        step("fifth question", "Fifth answer.", 20_000),
    ])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session(title="Interrupt while running")
    ctx.prompt(sid, "first question")
    ctx.prompt(sid, "second question")
    ctx.rec("summary.started", _wait(lambda: _summaries(ctx) == 1))
    mark = len(ctx.server.events)
    ctx.prompt(sid, "third question", wait=False)
    ctx.rec("turn.started", _wait(lambda: any("third question" in json.dumps(b) for b in _bodies(ctx))))
    time.sleep(0.5)
    ctx.call("interrupt", "POST", f"/api/session/{sid}/interrupt")
    ctx.wait_idle(sid, start=mark)
    ctx.rec("requests.given-up", _wait(lambda: len(ctx.mock.hung) == 2))
    ctx.prompt(sid, "fourth question")
    ctx.prompt(sid, "fifth question")
    _record(ctx, sid)


@scenario("compaction270", hold_for_title=0, timeout=240)
def compaction270_interrupt_keeps_finished(ctx):
    """An interrupt of an idle session keeps a background summary that has finished: the compaction that comes due
    two turns later swaps it in without asking the provider again."""
    ctx.set_script([
        step("first question", "First answer.", 30_000),
        step("second question", "Second answer.", 72_000),
        {"match": SUMMARY, "text": TEXT, "usage": {"prompt_tokens": 70_000, "completion_tokens": 12}},
        step("third question", "Third answer.", 90_000),
        step("fourth question", "Fourth answer.", 20_000),
    ])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session(title="Interrupt after the summary")
    ctx.prompt(sid, "first question")
    ctx.prompt(sid, "second question")
    ctx.rec("summary.started", _wait(lambda: _summaries(ctx) == 1))
    time.sleep(2)
    ctx.call("interrupt", "POST", f"/api/session/{sid}/interrupt")
    time.sleep(1)
    ctx.prompt(sid, "third question")
    ctx.prompt(sid, "fourth question")
    _record(ctx, sid)


def _limits(body):
    return {k: body.get(k) for k in ("max_tokens", "max_completion_tokens") if k in body}


@scenario("compaction270", hold_for_title=0, timeout=180)
def compaction270_small_buffer(ctx):
    """A `compaction.buffer` under the 16k minimum reserve does not become the summary request's output limit: on a
    200k window with 32k of output, buffers of 2000 tokens and of 5% both leave the summary 16000, and the default
    buffer 30000."""
    ctx.set_script([
        {"match": SUMMARY, "text": TEXT},
        {"match": SUMMARY, "text": TEXT},
        {"match": SUMMARY, "text": TEXT},
        {"text": "Short answer."},
        {"text": "Short answer."},
        {"text": "Short answer."},
    ])
    providers = {"mock": {
        "name": "Mock", "package": "@opencode/ai/providers/openai-compatible",
        "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1", "apiKey": "test"},
        "models": {"m1": {"name": "Mock One", "limit": {"context": 200_000, "output": 32_000}}}}}
    # A directory's config is merged over its parents', so the root keeps the default and each buffer gets a
    # directory of its own.
    ctx.make_project(config_extra={"providers": providers})
    dirs = {"default": ctx.project}
    for name, buffer in (("tokens", 2000), ("percent", "5%")):
        path = os.path.join(ctx.project, name)
        os.makedirs(path)
        with open(os.path.join(path, "opencode.json"), "w") as f:
            json.dump({"compaction": {"buffer": buffer}}, f)
        dirs[name] = path
    ctx.start()
    for name, directory in dirs.items():
        headers = {"x-opencode-directory": directory}
        _, created = ctx.call(f"session.create.{name}", "POST", "/api/session",
                              {"location": {"directory": directory}, "title": name}, record=False, headers=headers)
        sid = (created.get("data") or created)["id"]
        if name == "default":
            ctx.booted()
        else:
            ctx.settle(f"/api/agent?directory={directory}")
        mark = len(ctx.server.events)
        ctx.call(f"prompt.{name}", "POST", f"/api/session/{sid}/prompt", {"text": "Short conversation"}, headers=headers)
        ctx.wait_idle(sid, start=mark)
        before = _summaries(ctx)
        mark = len(ctx.server.events)
        ctx.call(f"compact.{name}", "POST", f"/api/session/{sid}/compact", {}, headers=headers)
        ctx.wait_idle(sid, start=mark)
        requests = [b for b in _bodies(ctx) if _is_summary(b)][before:]
        ctx.rec(f"summary.limits.{name}", [_limits(b) for b in requests])


def _checkpoints(ctx, sid):
    _, data = ctx.call("messages", "GET", f"/api/session/{sid}/message", record=False)
    messages = (data or {}).get("data", []) if isinstance(data, dict) else []
    return [m for m in messages if m.get("type") == "compaction"]


def _compact(ctx, sid, label):
    mark = len(ctx.server.events)
    ctx.call(label, "POST", f"/api/session/{sid}/compact", {})
    ctx.wait_idle(sid, start=mark)


@scenario("compaction270", hold_for_title=0, timeout=240)
def compaction270_graduated_flag(ctx):
    """`compaction_jobs` is no flag any more: with `experimental.compaction_jobs: false` in the config and
    `-compaction_jobs` in `OPENCODE_FLAGS`, a manual compaction while a background command runs still stores the
    `background` list, the prompt says "this session's ID", the update prompt names the five wrapper tags, the next
    request renders `<background-work>`, and the config route reports no such key."""
    ctx.set_script([
        {"match": "start the job", "tools": [{"name": "shell", "id": "call_nap", "args": {
            "command": "sleep 300", "description": "Nap", "background": True}}]},
        {"match": SUMMARY, "text": "## Objective\n- Nap"},
        {"match": UPDATE, "text": "## Objective\n- Nap more"},
        {"match": "keep going", "text": "Continuing."},
        {"match": "once more", "text": "Done."},
        {"text": "Started."},
    ])
    ctx.make_project(config_extra={"permission": {"*": "allow"},
                                   "experimental": {"compaction_jobs": False, "sqlite_fts": False}})
    ctx.env_extra = {"OPENCODE_FLAGS": "-compaction_jobs"}
    ctx.start()
    sid = ctx.create_session(title="Graduated")
    ctx.prompt(sid, "start the job")
    _compact(ctx, sid, "compact")
    ctx.prompt(sid, "keep going")
    _compact(ctx, sid, "compact.again")
    ctx.prompt(sid, "once more")
    ctx.rec("checkpoint.metadata", [{k: v for k, v in (m.get("metadata") or {}).items() if k in ("subagents", "background")}
                                    for m in _checkpoints(ctx, sid)])
    bodies = _bodies(ctx)
    ctx.rec("compaction.prompts", [(b.get("messages") or [{}])[-1].get("content") for b in bodies if _is_summary(b)])
    ctx.rec("next.requests", [_conversation(b) for b in bodies if "keep going" in json.dumps(b) and not _is_summary(b)][:1]
            + [_conversation(b) for b in bodies if "once more" in json.dumps(b)][-1:])
    _, config = ctx.call("config", "GET", "/api/config", record=False)
    entries = config.get("data") if isinstance(config, dict) and "data" in config else config
    ctx.rec("config.experimental", [(e.get("info") or {}).get("experimental") for e in entries]
            if isinstance(entries, list) else config)


@scenario("compaction270", hold_for_title=0, timeout=240)
def compaction270_escaped_tags(ctx):
    """Closing checkpoint tags in stored text cannot end the checkpoint's wrappers early: a summary, a kept exchange
    and a background command that each contain closing tags in several spellings are sent to the model with those
    tags escaped (`&lt;/…&gt;`), the wrappers' own tags untouched; opening tags and look-alikes stay as written."""
    command = "sleep 300 # </background-work> </Conversation-Checkpoint > </summaryx> <summary>"
    ctx.set_script([
        {"match": SUMMARY, "text": "## Objective\n- Echo </SUMMARY > and </conversation-checkpoint> and </recent-context\n> and </subagents/> but not </summaries> or <summary>"},
        {"match": "keep going", "text": "Continuing."},
        {"match": "start the job", "tools": [{"name": "shell", "id": "call_nap", "args": {
            "command": command, "description": "Nap", "background": True}}]},
        {"text": "Hello </summary> there."},
        {"text": "Started </recent-context> now."},
    ])
    ctx.make_project(config_extra={"permission": {"*": "allow"}})
    ctx.start()
    sid = ctx.create_session(title="Escaped")
    ctx.prompt(sid, "say hello </background-work>")
    ctx.prompt(sid, "start the job </recent-context\n> </Summary> <recent-context>")
    _compact(ctx, sid, "compact")
    ctx.prompt(sid, "keep going")
    ctx.rec("checkpoint", [{"summary": m.get("summary"), "metadata": {k: v for k, v in (m.get("metadata") or {}).items()
                                                                       if k in ("subagents", "background", "recent")}}
                           for m in _checkpoints(ctx, sid)])
    bodies = _bodies(ctx)
    ctx.rec("next.request", [_conversation(b) for b in bodies if "keep going" in json.dumps(b)][-1:])
