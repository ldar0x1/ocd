"""opencode 2.7.0's sign-in, Copilot and provider settings changes (batch S16 of the 2.7.0 catch-up): the Codex
sign-ins listed first and without "(legacy)"; an OAuth error whose `error_description` is empty; Copilot Auto offered
before the account's model list loads, with a prompt that waits for the list (and the answer when it never comes);
reasoning that can't be turned off (`reasoning_effort: ["disabled"]`); an MCP token refresh that outlives the wait for
it; which package gets a provider's connection settings; OpenAI-compatible entrypoints without a key; and a
provider-executed tool's string result.

Every authorization server, token endpoint and provider is the mock, `mcp227`'s fake or a file on this machine, and
every credential is made up. Provider sign-ins end before any token request."""
import http.client
import json
import threading
import time
import urllib.parse

from parity import copilot
from parity.auth230 import _provider_attempt
from parity.mcp227 import (NAME, _attempt, _attempt_status, _complete, _create, _credentials, _start, _statuses,
                           _wait_status, fake, integration_id)
from parity.plugins import AISDK_PROVIDER, BUN
from parity.registry import scenario


def _callback(ctx, label, url):
    """The browser's redirect to the sign-in's listener: the status and which page it got."""
    target = urllib.parse.urlparse(url)
    conn = http.client.HTTPConnection("127.0.0.1", target.port, timeout=20)
    conn.request("GET", f"{target.path}?{target.query}", headers={"Host": f"{target.hostname}:{target.port}"})
    response = conn.getresponse()
    page = response.read().decode("utf-8", "replace")
    conn.close()
    ctx.rec(label, {"status": response.status, "title": page.partition("<title>")[2].partition("</title>")[0],
                    "pre": page.partition("<pre")[2].partition(">")[2].partition("</pre>")[0]})


@scenario("signin270", timeout=180)
def signin270_openai(ctx):
    """OpenAI's sign-in methods in order with their labels; then the Codex browser sign-in and Sign in with ChatGPT,
    each ended by a pasted redirect and by the browser's whose `error_description` is empty: the attempt fails with
    the error itself."""
    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    ctx.create_session()
    ctx.call("integration.openai", "GET", "/api/integration/openai")
    for method in ("chatgpt-browser", "chatgpt-token-sharing"):
        for paste in (True, False):
            label = f"{method}.{'pasted' if paste else 'browser'}"
            attempt, redirect, state = _provider_attempt(ctx, f"{label}.connect", "openai", method)
            url = f"{redirect}?error=access_denied&error_description=&state={state}"
            if paste:
                _complete(ctx, f"{label}.complete", "openai", attempt, url)
            else:
                _callback(ctx, f"{label}.page", url)
            _attempt_status(ctx, f"{label}.failed", "openai", attempt)


@scenario("signin270", timeout=180)
def signin270_mcp_empty_description(ctx):
    """The same for an MCP server's sign-in, pasted and from the browser, and an error with no description at all."""
    remote = fake()
    _start(ctx, remote)
    _wait_status(ctx, "needs_auth")
    iid = integration_id(remote.url)
    for label, paste, query in (("pasted", True, "error=access_denied&error_description="),
                                ("browser", False, "error=access_denied&error_description="),
                                ("server_error", False, "error=server_error&error_description="),
                                ("bare", False, "error=server_error")):
        attempt, redirect, state = _attempt(ctx, f"{label}.connect", iid)
        url = f"{redirect}?{query}&state={state}"
        if paste:
            _complete(ctx, f"{label}.complete", iid, attempt, url)
        else:
            _callback(ctx, f"{label}.page", url)
        _attempt_status(ctx, f"{label}.failed", iid, attempt)


@scenario("signin270", timeout=240)
def signin270_mcp_late_refresh(ctx):
    """A token endpoint that answers after 45 s: the connection gives up at 30 s with the login kept, and the answer
    that still arrives is saved, so the next connect neither refreshes nor signs in."""
    remote = fake()
    _start(ctx, remote)
    _wait_status(ctx, "needs_auth")
    handler = remote.httpd.RequestHandlerClass
    token = handler.token

    def late(self, form):
        if form.get("grant_type") == "refresh_token":
            time.sleep(45)
        return token(self, form)

    handler.token = late
    try:
        iid = integration_id(remote.url)
        _create(ctx, iid, {"type": "oauth", "methodID": iid, "access": "old", "refresh": "ref-1", "expires": 1,
                           "metadata": {"serverUrl": remote.url, "tokenType": "Bearer", "issuer": remote.base,
                                        "client": {"client_id": "dyn-client", "issuer": remote.base}}})
        ctx.rec("gave.up", _wait_status(ctx, "failed", timeout=60))
        # The endpoint notes a request once it answers.
        with remote.lock:
            ctx.rec("gave.up.before.answer", not remote.token_requests)
        deadline = time.time() + 60
        while time.time() < deadline:
            with remote.lock:
                if remote.token_requests:
                    break
            time.sleep(0.2)
        time.sleep(1.5)
        _credentials(ctx, "credentials", remote)
        ctx.call("connect", "POST", f"/api/experimental/mcp/{NAME}/connect?directory={ctx.project}")
        ctx.rec("connected", _statuses(ctx).get(NAME))
        with remote.lock:
            ctx.rec("token.requests", list(remote.token_requests))
    finally:
        handler.token = token


