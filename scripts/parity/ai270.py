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
import time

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


# ---- Requests, caller headers, SSE framing and Gemini (batch S14) ------------------------------------------------
#
# 2.7.0's second half of the AI wire: Anthropic Messages and Bedrock Converse request and usage fixes (#76515, #76513,
# #71662), a caller's headers winning over auth and `content-type` (#76675), SSE events up to 64 MiB with lossy UTF-8
# and the body drained after its terminal frame (#76687, #76914), Google's `RetryInfo` on per-minute quota 429s
# (#76761) and the Gemini continuation guards (#76258).

BAD_REQUEST = {"status": 400, "body": {"error": {"message": "bad request: nope", "type": "invalid_request_error"}}}


def _sent(ctx, keys=(), headers=()):
    """Each model request's path, the named headers and the named body keys."""
    out = []
    for r in ctx.mock.main_requests():
        lower = {k.lower(): v for k, v in r["headers"].items()}
        body = r["body"] if isinstance(r["body"], dict) else {}
        out.append({"path": r["path"], "headers": {name: lower[name] for name in headers if name in lower},
                    "body": {k: body[k] for k in keys if k in body}})
    return out


def _select(ctx, sid, provider, model, variant=None):
    ref = {"providerID": provider, "id": model}
    if variant:
        ref["variant"] = variant
    ctx.call(f"model.{model}.{variant or 'default'}", "POST", f"/api/session/{sid}/model", {"model": ref})


