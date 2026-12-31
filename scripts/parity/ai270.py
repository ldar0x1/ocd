"""opencode 2.7.0's AI wire (batch S12 of the 2.7.0 catch-up) seen at the mock: tool calls run only when the response
finishes with `stop` or `tool-calls` (#75446), Anthropic Messages and Bedrock Converse hold a completed call until the
next block or a confirming stop reason and drop it on a refusal, a truncation, a paused turn or a fallback block
(#75447), OpenAI Chat closes its text before its tool calls, string and message-less Chat stream errors (#74440), two
more context-overflow texts and Bedrock Responses' `Input is too long.` (#75907, #71775), and Groq's `reasoning_format`
left out for models without reasoning (#76511).

Every provider is the harness's mock on 127.0.0.1; no scenario turns on `machines`. Each call the model makes writes a
file, so a call that ran shows on disk. The write tool's `metadata.files` (#74327, the tools batch's) is left out of
what is compared."""
import json
import os

from parity.ai251 import _bodies, _chunks, _model, _provider, _switch
from parity.harness import _race_sort
from parity.loop import SETTLED
from parity.registry import scenario

ALLOW = {"permission": {"*": "allow"}}


def _wire(event):
    """Events this batch decides: `session.created` carries the binary's version and the instruction hashes follow
    prompt texts other batches port."""
    return event.get("type") not in ("session.created", "session.instructions.updated")


def _write(name, call):
    return {"name": "write", "id": call, "args": {"path": f"$PROJECT/{name}", "content": "ran\n"}}


def _files(ctx, names):
    """Which of the files the model's calls would write exist."""
    ctx.rec("files", {name: os.path.exists(os.path.join(ctx.project, name)) for name in names})


def _no_file_list(value):
    """`value` without the write tool's `metadata.files`."""
    if isinstance(value, dict):
        return {k: _no_file_list(v) for k, v in value.items() if not (k == "files" and "truncated" in value)}
    if isinstance(value, list):
        return [_no_file_list(v) for v in value]
    return value


def _record(ctx, sid):
    """The session's stored messages and its events (durable ones in `seq` order, parallel tool results that settle
    together in call-ID order), and the request count."""
    _status, page = ctx.call("messages", "GET", f"/api/session/{sid}/message", record=False)
    ctx.rec("messages", _no_file_list(page))
    durable, ephemeral = {}, []
    for event in ctx.events():
        if not _wire(event):
            continue
        aggregate = (event.get("durable") or {}).get("aggregateID")
        (durable.setdefault(aggregate, []) if aggregate else ephemeral).append(_no_file_list(event))
    ctx.rec("events.durable", [e for items in durable.values()
                               for e in _race_sort(sorted(items, key=lambda e: e["durable"].get("seq", 0)), SETTLED)])
    ctx.rec("events.ephemeral", ephemeral)
    ctx.rec("llm.requests", len(ctx.mock.main_requests()))


def _run(ctx, script, cfg, prompts, files, timeout=60):
    """One session, one prompt per entry; then the stored messages, the events, the request count and the files."""
    ctx.set_script(script)
    ctx.make_project(config_extra={**ALLOW, **cfg})
    ctx.start()
    sid = ctx.create_session(title="Fixed")
    for p in prompts:
        ctx.prompt(sid, p, label="prompt." + p, timeout=timeout)
    _record(ctx, sid)
    _files(ctx, files)
    return sid


# ---- Anthropic Messages ----------------------------------------------------------------------------------------

def _anthropic(ctx):
    return {"model": "anth/claude-sonnet-4-5", "providers": {"anth": {
        "name": "Anth", "package": "@opencode/ai/providers/anthropic",
        "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1", "apiKey": "test"},
        "models": {"claude-sonnet-4-5": _model()}}}}


START = {"type": "message_start", "message": {"id": "msg_1", "type": "message", "role": "assistant", "model": "m",
                                              "content": [], "usage": {"input_tokens": 5, "output_tokens": 1}}}


