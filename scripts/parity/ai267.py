"""opencode 2.6.7's AI wire (batch S11 of the 2.6.7 catch-up) seen at the mock: Claude's `thinking.display` titles
beta on Anthropic Messages and Bedrock Converse (#74847), Anthropic's `schema_enforcement_failed` stop retried as an
incomplete stream (#74842), Chat Completions history for strict templates and parallel calls that reuse one `index`
(#74387), the Azure OpenAI and Google Vertex decision entry points (#74378), Bedrock's `apiKey: false` (#70736),
provider settings kept off other packages (#74596, #74896) and the catalog kept when models.dev answers with no usable
providers (#74828).

Every provider, decision host and models.dev is the harness's mock on 127.0.0.1; no scenario turns on `machines`."""
import json
import time
import urllib.parse

from parity.ai251 import _chunks, _model, _provider, _switch
from parity.catalog251 import KEYS, _models, _wait_models
from parity.catalog264 import CATALOG_PATH
from parity.identities251 import _token_command
from parity.image import boot_global
from parity.loop import run_prompt
from parity.registry import scenario

BAD_REQUEST = {"status": 400, "body": {"error": {"message": "bad request: nope", "type": "invalid_request_error"}}}


def _wire(event):
    """Events this batch decides: `session.created` carries the binary's version and the instruction hashes follow
    prompt texts other batches port."""
    return event.get("type") not in ("session.created", "session.instructions.updated")


def _requests(ctx, keys=(), headers=()):
    """Each model request's path, the named headers (`present` for those only checked for presence) and body keys."""
    out = []
    for r in ctx.mock.main_requests():
        lower = {k.lower(): v for k, v in r["headers"].items()}
        body = r["body"] if isinstance(r["body"], dict) else {}
        entry = {"path": r["path"]}
        for name in headers:
            if name.startswith("?"):
                entry[name[1:]] = name[1:] in lower
            elif name in lower:
                entry[name] = lower[name]
        entry["body"] = {k: body[k] for k in keys if k in body}
        out.append(entry)
    return out


def _messages(ctx):
    """Each request's conversation messages without the system prompt (other batches port its 2.6.7 text)."""
    return [[m for m in body.get("messages", []) if m.get("role") != "system"]
            for body in (r["body"] for r in ctx.mock.main_requests()) if isinstance(body, dict)]


@scenario("ai267", hold_for_title=0)
def ai267_thinking_titles(ctx):
    """Claude with `thinking: {type: "adaptive", display: "titles"}` sends the `thinking-display-titles-2026-12-01`
    beta (beside the binding beta on Opus 5.6); `summarized` doesn't. Bedrock Converse puts the same betas in the body's
    `anthropic_beta` (its answer is refused, as only the request matters)."""
    base = f"http://127.0.0.1:{ctx.mock.port}"
    titles = {"thinking": {"type": "adaptive", "display": "titles"}}
    cfg = {"model": "anth/claude-opus-5-6", "providers": {
        "anth": {"name": "Anth", "package": "@opencode/ai/providers/anthropic",
                 "settings": {"baseURL": f"{base}/v1", "apiKey": "test"},
                 "models": {"claude-opus-5-6": _model(settings=titles),
                            "claude-opus-4-8": _model(settings=titles),
                            "claude-sonnet-4-5": _model(settings={"thinking": {"type": "adaptive", "display": "summarized"}})}},
        "bed": {"name": "Bed", "package": "@opencode/ai/providers/amazon-bedrock",
                "settings": {"baseURL": base, "apiKey": "test", "region": "us-east-1"},
                "models": {"global.anthropic.claude-opus-5-6": _model(settings=titles),
                           "global.anthropic.claude-opus-4-8": _model(settings=titles)}},
    }}
    ctx.set_script([{"text": "One."}, {"text": "Two."}, {"text": "Three."}, BAD_REQUEST, BAD_REQUEST])
    ctx.make_project(config_extra=cfg)
    ctx.start()
    sid = ctx.create_session(title="Fixed")
    ctx.prompt(sid, "first")
    _switch(ctx, sid, "anth", "claude-opus-4-8", "second", "session.prompt.second")
    _switch(ctx, sid, "anth", "claude-sonnet-4-5", "third", "session.prompt.third")
    _switch(ctx, sid, "bed", "global.anthropic.claude-opus-5-6", "fourth", "session.prompt.fourth")
    _switch(ctx, sid, "bed", "global.anthropic.claude-opus-4-8", "fifth", "session.prompt.fifth")
    requests = _requests(ctx, ("thinking", "additionalModelRequestFields"), ("anthropic-beta",))
    for r in requests:
        fields = r["body"].get("additionalModelRequestFields")
        if fields:
            r["body"]["additionalModelRequestFields"] = {k: fields[k] for k in ("thinking", "anthropic_beta") if k in fields}
    ctx.rec("llm.thinking", requests)