def _rows(ctx):
    _, _, data = ctx.server.request("GET", "/api/model", headers={"x-opencode-directory": ctx.project})
    return sorted((m for m in (data or {}).get("data", []) if m.get("providerID") == "github-copilot"),
                  key=lambda m: m["id"])


def _listed(ctx, wanted, timeout=60):
    """Waits until the catalog shows exactly the models `wanted` names (a pending Auto shows before the list)."""
    deadline = time.time() + timeout
    while time.time() < deadline and {m["id"] for m in _rows(ctx)} != set(wanted):
        time.sleep(0.2)
    return _rows(ctx)


def _held(ctx, answer):
    """Holds `GET /models` until the returned event is set, then answers it."""
    release = threading.Event()

    def route(handler):
        release.wait(60)
        status, body = answer
        payload = json.dumps(body).encode()
        handler.send_response(status)
        handler.send_header("content-type", "application/json")
        handler.send_header("content-length", str(len(payload)))
        handler.end_headers()
        handler.wfile.write(payload)

    ctx.mock.routes["/models"] = route
    return release


def _models_asked(ctx, timeout=40):
    """The account lookup fails through the dead proxy, with its retries, before the list is asked for."""
    deadline = time.time() + timeout
    while time.time() < deadline:
        with ctx.mock.lock:
            if any(r["path"] == "/models" for r in ctx.mock.requests):
                return
        time.sleep(0.1)


PICK = {"session_token": "pending-token", "expires_at": 4000000000, "selected_model": {"id": "gpt-5.4"}}


def _pending(ctx, answer):
    """An account connected before the project's location boots, whose model list is held: the Auto model it offers
    meanwhile, and a session on it. (An account connected later is not offered Auto until its list loads.)"""
    copilot.setup(ctx, "github-copilot/auto", synced=False)
    ctx.mock.post_routes["/auto"] = lambda body: (200, PICK)
    ctx.set_script([{"text": "Routed."}, {"text": "Again."}])
    release = _held(ctx, answer)
    copilot.connect(ctx)
    deadline = time.time() + 20
    while time.time() < deadline and not any(m["id"] == "auto" for m in _rows(ctx)):
        time.sleep(0.1)
    ctx.rec("pending.auto", [m for m in _rows(ctx) if m["id"] == "auto"])
    sid = ctx.create_session(title="Boot")
    ctx.call("session.model", "POST", f"/api/session/{sid}/model", {"model": {"providerID": "github-copilot", "id": "auto"}})
    _models_asked(ctx)
    return release, sid


@scenario("signin270", hold_for_title=0, timeout=300)
def signin270_copilot_pending(ctx):
    """Copilot Auto while the account's list loads: the model is offered with the standard tiers and a prompt waits for
    the list, then goes to the model the router picks. The list replaces the offered one."""
    release, sid = _pending(ctx, (200, copilot.AUTO_MODELS))
    threading.Timer(2, release.set).start()
    ctx.prompt(sid, "hello", timeout=90)
    ctx.rec("models", _listed(ctx, ["auto"]))
    ctx.prompt(sid, "again", timeout=90)
    ctx.call("messages", "GET", f"/api/session/{sid}/message")
    with ctx.mock.lock:
        ctx.rec("requests", [{"kind": r["kind"], "path": r["path"], "model": (r["body"] or {}).get("model"),
                              "session": {k.lower(): v for k, v in r["headers"].items()}.get("copilot-session-token")}
                             for r in ctx.mock.requests if r["kind"] != "GET"])