def _tool_use(index, call, name, closed=True, incomplete=False):
    """A `tool_use` block writing `name`: started, its input streamed, and closed unless `closed` is false."""
    args = json.dumps({"path": f"$PROJECT/{name}", "content": "ran\n"})
    out = [{"type": "content_block_start", "index": index,
            "content_block": {"type": "tool_use", "id": call, "name": "write", "input": {}}},
           {"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": args}}]
    if closed:
        stop = {"type": "content_block_stop", "index": index}
        if incomplete:
            stop["incomplete"] = True
        out.append(stop)
    return out


def _text_block(index, text):
    return [{"type": "content_block_start", "index": index, "content_block": {"type": "text", "text": ""}},
            {"type": "content_block_delta", "index": index, "delta": {"type": "text_delta", "text": text}},
            {"type": "content_block_stop", "index": index}]


def _end(stop_reason):
    return [{"type": "message_delta", "delta": {"stop_reason": stop_reason}, "usage": {"output_tokens": 2}},
            {"type": "message_stop"}]


def _messages(match, *blocks, stop):
    raw = [START]
    for block in blocks:
        raw.extend(block)
    return {"match": match, "raw": raw + _end(stop)}


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_anthropic_dropped_calls(ctx):
    """Anthropic Messages closes a `tool_use` block and then ends the reply with `refusal`, `max_tokens` or
    `pause_turn`, or sends a `fallback` block after it: the call is never run (no file is written). `end_turn` after a
    closed call still runs it."""
    prompts = ["p-refusal", "p-max", "p-pause", "p-fallback", "p-endturn"]
    script = [
        _messages("p-refusal", _text_block(0, "Let me."), _tool_use(1, "toolu_refusal", "refusal.txt"), stop="refusal"),
        _messages("p-max", _tool_use(0, "toolu_max", "max.txt"), stop="max_tokens"),
        _messages("p-pause", _tool_use(0, "toolu_pause", "pause.txt"), stop="pause_turn"),
        _messages("p-fallback", _tool_use(0, "toolu_fallback", "fallback.txt"),
                  [{"type": "content_block_start", "index": 1, "content_block": {"type": "fallback"}},
                   {"type": "content_block_stop", "index": 1}],
                  _text_block(2, "Cannot run that."), stop="end_turn"),
        _messages("p-endturn", _tool_use(0, "toolu_endturn", "endturn.txt"), stop="end_turn"),
    ] + [{"match": p, "text": f"after {p}"} for p in prompts] * 2
    _run(ctx, script, _anthropic(ctx), prompts, ["refusal.txt", "max.txt", "pause.txt", "fallback.txt", "endturn.txt"])


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_anthropic_parallel_calls(ctx):
    """Two closed `tool_use` blocks: with `tool_use` both run; with `max_tokens` the first, released when the second
    block started, runs and the second is dropped. A block closed with `incomplete: true` is discarded while the
    complete one beside it runs."""
    prompts = ["p-both", "p-cut", "p-incomplete"]
    script = [
        _messages("p-both", _tool_use(0, "toolu_a1", "both-1.txt"), _tool_use(1, "toolu_a2", "both-2.txt"), stop="tool_use"),
        _messages("p-cut", _tool_use(0, "toolu_b1", "cut-1.txt"), _tool_use(1, "toolu_b2", "cut-2.txt"), stop="max_tokens"),
        _messages("p-incomplete", _tool_use(0, "toolu_c1", "inc-1.txt"),
                  _tool_use(1, "toolu_c2", "inc-2.txt", incomplete=True), stop="tool_use"),
    ] + [{"match": p, "text": f"after {p}"} for p in prompts] * 2
    _run(ctx, script, _anthropic(ctx), prompts,
         ["both-1.txt", "both-2.txt", "cut-1.txt", "cut-2.txt", "inc-1.txt", "inc-2.txt"])


# ---- Bedrock Converse ------------------------------------------------------------------------------------------

def _tool_use_converse(index, call, name):
    args = json.dumps({"path": f"$PROJECT/{name}", "content": "ran\n"})
    return [["contentBlockStart", {"contentBlockIndex": index, "start": {"toolUse": {"toolUseId": call, "name": "write"}}}],
            ["contentBlockDelta", {"contentBlockIndex": index, "delta": {"toolUse": {"input": args}}}],
            ["contentBlockStop", {"contentBlockIndex": index}]]