@scenario("ai267", hold_for_title=0)
def ai267_schema_enforcement(ctx):
    """Anthropic stops a tool call with `stop_reason: "schema_enforcement_failed"`: the stream fails as a retryable
    incomplete stream without running the open tool call, and the retry answers."""
    port = ctx.mock.port
    cfg = {"model": "anth/claude-sonnet-4-5", "providers": {"anth": {
        "name": "Anth", "package": "@opencode/ai/providers/anthropic",
        "settings": {"baseURL": f"http://127.0.0.1:{port}/v1", "apiKey": "test"},
        "models": {"claude-sonnet-4-5": _model()}}}}
    failed = {"raw": [
        {"type": "message_start", "message": {"id": "msg_1", "type": "message", "role": "assistant", "model": "m",
                                              "content": [], "usage": {"input_tokens": 5, "output_tokens": 1}}},
        {"type": "content_block_start", "index": 0,
         "content_block": {"type": "tool_use", "id": "toolu_open", "name": "read", "input": {}}},
        {"type": "message_delta", "delta": {"stop_reason": "schema_enforcement_failed"}, "usage": {"output_tokens": 2}},
        {"type": "message_stop"},
    ]}
    ctx.set_script([failed, {"text": "Recovered."}])
    ctx.make_project(config_extra=cfg)
    ctx.start()
    sid = ctx.create_session(title="Fixed")
    ctx.prompt(sid, "hello", timeout=30)
    ctx.call("messages", "GET", f"/api/session/{sid}/message")
    ctx.record_events(filt=_wire)
    ctx.rec("llm.requests", len(ctx.mock.main_requests()))


@scenario("ai267", hold_for_title=0)
def ai267_strict_history(ctx):
    """A Mistral model on an OpenAI-compatible provider (its template needs an assistant turn after a tool and
    alternating roles): a prompt whose request failed before any answer leaves two user messages in a row, which the
    next request merges into one."""
    cfg = {"model": "mis/mistral-small", "providers": _provider(ctx, "mis", "openai-compatible", {"mistral-small": _model()})}
    ctx.set_script([BAD_REQUEST, {"text": "Answered."}])
    ctx.make_project(config_extra=cfg)
    ctx.start()
    sid = ctx.create_session(title="Fixed")
    ctx.prompt(sid, "first")
    ctx.prompt(sid, "second", label="session.prompt.second")
    ctx.rec("llm.messages", _messages(ctx))


@scenario("ai267", hold_for_title=0)
def ai267_parallel_index(ctx):
    """An OpenAI-compatible host streams two parallel read calls at the same `index`, each with its own `id` (as
    Ollama does), the second's arguments split across chunks: both calls run, and the next request replays them."""
    cfg = {"model": "olla/m1", "providers": _provider(ctx, "olla", "openai-compatible", {"m1": _model()})}
    calls = {"raw": _chunks(
        {"role": "assistant", "tool_calls": [{"index": 0, "id": "call_a", "type": "function",
                                              "function": {"name": "read", "arguments": "{\"path\":\"$PROJECT/a.txt\"}"}}]},
        {"tool_calls": [{"index": 0, "id": "call_b", "type": "function",
                         "function": {"name": "read", "arguments": "{\"path\":\""}}]},
        {"tool_calls": [{"index": 0, "function": {"arguments": "$PROJECT/b.txt\"}"}}]},
        finish="tool_calls")}
    ctx.set_script([calls, {"text": "Both read."}])
    ctx.make_project(files={"a.txt": "alpha\n", "b.txt": "beta\n"}, config_extra=cfg)
    ctx.start()
    sid = ctx.create_session(title="Fixed")
    ctx.prompt(sid, "read both", timeout=60)
    ctx.call("messages", "GET", f"/api/session/{sid}/message")
    ctx.record_events(filt=_wire, race_sort=("session.tool.success", "session.tool.failed"))
    ctx.rec("llm.messages", _messages(ctx))