@scenario("signin270", hold_for_title=0, timeout=300)
def signin270_copilot_pending_fails(ctx):
    """The same with a list that fails to load: the waiting prompt fails saying so, and Auto is no longer offered."""
    release, sid = _pending(ctx, (403, {"message": "forbidden"}))
    threading.Timer(2, release.set).start()
    ctx.prompt(sid, "hello", timeout=90)
    ctx.call("messages", "GET", f"/api/session/{sid}/message")
    deadline = time.time() + 30
    while time.time() < deadline and any(m["id"] == "auto" for m in _rows(ctx)):
        time.sleep(0.2)
    ctx.rec("auto.offered", any(m["id"] == "auto" for m in _rows(ctx)))


@scenario("signin270", hold_for_title=0, timeout=300)
def signin270_copilot_persistent(ctx):
    """Models whose reasoning can't be turned off (`reasoning_effort` names `disabled`) on each endpoint: their
    variants, and a prompt with each on Responses."""
    remote = copilot._remote
    models = {"object": "list", "data": [
        remote("gpt-5.4", "GPT-5.4", "gpt-5.4", ["/responses"], efforts=["disabled", "low", "high"]),
        remote("mai-code-2", "MAI Code 2", "mai-code", ["/responses"], version="2026-01-15", efforts=["disabled", "high"]),
        remote("gemini-3.5-flash", "Gemini 3.5 Flash", "gemini-3.5-flash", ["/chat/completions"], efforts=["disabled", "high"]),
        remote("claude-sonnet-4.6", "Sonnet", "claude-sonnet-4.6", ["/v1/messages"], efforts=["disabled", "high"], adaptive=True),
    ]}
    copilot.setup(ctx, "github-copilot/gpt-5.4", synced=True, models=models)
    copilot.connect(ctx)
    rows = _listed(ctx, [m["id"] for m in models["data"]])
    ctx.rec("models", rows)
    ctx.set_script([{"text": f"Answer {i}."} for i in range(8)])
    sid = ctx.create_session(title="Boot")
    for model in ("gpt-5.4", "mai-code-2"):
        for variant in next((m.get("variants") or [] for m in rows if m["id"] == model), []):
            label = f"{model}.{variant['id']}"
            ctx.call(f"session.model.{label}", "POST", f"/api/session/{sid}/model",
                     {"model": {"providerID": "github-copilot", "id": model, "variant": variant["id"]}})
            ctx.prompt(sid, label, label=f"prompt.{label}", timeout=90)
    with ctx.mock.lock:
        ctx.rec("requests", [{"path": r["path"], "model": r["body"].get("model"), "reasoning": r["body"].get("reasoning"),
                              "include": r["body"].get("include")} for r in ctx.mock.requests if r["kind"] == "main"])


def _sent(ctx):
    """Each model request: its path, the headers that carry a credential or the caller's, and the body without the
    prompt and tools."""
    out = []
    with ctx.mock.lock:
        for r in ctx.mock.requests:
            if r["kind"] != "main":
                continue
            headers = {k.lower(): v for k, v in r["headers"].items()}
            out.append({"path": r["path"],
                        "headers": {k: v for k, v in headers.items()
                                    if k in ("authorization", "api-key", "x-api-key", "x-goog-api-key")
                                    or k.startswith(("openai-", "x-snowflake"))},
                        "body": {k: v for k, v in (r["body"] or {}).items()
                                 if k not in ("messages", "input", "system", "instructions", "tools")}})
    return out


def _converse(ctx, models):
    sid = ctx.create_session(title="Boot")
    for provider, model in models:
        label = f"{provider}.{model}"
        ctx.call(f"session.model.{label}", "POST", f"/api/session/{sid}/model", {"model": {"providerID": provider, "id": model}})
        ctx.prompt(sid, label, label=f"prompt.{label}", timeout=90)
    ctx.rec("requests", _sent(ctx))