def _converse(match, *blocks, stop):
    aws = [["messageStart", {"role": "assistant"}]]
    for block in blocks:
        aws.extend(block)
    aws.append(["messageStop", {"stopReason": stop}])
    aws.append(["metadata", {"usage": {"inputTokens": 5, "outputTokens": 2, "totalTokens": 7}}])
    return {"match": match, "aws": aws}


def _converse_text(match, text):
    return _converse(match, [["contentBlockDelta", {"contentBlockIndex": 0, "delta": {"text": text}}],
                             ["contentBlockStop", {"contentBlockIndex": 0}]], stop="end_turn")


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_bedrock_dropped_calls(ctx):
    """Bedrock Converse closes a `toolUse` block and then stops with `content_filtered` or `max_tokens`: the call is
    never run. Of two closed calls before `guardrail_intervened` the first, released when the second block started,
    runs; `end_turn` after a closed call still runs it."""
    cfg = {"model": "bed/chat", "providers": {"bed": {
        "name": "Bed", "package": "@opencode/ai/providers/amazon-bedrock",
        "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}", "apiKey": "test", "region": "us-east-1"},
        "models": {"chat": _model()}}}}
    prompts = ["p-filtered", "p-max", "p-guardrail", "p-endturn"]
    script = [
        _converse("p-filtered", _tool_use_converse(0, "tooluse_filtered", "filtered.txt"), stop="content_filtered"),
        _converse("p-max", _tool_use_converse(0, "tooluse_max", "max.txt"), stop="max_tokens"),
        _converse("p-guardrail", _tool_use_converse(0, "tooluse_g1", "guard-1.txt"),
                  _tool_use_converse(1, "tooluse_g2", "guard-2.txt"), stop="guardrail_intervened"),
        _converse("p-endturn", _tool_use_converse(0, "tooluse_endturn", "endturn.txt"), stop="end_turn"),
    ] + [_converse_text(p, f"after {p}") for p in prompts] * 2
    _run(ctx, script, cfg, prompts, ["filtered.txt", "max.txt", "guard-1.txt", "guard-2.txt", "endturn.txt"])


# ---- OpenAI Chat -----------------------------------------------------------------------------------------------

def _call(name, call, index=0):
    return {"index": index, "id": call, "type": "function",
            "function": {"name": "write", "arguments": json.dumps({"path": f"$PROJECT/{name}", "content": "ran\n"})}}


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_chat_finish_gates_tools(ctx):
    """Chat Completions streams text and then a tool call: the text is closed before the call is. A call followed by
    an unrecognised finish reason (`paused`), `length` or `content_filter` is never run; `stop` still runs it."""
    prompts = ["p-text-tool", "p-paused", "p-length", "p-filter", "p-stop"]
    script = [
        {"match": "p-text-tool", "raw": _chunks({"role": "assistant", "content": "Checking"},
                                                {"tool_calls": [_call("text-tool.txt", "call_text")]}, finish="tool_calls")},
        {"match": "p-paused", "raw": _chunks({"role": "assistant", "tool_calls": [_call("paused.txt", "call_paused")]},
                                             finish="paused")},
        {"match": "p-length", "raw": _chunks({"role": "assistant", "tool_calls": [_call("length.txt", "call_length")]},
                                             finish="length")},
        {"match": "p-filter", "raw": _chunks({"role": "assistant", "tool_calls": [_call("filter.txt", "call_filter")]},
                                             finish="content_filter")},
        {"match": "p-stop", "raw": _chunks({"role": "assistant", "tool_calls": [_call("stop.txt", "call_stop")]},
                                           finish="stop")},
    ] + [{"match": p, "text": f"after {p}"} for p in prompts] * 2
    cfg = {"model": "mock/m1", "providers": _provider(ctx, "mock", "openai-compatible", {"m1": _model()})}
    _run(ctx, script, cfg, prompts, ["text-tool.txt", "paused.txt", "length.txt", "filter.txt", "stop.txt"])


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_chat_stream_errors(ctx):
    """A Chat Completions stream answers with an `error` event: a string (`"Rate limit exceeded"`), an object without
    a message (`{code: 502}`), an object whose numeric `code` is no HTTP status with `type: context_length_exceeded`
    (compacts), and a normal `{code: 429, message}`. Each is classified and retried or compacted the same way."""
    prompts = ["p-string", "p-messageless", "p-overflow", "p-normal"]
    script = [
        {"match": "p-string", "raw": [{"error": "Rate limit exceeded"}]},
        {"match": "p-string", "text": "after the string error"},
        {"match": "p-messageless", "raw": [{"error": {"code": 502, "details": {"opaque": True}}}]},
        {"match": "p-messageless", "text": "after the message-less error"},
        {"match": "p-overflow", "raw": [{"error": {"code": 1261, "type": "context_length_exceeded"}}]},
        {"text": "## Objective\n- Earlier work."},
        {"text": "after the overflow"},
        {"match": "p-normal", "raw": [{"error": {"code": 429, "message": "Slow down", "details": {"opaque": True}}}]},
        {"match": "p-normal", "text": "after the normal error"},
    ]
    cfg = {"model": "mock/m1", "providers": _provider(ctx, "mock", "openai-compatible", {"m1": _model()})}
    _run(ctx, script, cfg, prompts, [], timeout=120)