def _anthropic_models(ctx, models):
    return {"model": f"anth/{next(iter(models))}", "providers": {"anth": {
        "name": "Anth", "package": "@opencode/ai/providers/anthropic",
        "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1", "apiKey": "test"}, "models": models}}}


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_anthropic_effort_reset(ctx):
    """A session picks the `low` variant and then goes back to the default one: the request after the reset carries
    an effort marker with the model's own default, `medium` for Opus 5.6 and Haiku 5.5, `high` for Sonnet 5.5 and
    Opus 5."""
    models = ["claude-opus-5-6", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-opus-5"]
    cfg = _anthropic_models(ctx, {m: _model(variants=[{"id": "low"}, {"id": "high"}]) for m in models})
    ctx.set_script([{"text": f"Answer {i}."} for i in range(3 * len(models))])
    ctx.make_project(config_extra=cfg)
    ctx.start()
    for m in models:
        sid = ctx.create_session(label=f"session.{m}", title=m, model={"providerID": "anth", "id": m})
        ctx.prompt(sid, "one", label=f"prompt.{m}.one")
        _select(ctx, sid, "anth", m, "low")
        ctx.prompt(sid, "two", label=f"prompt.{m}.two")
        _select(ctx, sid, "anth", m)
        ctx.prompt(sid, "three", label=f"prompt.{m}.three")
    out = []
    for r in _sent(ctx, ("model", "output_config", "thinking", "messages"), ("anthropic-beta",)):
        body = r["body"]
        body["messages"] = [m for m in body.get("messages", []) if m.get("role") == "system"]
        out.append(r)
    ctx.rec("llm.effort", out)


def _markers(body):
    """Where a request carries cache markers: Anthropic's `cache_control` and Bedrock's `cachePoint` blocks, counted
    in the tools, the system prompt and the messages."""
    def count(value):
        if isinstance(value, dict):
            return ("cache_control" in value) + ("cachePoint" in value) + sum(count(v) for v in value.values())
        if isinstance(value, list):
            return sum(count(v) for v in value)
        return 0
    tools = body.get("tools") if "tools" in body else (body.get("toolConfig") or {}).get("tools")
    return {"tools": count(tools), "system": count(body.get("system")), "messages": count(body.get("messages"))}


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_request_options(ctx):
    """What 2.7.0 changed in the request: `thinking.display: "updates"` adds the `thinking-display-updates-2026-08-18`
    beta (a header on Anthropic Messages, `anthropic_beta` in the body on Bedrock Converse), a top-level
    `cache_control` (either spelling) takes one of the four cache breakpoints, and Bedrock Converse places cache
    points only for the Claude models that take them. Bedrock's answers are refused, as only the request matters."""
    base = f"http://127.0.0.1:{ctx.mock.port}"
    updates = {"thinking": {"type": "adaptive", "display": "updates"}}
    anth = {"claude-opus-5-6": _model(settings=updates), "claude-opus-4-8": _model(settings=updates),
            "claude-sonnet-4-5": _model(settings={"cache_control": {"type": "ephemeral"}}),
            "claude-sonnet-4-6": _model(settings={"cacheControl": {"type": "ephemeral"}}),
            "claude-haiku-4-5": _model()}
    bed = {"global.anthropic.claude-opus-5-6": _model(settings=updates),
           "global.anthropic.claude-opus-4-8": _model(settings=updates),
           "us.anthropic.claude-sonnet-4-5-20250929-v1:0": _model(),
           "anthropic.claude-3-haiku-20240307-v1:0": _model(),
           "meta.llama3-3-70b-instruct-v1:0": _model(), "amazon.nova-lite-v1:0": _model()}
    cfg = _anthropic_models(ctx, anth)
    cfg["providers"]["bed"] = {"name": "Bed", "package": "@opencode/ai/providers/amazon-bedrock",
                               "settings": {"baseURL": base, "apiKey": "test", "region": "us-east-1"}, "models": bed}
    ctx.set_script([{"match": "claude-", "text": f"Answer {i}."} for i in range(len(anth))] + [BAD_REQUEST] * len(bed))
    ctx.make_project(config_extra=cfg)
    ctx.start()
    for provider, models in (("anth", anth), ("bed", bed)):
        for m in models:
            sid = ctx.create_session(label=f"session.{m}", title=m, model={"providerID": provider, "id": m})
            ctx.prompt(sid, "hello", label=f"prompt.{m}")
    out = []
    for r, raw in zip(_sent(ctx, ("model", "thinking", "cache_control", "additionalModelRequestFields"), ("anthropic-beta",)),
                      ctx.mock.main_requests()):
        fields = r["body"].get("additionalModelRequestFields")
        if fields:
            r["body"]["additionalModelRequestFields"] = {k: fields[k] for k in ("thinking", "anthropic_beta") if k in fields}
        r["cache markers"] = _markers(raw["body"]) if isinstance(raw["body"], dict) else None
        out.append(r)
    ctx.rec("llm.options", out)


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_open_tool_call_replay(ctx):
    """A reply ends at its output limit with a tool call still open, on Anthropic Messages and on Bedrock Converse,
    and the session goes on: what the next request replays for that call (2.7.0 sends `{}` for a call stored without
    an input, where 2.6.7 left `input` out)."""
    base = f"http://127.0.0.1:{ctx.mock.port}"
    args = json.dumps({"path": "$PROJECT/open.txt", "content": "ran\n"})[:-6]
    anthropic_open = {"match": "p-open", "raw": [
        START,
        {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
        {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Writing."}},
        {"type": "content_block_stop", "index": 0},
        {"type": "content_block_start", "index": 1,
         "content_block": {"type": "tool_use", "id": "toolu_open", "name": "write", "input": {}}},
        {"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": args}},
    ] + _end("max_tokens")}
    converse_open = _converse("p-open", [
        ["contentBlockDelta", {"contentBlockIndex": 0, "delta": {"text": "Writing."}}],
        ["contentBlockStop", {"contentBlockIndex": 0}],
        ["contentBlockStart", {"contentBlockIndex": 1, "start": {"toolUse": {"toolUseId": "tooluse_open", "name": "write"}}}],
        ["contentBlockDelta", {"contentBlockIndex": 1, "delta": {"toolUse": {"input": args}}}],
    ], stop="max_tokens")
    cfg = _anthropic_models(ctx, {"claude-sonnet-4-5": _model()})
    cfg["providers"]["bed"] = {"name": "Bed", "package": "@opencode/ai/providers/amazon-bedrock",
                               "settings": {"baseURL": base, "apiKey": "test", "region": "us-east-1"},
                               "models": {"chat": _model()}}
    ctx.set_script([
        {**anthropic_open, "match": "claude-sonnet"},
        *[{"match": "claude-sonnet", "text": f"Anthropic goes on {i}."} for i in range(4)],
        converse_open, *[_converse_text(None, f"Bedrock goes on {i}.") for i in range(4)],
    ])
    ctx.make_project(config_extra={**ALLOW, **cfg})
    ctx.start()
    for provider, model in (("anth", "claude-sonnet-4-5"), ("bed", "chat")):
        sid = ctx.create_session(label=f"session.{provider}", title=provider, model={"providerID": provider, "id": model})
        ctx.prompt(sid, "p-open", label=f"prompt.{provider}.open", timeout=90)
        ctx.prompt(sid, "p-next", label=f"prompt.{provider}.next", timeout=90)
        _status, page = ctx.call(f"messages.{provider}", "GET", f"/api/session/{sid}/message", record=False)
        ctx.rec(f"messages.{provider}", _no_file_list(page))
    ctx.rec("llm.messages", [[m for m in r["body"].get("messages", []) if m.get("role") != "system"]
                             for r in ctx.mock.main_requests() if isinstance(r["body"], dict)])
    _files(ctx, ["open.txt"])


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_anthropic_thinking_tokens(ctx):
    """Anthropic's final usage lists iterations without thinking tokens and reports them at the top level
    (`output_tokens_details.thinking_tokens`): the step's reasoning tokens are that count. `iterations: null` reads
    like no iterations."""
    def turn(match, usage):
        return {"match": match, "raw": [START] + _text_block(0, f"Answer to {match}.") + [
            {"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": usage}, {"type": "message_stop"}]}
    iteration = {"type": "message", "input_tokens": 5, "output_tokens": 8}
    prompts = ["p-top", "p-iteration", "p-null"]
    script = [
        turn("p-top", {"output_tokens": 8, "iterations": [iteration], "output_tokens_details": {"thinking_tokens": 4}}),
        turn("p-iteration", {"output_tokens": 8, "output_tokens_details": {"thinking_tokens": 4},
                             "iterations": [{**iteration, "output_tokens_details": {"thinking_tokens": 2}}]}),
        turn("p-null", {"output_tokens": 8, "iterations": None, "output_tokens_details": {"thinking_tokens": 3}}),
    ]
    _run(ctx, script, _anthropic(ctx), prompts, [])


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_caller_headers(ctx):
    """Headers a provider's settings name win over what the provider would send: `Authorization` and `Content-Type`
    on Chat Completions and Responses, `X-Api-Key` on Anthropic Messages (its `Anthropic-Beta` still merged with the
    protocol's betas) and `Authorization` on Bedrock's bearer key. A provider without them sends its own."""
    base = f"http://127.0.0.1:{ctx.mock.port}"
    caller = {"Authorization": "Bearer caller-token", "Content-Type": "application/json; charset=utf-8", "X-Extra": "1"}
    def provider(name, package, headers, model, url=f"{base}/v1"):
        settings = {"baseURL": url, "apiKey": "provider-key"}
        if headers:
            settings["headers"] = headers
        if package == "amazon-bedrock":
            settings["region"] = "us-east-1"
        return {name: {"name": name.title(), "package": f"@opencode/ai/providers/{package}", "settings": settings,
                       "models": {model: _model()}}}
    providers = {}
    order = [("chat", "openai-compatible", caller, "m1"), ("plain", "openai-compatible", None, "m1"),
             ("resp", "openai", caller, "m1"),
             ("anth", "anthropic", {"X-Api-Key": "sk-ant-caller", "Anthropic-Beta": "custom-beta-1"}, "claude-sonnet-4-6"),
             ("anthplain", "anthropic", None, "claude-sonnet-4-6"),
             ("bed", "amazon-bedrock", {"Authorization": "Bearer caller-bedrock"}, "chat"),
             ("bedplain", "amazon-bedrock", None, "chat")]
    for name, package, headers, model in order:
        providers.update(provider(name, package, headers, model, base if package == "amazon-bedrock" else f"{base}/v1"))
    ctx.set_script([{"match": "hello-chat", "text": "One."}, {"match": "hello-plain", "text": "Two."},
                    {"match": "hello-resp", "text": "Three."}, {"match": "hello-anth", "text": "Four."},
                    {"match": "hello-anthplain", "text": "Five."}, BAD_REQUEST, BAD_REQUEST])
    ctx.make_project(config_extra={"model": "chat/m1", "providers": providers})
    ctx.start()
    for name, _package, _headers, model in order:
        sid = ctx.create_session(label=f"session.{name}", title=name, model={"providerID": name, "id": model})
        ctx.prompt(sid, f"hello-{name}", label=f"prompt.{name}")
    ctx.rec("llm.headers", _sent(ctx, (), ("authorization", "content-type", "x-api-key", "anthropic-beta", "x-extra")))


# ---- SSE framing -------------------------------------------------------------------------------------------------

def _delta(content):
    """One Chat Completions content chunk as bytes; `content` is raw bytes placed inside the JSON string."""
    return b'data: {"id":"chatcmpl-w","choices":[{"index":0,"delta":{"role":"assistant","content":"' + content + b'"}}]}\n\n'


FINISH = (b'data: {"id":"chatcmpl-w","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],'
          b'"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}\n\n')
DONE = b"data: [DONE]\n\n"


def _shorten(value):
    """`value` with every long string replaced by its length and its two ends."""
    if isinstance(value, str) and len(value) > 4096:
        return f"<{len(value)} characters: {value[:24]!r} ... {value[-24:]!r}>"
    if isinstance(value, dict):
        return {k: _shorten(v) for k, v in value.items()}
    if isinstance(value, list):
        return [_shorten(v) for v in value]
    return value


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_sse_utf8(ctx):
    """An SSE body that is not clean UTF-8: an invalid byte becomes U+FFFD, a character split between two reads is
    put together, an invalid byte and the start of a character in one read keep both, a truncated character is one
    U+FFFD, a byte order mark (or two) opens the stream unseen, and bare CR and CRLF end lines."""
    split = _delta(b"x\xf0\x9f\x8c\x8dy")
    cut = split.index(b"\xf0\x9f") + 2
    mixed = _delta(b"\xff\xf0\x9f\x8c\x8d")
    mixed_cut = mixed.index(b"\xff\xf0\x9f") + 3
    prompts = ["p-invalid", "p-split", "p-mixed", "p-truncated", "p-bom", "p-twobom", "p-cr", "p-tail"]
    script = [
        {"match": "p-invalid", "wire": [_delta(b"A\xffB\x80\x80C") + FINISH + DONE]},
        {"match": "p-split", "wire": [split[:cut], 0.3, split[cut:] + FINISH + DONE]},
        {"match": "p-mixed", "wire": [mixed[:mixed_cut], 0.3, mixed[mixed_cut:] + FINISH + DONE]},
        {"match": "p-truncated", "wire": [_delta(b"a\xf0\x9f\x8cb") + FINISH + DONE]},
        {"match": "p-bom", "wire": [b"\xef\xbb\xbf" + _delta(b"bom") + FINISH + DONE]},
        {"match": "p-twobom", "wire": [b"\xef\xbb\xbf\xef\xbb\xbf" + _delta(b"two") + FINISH + DONE]},
        {"match": "p-cr", "wire": [_delta(b"cr").replace(b"\n\n", b"\r\r") + FINISH.replace(b"\n\n", b"\r\n\r\n"), 0.3,
                                   DONE.replace(b"\n\n", b"\r"), 0.3, b"\n\r\n"]},
        # The body ends inside a character, after the answer.
        {"match": "p-tail", "wire": [_delta(b"tail") + FINISH + b"data: \xf0\x9f"]},
    ] + [{"match": p, "text": f"after {p}"} for p in prompts]
    cfg = {"model": "mock/m1", "providers": _provider(ctx, "mock", "openai-compatible", {"m1": _model()})}
    _run(ctx, script, cfg, prompts, [], timeout=90)


@scenario("ai270", hold_for_title=0, timeout=600)
def ai270_sse_event_size(ctx):
    """One SSE event of 11 MiB is read whole (2.6.7 stopped at 10 MiB); an event that passes 64 MiB before its line
    ends fails the stream as invalid output. Long strings are recorded by their length and ends; the failed event's
    body, which is whatever the last read held, is left out."""
    mib = b"x" * (1024 * 1024)
    head = _delta(b"").split(b'"}}]}')[0]
    script = [
        {"match": "p-big", "wire": [head, (mib, 11), b'"}}]}\n\n' + FINISH + DONE]},
        {"match": "p-over", "wire": [head, (mib, 66), b'"}}]}\n\n' + FINISH + DONE]},
        {"match": "p-over", "text": "after the oversized event"},
    ]
    ctx.set_script(script)
    ctx.make_project(config_extra={"model": "mock/m1", "providers": _provider(ctx, "mock", "openai-compatible", {"m1": _model()})})
    ctx.start()
    sid = ctx.create_session(title="Fixed")
    for p in ("p-big", "p-over"):
        ctx.prompt(sid, p, label="prompt." + p, timeout=240)
    _status, page = ctx.call("messages", "GET", f"/api/session/{sid}/message", record=False)

    def no_body(value):
        """Without the provider error's `body`/`responseBody` (the read the limit was passed in)."""
        if isinstance(value, dict):
            return {k: no_body(v) for k, v in value.items() if not (k in ("body", "responseBody") and isinstance(v, str) and "xxxxxxxx" in v)}
        if isinstance(value, list):
            return [no_body(v) for v in value]
        return value
    ctx.rec("messages", _shorten(no_body(page)))
    events = [_shorten(no_body(e)) for e in ctx.events() if _wire(e)]
    # The text arrives in as many deltas as the binary's reads make of it; what is compared is the rest.
    ctx.rec("events", [e for e in events if e.get("type") not in ("session.next.text.delta",) and (e.get("durable") or {}).get("aggregateID")])
    ctx.rec("llm.requests", len(ctx.mock.main_requests()))


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_sse_drain(ctx):
    """A provider sends `[DONE]` and ends the chunked body only 50 ms later: the body is read on in the background, so
    four prompts in a row share one connection. When the body never ends, the reply is still complete at once and the
    connection is closed about a second later."""
    turns = [{"text": f"Answer {i}.", "linger": 0.05} for i in range(4)]
    ctx.set_script(turns + [{"text": "Never ended.", "linger": None}])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session(title="Fixed")
    for i in range(4):
        ctx.prompt(sid, f"prompt {i}", label=f"prompt.{i}")
    ports = [port for kind, port in ctx.mock.post_ports if kind == "main"]
    ctx.rec("llm.connections", {"requests": len(ports), "connections": len(set(ports))})
    ctx.prompt(sid, "last", label="prompt.last")
    deadline = time.time() + 30
    while not ctx.mock.lingered and time.time() < deadline:
        time.sleep(0.1)
    waited = ctx.mock.lingered[0] if ctx.mock.lingered else None
    ctx.rec("llm.unfinished body", "closed about a second after [DONE]" if waited is not None and 0.8 <= waited <= 4
            else f"closed after {waited}")
    _status, page = ctx.call("messages", "GET", f"/api/session/{sid}/message", record=False)
    ctx.rec("messages", page)


# ---- Gemini ------------------------------------------------------------------------------------------------------

def _gemini(ctx):
    return {"model": "gmock/gemini-test", "providers": {"gmock": {
        "name": "Google Mock", "package": "@opencode/ai/providers/google",
        "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1beta", "apiKey": "test"},
        "models": {"gemini-test": _model()}}}}


def _candidate(text, **extra):
    return {"candidates": [{"content": {"role": "model", "parts": [{"text": text}]}, **extra}],
            "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 3, "totalTokenCount": 13}}


def _quota(message, quota_id, delay, value=None):
    violation = {"quotaMetric": "generativelanguage.googleapis.com/generate_content_requests", "quotaId": quota_id}
    if value is not None:
        violation["quotaValue"] = value
    details = [{"@type": "type.googleapis.com/google.rpc.QuotaFailure", "violations": [violation]}]
    if delay:
        details.append({"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": delay})
    return {"error": {"code": 429, "message": message, "status": "RESOURCE_EXHAUSTED", "details": details}}


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_gemini_quota_retry(ctx):
    """Gemini answers 429 "Quota exceeded" with `google.rpc` details. A per-minute or per-second quota is a rate
    limit: the step is retried once `RetryInfo`'s `retryDelay` has passed (3 s, and 2500 ms in a body wrapped in an
    array). A per-day quota, `limit: 0` in the text and a zero `quotaValue` stay an exhausted quota: the turn fails
    with no retry."""
    exceeded = "You exceeded your current quota, please check your plan and billing details.\n* Quota exceeded for metric: "
    metric = "generativelanguage.googleapis.com/generate_content_requests"
    minute = "GenerateRequestsPerMinutePerProjectPerModel-FreeTier"
    prompts = ["p-minute", "p-second", "p-day", "p-zero", "p-novalue"]
    script = [
        {"match": "p-minute", "status": 429, "body": _quota(f"{exceeded}{metric}, limit: 15, model: gemini-test\nPlease retry in 3s.", minute, "3s", "15")},
        {"match": "p-minute", "raw": [_candidate("After a minute quota.", finishReason="STOP")]},
        {"match": "p-second", "status": 429,
         "body": [_quota(f"Quota exceeded for metric: {metric}, limit: 10", "GenerateRequestsPerSecondPerProjectPerModel", "2500ms")]},
        {"match": "p-second", "raw": [_candidate("After a second quota.", finishReason="STOP")]},
        {"match": "p-day", "status": 429, "body": _quota(f"{exceeded}{metric}, limit: 100", "GenerateRequestsPerDayPerProjectPerModel-FreeTier", "38s", "100")},
        {"match": "p-zero", "status": 429, "body": _quota(f"{exceeded}{metric}, limit: 0, model: gemini-test", minute, "42s")},
        {"match": "p-novalue", "status": 429, "body": _quota(f"Quota exceeded for metric: {metric}", minute, None, "0")},
    ]
    ctx.set_script(script)
    ctx.make_project(config_extra=_gemini(ctx))
    ctx.start()
    sid = ctx.create_session(title="Fixed")
    for p in prompts:
        ctx.prompt(sid, p, label="prompt." + p, timeout=90)
    _record(ctx, sid)
    requests = ctx.mock.main_requests()
    waits = {}
    for p, least in (("p-minute", 2.9), ("p-second", 2.4)):
        mine = [r["at"] for r in requests if isinstance(r["body"], dict) and json.dumps(r["body"]).count(p) and
                not any(later in json.dumps(r["body"]) for later in prompts[prompts.index(p) + 1:])]
        waits[p] = {"requests": len(mine), f"retried after at least {least} s": len(mine) == 2 and mine[1] - mine[0] >= least}
    ctx.rec("llm.retry waits", waits)


def _continuation(token, text=""):
    extra = {"finishReason": "CONTINUATION"}
    if token is not None:
        extra["continuationToken"] = token
    return _candidate(text, **extra)


@scenario("ai270", hold_for_title=0, timeout=300)
def ai270_gemini_continuation_guards(ctx):
    """Gemini's response continuation. A `CONTINUATION` that repeats the token its request was sent with fails the
    step as an incomplete stream (retried, and the retry answers); so do four reconnects in a row that end without a
    new token. A new token resets that count, and an empty token is no token."""
    def stall(token):
        return {"match": f'"continuationToken": "{token}"', "raw": [_candidate("", continuationToken=token)]}
    cases = {
        "p-loop": [{"match": "p-loop", "raw": [_candidate("A"), _continuation("tok-same")]},
                   {"match": '"continuationToken": "tok-same"', "raw": [_continuation("tok-same")]},
                   {"match": "p-loop", "raw": [_candidate("Answered after the repeat.", finishReason="STOP")]}],
        "p-stall": [{"match": "p-stall", "raw": [_continuation("tok-stall")]}] + [stall("tok-stall")] * 4 +
                   [{"match": "p-stall", "raw": [_candidate("Answered after the stall.", finishReason="STOP")]}],
        "p-budget": [{"match": "p-budget", "raw": [_continuation("tok-1")]}] + [stall("tok-1")] * 3 +
                    [{"match": '"continuationToken": "tok-1"', "raw": [_candidate("A", continuationToken="tok-2")]}] +
                    [stall("tok-2")] * 3 +
                    [{"match": '"continuationToken": "tok-2"', "raw": [_candidate("B", finishReason="STOP")]}],
        "p-empty": [{"match": "p-empty", "raw": [_candidate("Partial"), _continuation("")]},
                    {"match": "p-empty", "raw": [_candidate("Answered after the empty token.", finishReason="STOP")]}],
    }
    ctx.set_script([turn for turns in cases.values() for turn in turns])
    ctx.make_project(config_extra=_gemini(ctx))
    ctx.start()
    for p in cases:
        mark = len(ctx.mock.main_requests())
        sid = ctx.create_session(label=f"session.{p}", title=p)
        ctx.prompt(sid, p, label="prompt." + p, timeout=120)
        _status, page = ctx.call(f"messages.{p}", "GET", f"/api/session/{sid}/message", record=False)
        ctx.rec(f"messages.{p}", page)
        ctx.rec(f"llm.tokens.{p}", [r["body"].get("continuationToken") for r in ctx.mock.main_requests()[mark:]
                                    if isinstance(r["body"], dict)])
    durable = {}
    for event in ctx.events():
        aggregate = (event.get("durable") or {}).get("aggregateID")
        if _wire(event) and aggregate:
            durable.setdefault(aggregate, []).append(event)
    ctx.rec("events.durable", [e for items in durable.values() for e in sorted(items, key=lambda e: e["durable"].get("seq", 0))])