@scenario("signin270", timeout=300)
def signin270_connection_settings(ctx):
    """Providers with their own connection settings and a model on another provider's package: the settings that
    belong to the provider stay out of that model's requests, a custom setting and the model's own still go."""
    base = f"http://127.0.0.1:{ctx.mock.port}/v1"
    compatible = "@opencode/ai/providers/openai-compatible"
    limit = {"limit": {"context": 100000, "output": 4096}}
    foreign = {
        "azure": {"resourceName": "r", "apiVersion": "2026-01-01", "useDeploymentBasedUrls": True},
        "openai": {"organization": "org", "project": "proj"},
        "google-vertex": {"project": "proj", "location": "global"},
        "amazon-bedrock": {"region": "eu-west-1", "profile": "work"},
        "snowflake-cortex": {"account": "acct", "token": "tok"},
        "gitlab": {"instanceUrl": "https://gitlab.example"},
        "cloudflare-ai-gateway": {"accountId": "a", "gatewayId": "g", "gatewayApiKey": "gateway-key"},
        "alibaba": {"workspaceID": "w", "region": "us-east-1"},
    }
    providers = {}
    for provider, settings in foreign.items():
        providers[provider] = {
            "settings": {**settings, "apiKey": "test", "custom_option": "keep"},
            "models": {
                "chat": {"package": compatible, "settings": {"baseURL": base}, **limit},
                "own": {"package": compatible, "settings": {"baseURL": base, **settings}, **limit},
                "responses": {"package": f"{compatible}/responses", "settings": {"baseURL": base}, **limit},
            }}
    ctx.make_project(config_extra={"providers": providers, "model": "openai/chat"})
    ctx.set_script([{"text": f"Answer {i}."} for i in range(40)])
    ctx.start()
    _converse(ctx, [(provider, model) for provider in foreign for model in ("chat", "own", "responses")])


@scenario("signin270", timeout=240)
def signin270_keyless(ctx):
    """OpenAI-compatible and OpenAI entrypoints on a local server without a key: which are available, and their
    requests, sent without authorization."""
    base = f"http://127.0.0.1:{ctx.mock.port}/v1"
    limit = {"limit": {"context": 100000, "output": 4096}}
    packages = {"chat": "openai-compatible", "responses": "openai-compatible/responses",
                "alias": "openai-compatible-responses", "messages": "anthropic", "openai": "openai"}
    providers = {f"local-{name}": {"package": f"@opencode/ai/providers/{package}", "settings": {"baseURL": base},
                                   "models": {"m": limit}} for name, package in packages.items()}
    ctx.make_project(config_extra={"providers": providers, "model": "local-chat/m"})
    ctx.set_script([{"text": f"Answer {i}."} for i in range(10)])
    ctx.start()
    deadline = time.time() + 30
    rows = []
    while time.time() < deadline and len(rows) < len(packages):
        _, _, data = ctx.server.request("GET", "/api/model", headers={"x-opencode-directory": ctx.project})
        rows = sorted([m["providerID"], m["id"], m.get("package")] for m in (data or {}).get("data", [])
                      if m["providerID"].startswith("local-"))
        time.sleep(0.2)
    ctx.rec("models", rows)
    _converse(ctx, [(f"local-{name}", "m") for name in packages])


@scenario("signin270", timeout=240)
def signin270_aisdk_string_result(ctx):
    """An AI SDK package whose provider runs a tool itself: a string result is kept as text, an object as JSON, and both
    go back that way to another model of the provider."""
    ctx.env_extra["OCD_BUN_PATH"] = BUN

    def script(result):
        return [
            {"type": "stream-start", "warnings": []},
            {"type": "tool-call", "toolCallId": "c1", "toolName": "web_search", "input": "{\"query\":\"x\"}", "providerExecuted": True},
            {"type": "tool-result", "toolCallId": "c1", "toolName": "web_search", "result": result, "providerExecuted": True},
            {"type": "text-start", "id": "t"}, {"type": "text-delta", "id": "t", "delta": "Done."}, {"type": "text-end", "id": "t"},
            {"type": "finish", "finishReason": {"unified": "stop", "raw": "stop"},
             "usage": {"inputTokens": {"total": 3}, "outputTokens": {"total": 2}}},
        ]

    models = {name: {"settings": {"script": script(result)}, "limit": {"context": 100000, "output": 4096}}
              for name, result in (("text", "line one\nline two"), ("json", {"hits": 1}))}
    models["next"] = {"settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1"}, "limit": {"context": 100000, "output": 4096}}
    ctx.make_project(config_extra={"model": "fixture/text", "providers": {
        "fixture": {"package": AISDK_PROVIDER, "settings": {"apiKey": "test"}, "models": models}}})
    ctx.set_script([{"text": "Seen."}])
    ctx.start()
    sid = ctx.create_session(title="Boot")
    for model in ("text", "json", "next"):
        ctx.call(f"session.model.{model}", "POST", f"/api/session/{sid}/model", {"model": {"providerID": "fixture", "id": model}})
        ctx.prompt(sid, model, label=f"prompt.{model}")
    ctx.call("messages", "GET", f"/api/session/{sid}/message")
    with ctx.mock.lock:
        ctx.rec("replayed", [m for r in ctx.mock.requests if r["kind"] == "main" for m in r["body"]["messages"]
                             if m["role"] == "assistant"])