# ---- Error texts -----------------------------------------------------------------------------------------------

def _refused(ctx, message, body=None):
    """A session with one answered prompt, then a prompt the provider refuses with a 400 carrying `message`; a
    compaction summary and an answer are scripted in case the session compacts."""
    ctx.set_script([
        {"text": "First."},
        {"status": 400, "body": body or {"error": {"message": message, "type": "invalid_request_error"}}},
        {"text": "## Objective\n- Earlier work."},
        {"text": "After compaction."},
    ])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session(title="Fixed")
    ctx.prompt(sid, "warm up", label="session.prompt.first")
    ctx.prompt(sid, "again", label="session.prompt.second", timeout=90)
    _record(ctx, sid)


@scenario("ai270", hold_for_title=0, timeout=240)
def ai270_overflow_input_tokens_exceed(ctx):
    """`[400001] Input tokens (1185478) exceed the model context limit 1048576.` is a context overflow: the session
    compacts and the turn continues."""
    _refused(ctx, "[400001] Input tokens (1185478) exceed the model context limit 1048576. Please shorten the input.")


@scenario("ai270", hold_for_title=0, timeout=240)
def ai270_overflow_which_exceeds(ctx):
    """`... total 1089895, which exceeds the model context limit 1048576.` is a context overflow."""
    _refused(ctx, "[400001] Input tokens (713317) plus max_tokens (376578) total 1089895, which exceeds the model "
                  "context limit 1048576. Please shorten the input messages or reduce max_tokens.")


@scenario("ai270", hold_for_title=0, timeout=240)
def ai270_overflow_limit_exceeded(ctx):
    """`[BadRequestError] Input too long: model context limit 1048576 tokens exceeded` is a context overflow."""
    _refused(ctx, "[BadRequestError] Input too long: model context limit 1048576 tokens exceeded")


@scenario("ai270", hold_for_title=0, timeout=240)
def ai270_input_too_long(ctx):
    """Bedrock Responses' request-body cap, a 400 `validation_error` whose message is exactly `Input is too long.`,
    is a payload too large: the session compacts as for a context overflow."""
    message = "Input is too long."
    _refused(ctx, message, {"error": {"code": "validation_error", "message": message}})


@scenario("ai270", hold_for_title=0, timeout=240)
def ai270_input_too_long_for_field(ctx):
    """`Input is too long for field 'name'.` is an ordinary invalid request: no compaction, the turn fails."""
    message = "Input is too long for field 'name'."
    _refused(ctx, message, {"error": {"code": "validation_error", "message": message}})


# ---- Groq ------------------------------------------------------------------------------------------------------