@scenario("ai267", hold_for_title=0)
def ai267_decisions(ctx):
    """POST /generate/decisions on the new `azure/decisions` (deployment URLs: `/deployments/<model>/decisions` with
    `api-version`, the key as `api-key`) and `google-vertex/decisions` (the Interactions base URL, the access token as
    a bearer) entry points."""
    port = ctx.mock.port
    cfg = {"providers": {
        "az": {"name": "Az", "package": "@opencode/ai/providers/azure/decisions",
               "settings": {"baseURL": f"http://127.0.0.1:{port}/openai", "apiKey": "azure-key",
                            "useDeploymentBasedUrls": True},
               "models": {"gpt-6-luna": {"name": "Luna", "type": "decision"}}},
        "vx": {"name": "Vx", "package": "@opencode/ai/providers/google-vertex/decisions",
               "settings": {"baseURL": f"http://127.0.0.1:{port}/v1beta1/projects/p/locations/global",
                            "accessToken": "vertex-token", "project": "p", "location": "global"},
               "models": {"gemini-decision-2": {"name": "Decision", "type": "decision"}}},
    }}
    ctx.mock.media = [
        {"match": "gpt-6-luna", "json": {"model": "gpt-6-luna", "answers": [
            {"type": "choice", "name": "department", "choice": "technical",
             "probabilities": [{"value": "billing", "probability": 0.3}, {"value": "technical", "probability": 0.7}],
             "confidence": 0.7}], "usage": {"input_tokens": 10, "output_tokens": 1, "total_tokens": 11}}},
        {"match": "gemini-decision-2", "json": {"answers": {"department": {
            "type": "choice", "choice": "technical", "probabilities": {"billing": 0.3, "technical": 0.7},
            "confidence": 0.7}}, "usage": {"total_input_tokens": 10, "total_output_tokens": 1, "total_tokens": 11}}},
    ]
    boot_global(ctx, cfg)
    department = {"name": "department", "type": "choice", "instructions": "Which team?",
                  "choices": [{"value": "billing", "description": "Payments"}, {"value": "technical"}]}
    for label, provider, model in [("azure", "az", "gpt-6-luna"), ("vertex", "vx", "gemini-decision-2")]:
        ctx.call(f"decisions.{label}", "POST", "/api/experimental/generate/decisions",
                 {"model": {"providerID": provider, "id": model}, "input": [{"type": "text", "text": "The app crashes."}],
                  "questions": [department]})
    out = []
    for r in ctx.mock.media_requests():
        hdr = {k.lower(): v for k, v in r["headers"].items()
               if k.lower() in ("content-type", "authorization", "api-key", "x-goog-api-key")}
        body = r["body"]
        try:
            body = json.loads(body)
        except (TypeError, ValueError):
            pass
        out.append({"path": r["path"], "headers": hdr, "body": body})
    ctx.rec("media", out)


@scenario("ai267", hold_for_title=0)
def ai267_bedrock_keyless(ctx):
    """A Bedrock provider that names a command identity sends the identity's token as its `authorization`, with no
    SigV4 signature and no bearer token of its own (fixture AWS keys are configured and ignored; the answer is refused,
    as only the request matters). With `auth: "sigv4"` as well, the model fails to load."""
    command, _runs, write = _token_command(ctx, "corp-token")
    base = f"http://127.0.0.1:{ctx.mock.port}"
    keys = {"accessKeyId": "AKIAFIXTURE", "secretAccessKey": "fixture-secret"}
    cfg = {"model": "gw/chat", "identities": {"corp": {"type": "command", "name": "Corp", "command": command}},
           "providers": {
               "gw": {"name": "Gateway", "package": "@opencode/ai/providers/amazon-bedrock", "identity": "corp",
                      "settings": {"baseURL": f"{base}/bedrock", "region": "us-west-2", "credentials": keys},
                      "models": {"chat": _model()}},
               "both": {"name": "Both", "package": "@opencode/ai/providers/amazon-bedrock", "identity": "corp",
                        "settings": {"baseURL": f"{base}/both", "region": "us-west-2", "credentials": keys,
                                     "auth": "sigv4"},
                        "models": {"chat": _model()}},
           }}
    ctx.set_script([BAD_REQUEST, BAD_REQUEST])
    ctx.make_project(config_extra=cfg)
    write()
    ctx.start()
    sid = ctx.create_session(title="Fixed")
    ctx.prompt(sid, "hello")
    _switch(ctx, sid, "both", "chat", "again", "session.prompt.both")
    ctx.rec("llm.auth", _requests(ctx, (), ("authorization", "?x-amz-date", "?x-amz-security-token")))
    _status, body = ctx.call("messages", "GET", f"/api/session/{sid}/message", record=False)
    items = body if isinstance(body, list) else body.get("data", []) if isinstance(body, dict) else []
    errors = [(m.get("info") or m).get("error") for m in items if isinstance(m, dict)]
    ctx.rec("errors", [e for e in errors if e])