@scenario("ai270", hold_for_title=0, timeout=240)
def ai270_groq_reasoning_format(ctx):
    """Groq sends `reasoning_format: "parsed"` for reasoning models, and leaves it out for `allam-2-*`, the Llama
    Prompt Guard models and GPT-OSS."""
    models = ["qwen/qwen3-32b", "allam-2-7b", "meta-llama/llama-prompt-guard-2-22m", "meta-llama/llama-prompt-guard-2-86m",
              "openai/gpt-oss-120b", "llama-3.3-70b-versatile"]
    cfg = {"model": f"gq/{models[0]}", "providers": _provider(ctx, "gq", "groq", {m: _model() for m in models})}
    ctx.set_script([{"text": f"Answer {i}."} for i in range(len(models))])
    ctx.make_project(config_extra=cfg)
    ctx.start()
    sid = ctx.create_session(title="Fixed")
    ctx.prompt(sid, "first")
    for i, model in enumerate(models[1:]):
        _switch(ctx, sid, "gq", model, f"prompt {i}", f"session.prompt.{i}")
    ctx.rec("llm.reasoning_format", _bodies(ctx, ("model", "reasoning_format")))


# ---- Open Responses, Mistral, Cohere, Google Interactions --------------------------------------------------------

@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_responses_incomplete(ctx):
    """The Responses API completes with `incomplete_details.reason: "max_output_tokens"` while a function call is
    still open (its item listed in the final output): the call is not recovered and never runs. With no reason the
    open call is finished from the final output and runs."""
    def turn(match, name, call, details):
        args = json.dumps({"path": f"$PROJECT/{name}", "content": "ran\n"})
        item = {"type": "function_call", "id": f"fc_{call}", "call_id": call, "name": "write"}
        response = {"id": f"resp_{call}", "object": "response", "status": "completed", "model": "m1",
                    "output": [{**item, "arguments": args, "status": "completed"}],
                    "usage": {"input_tokens": 10, "output_tokens": 5, "total_tokens": 15}}
        if details is not None:
            response["incomplete_details"] = details
        return {"match": match, "raw": [
            {"type": "response.created", "response": {"id": f"resp_{call}", "object": "response", "status": "in_progress", "output": []}},
            {"type": "response.output_item.added", "output_index": 0, "item": {**item, "arguments": ""}},
            {"type": "response.function_call_arguments.delta", "item_id": f"fc_{call}", "output_index": 0, "delta": args},
            {"type": "response.completed", "response": response},
        ]}
    prompts = ["p-limit", "p-normal"]
    script = [
        turn("p-limit", "limit.txt", "call_limit", {"reason": "max_output_tokens"}),
        turn("p-normal", "normal.txt", "call_normal", {"reason": None}),
    ] + [{"match": p, "text": f"after {p}"} for p in prompts] * 2
    cfg = {"model": "mockr/m1", "providers": _provider(ctx, "mockr", "openai", {"m1": _model()})}
    _run(ctx, script, cfg, prompts, ["limit.txt", "normal.txt"])


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_mistral_unknown_finish(ctx):
    """Mistral Chat streams a tool call and finishes with a reason it does not define (`paused`): the call is never
    run. `tool_calls` runs it."""
    def turn(match, name, call, finish):
        delta = {"tool_calls": [{**_call(name, call), "index": 0}]}
        return {"match": match, "raw": [
            {"id": "cmpl-1", "choices": [{"index": 0, "delta": delta, "finish_reason": None}]},
            {"id": "cmpl-1", "choices": [{"index": 0, "delta": {}, "finish_reason": finish}],
             "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}},
            "[DONE]"]}
    prompts = ["p-paused", "p-calls"]
    script = [
        turn("p-paused", "paused.txt", "abc123456", "paused"),
        turn("p-calls", "calls.txt", "def123456", "tool_calls"),
    ] + [{"match": p, "text": f"after {p}"} for p in prompts] * 2
    cfg = {"model": "mis/mistral-small-latest", "providers": _provider(ctx, "mis", "mistral", {"mistral-small-latest": _model()})}
    _run(ctx, script, cfg, prompts, ["paused.txt", "calls.txt"])


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_cohere_unclosed_call(ctx):
    """Cohere Chat ends the message (`MAX_TOKENS`) while a tool call is still open: the call is discarded and never
    runs. A call closed with `tool-call-end` before `TOOL_CALL` runs."""
    def turn(match, name, call, closed, finish):
        args = json.dumps({"path": f"$PROJECT/{name}", "content": "ran\n"})
        raw = [
            {"type": "message-start", "id": "msg_1"},
            {"type": "tool-call-start", "index": 0, "delta": {"message": {"tool_calls": {
                "id": call, "type": "function", "function": {"name": "write", "arguments": ""}}}}},
            {"type": "tool-call-delta", "index": 0, "delta": {"message": {"tool_calls": {"function": {"arguments": args}}}}},
        ]
        if closed:
            raw.append({"type": "tool-call-end", "index": 0})
        raw.append({"type": "message-end", "delta": {"finish_reason": finish, "usage": {
            "billed_units": {"input_tokens": 10, "output_tokens": 5}, "tokens": {"input_tokens": 10, "output_tokens": 5}}}})
        return {"match": match, "raw": raw}
    def text(match, value):
        return {"match": match, "raw": [
            {"type": "message-start", "id": "msg_2"},
            {"type": "content-start", "index": 0, "delta": {"message": {"content": {"type": "text", "text": ""}}}},
            {"type": "content-delta", "index": 0, "delta": {"message": {"content": {"text": value}}}},
            {"type": "content-end", "index": 0},
            {"type": "message-end", "delta": {"finish_reason": "COMPLETE", "usage": {
                "billed_units": {"input_tokens": 10, "output_tokens": 5}, "tokens": {"input_tokens": 10, "output_tokens": 5}}}},
        ]}
    prompts = ["p-open", "p-closed"]
    script = [
        turn("p-open", "open.txt", "call_open", False, "MAX_TOKENS"),
        turn("p-closed", "closed.txt", "call_closed", True, "TOOL_CALL"),
    ] + [text(p, f"after {p}") for p in prompts] * 2
    cfg = {"model": "co/command-a-03-2025", "providers": _provider(ctx, "co", "cohere", {"command-a-03-2025": _model()})}
    _run(ctx, script, cfg, prompts, ["open.txt", "closed.txt"])


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_interactions_unclosed_call(ctx):
    """Google Interactions completes (`incomplete`) while a `function_call` step is still open: the call is discarded
    and never runs. A closed call without a signature runs, and is replayed without one."""
    def turn(match, name, call, closed, status):
        args = {"path": f"$PROJECT/{name}", "content": "ran\n"}
        raw = [{"event_type": "step.start", "index": 0, "step": {"type": "function_call", "id": call, "name": "write",
                                                                 "arguments": args if closed else {}}}]
        if closed:
            raw.append({"event_type": "step.stop", "index": 0})
        else:
            raw.append({"event_type": "step.delta", "index": 0,
                        "delta": {"type": "arguments_delta", "arguments": json.dumps(args)[:-4]}})
        raw.append({"event_type": "interaction.completed", "interaction": {
            "id": f"int-{call}", "status": status,
            "usage": {"total_input_tokens": 10, "total_output_tokens": 3, "total_tokens": 13}}})
        return {"match": match, "raw": raw}
    def text(match, value):
        return {"match": match, "raw": [
            {"event_type": "step.start", "index": 0, "step": {"type": "model_output"}},
            {"event_type": "step.delta", "index": 0, "delta": {"type": "text", "text": value}},
            {"event_type": "step.stop", "index": 0},
            {"event_type": "interaction.completed", "interaction": {
                "id": "int-text", "status": "completed",
                "usage": {"total_input_tokens": 10, "total_output_tokens": 3, "total_tokens": 13}}},
        ]}
    prompts = ["p-open", "p-closed"]
    script = [
        turn("p-open", "open.txt", "call_open", False, "incomplete"),
        turn("p-closed", "closed.txt", "call_closed", True, "completed"),
    ] + [text(p, f"after {p}") for p in prompts] * 2
    cfg = {"model": "gmock/gemini-test", "providers": {"gmock": {
        "name": "Google Mock", "package": "@opencode/ai/providers/google/interactions",
        "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1beta", "apiKey": "test"},
        "models": {"gemini-test": _model()}}}}
    _run(ctx, script, cfg, prompts, ["open.txt", "closed.txt"])
    ctx.rec("llm.input", _bodies(ctx, ("input",)))