@scenario("ai267", hold_for_title=0)
def ai267_settings_isolation(ctx):
    """A provider declared with `canonical: "amazon-bedrock"` on the OpenAI-compatible package keeps `region`,
    `profile` and `auth` out of the request body but still fills `${AWS_REGION}` in a model's base URL; one declared
    with `canonical: "google-vertex"` on the Anthropic package keeps `project` and `location` out. Other settings are
    sent as written."""
    base = f"http://127.0.0.1:{ctx.mock.port}"
    cfg = {"model": "proxy/chat", "providers": {
        "proxy": {"name": "Proxy", "canonical": "amazon-bedrock", "package": "@opencode/ai/providers/openai-compatible",
                  "settings": {"apiKey": "test", "region": "us-east-1", "profile": "work", "auth": "sigv4",
                               "custom_option": "keep"},
                  "models": {"chat": _model(settings={"baseURL": base + "/${AWS_REGION}/v1"})}},
        "garden": {"name": "Garden", "canonical": "google-vertex", "package": "@opencode/ai/providers/anthropic",
                   "settings": {"apiKey": "test", "baseURL": f"{base}/v1", "project": "my-project",
                                "location": "global", "custom_option": "keep"},
                   "models": {"claude-sonnet-4-5": _model()}},
    }}
    ctx.set_script([{"text": "One."}, {"text": "Two."}])
    ctx.make_project(config_extra=cfg)
    ctx.start()
    sid = ctx.create_session(title="Fixed")
    ctx.prompt(sid, "first")
    _switch(ctx, sid, "garden", "claude-sonnet-4-5", "second", "session.prompt.second")
    keys = ("region", "profile", "auth", "credentials", "project", "location", "custom_option")
    ctx.rec("llm.settings", _requests(ctx, keys))


@scenario("ai267", timeout=240)
def ai267_empty_catalog(ctx):
    """models.dev answers with an error object, which normalizes to no providers: the catalog stays the bundled one
    (the providers with keys keep their models), and nothing is cached, so a restart lists them too."""
    ctx.set_script([])
    ctx.make_project()
    ctx.mock.routes[CATALOG_PATH] = (200, json.dumps({"error": "unavailable"}), {"etag": 'W/"broken"'})
    ctx.env_extra.update(KEYS)
    ctx.env_extra["OPENCODE_DISABLE_MODELS_FETCH"] = "0"
    ctx.env_extra["OPENCODE_MODELS_URL"] = f"http://127.0.0.1:{ctx.mock.port}"

    def fetched():
        return sum(1 for r in ctx.mock.requests if r["path"] == CATALOG_PATH)

    def providers(label):
        _wait_models(ctx, lambda models: any(m.get("providerID") == "openai" for m in models), timeout=20)
        models = _models(ctx, label, record=False)
        ctx.rec(label, sorted({m.get("providerID") for m in models if m.get("providerID") in
                               ("openai", "anthropic", "google", "xai", "deepseek")}))

    for boot in ("first", "restart"):
        before = fetched()
        ctx.start()
        ctx.booted()
        deadline = time.time() + 30
        while time.time() < deadline and fetched() == before:
            time.sleep(0.5)
        time.sleep(3)
        ctx.rec(f"{boot}.fetched", fetched() > before)
        providers(f"{boot}.providers")
        q = urllib.parse.quote(ctx.project)
        status, _ = ctx.call(f"{boot}.model.status", "GET", f"/api/model?directory={q}", record=False)
        ctx.rec(f"{boot}.status", status)
        ctx.stop()
