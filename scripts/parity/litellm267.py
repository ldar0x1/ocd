"""opencode 2.6.7's LiteLLM changes (batch S12 of the 2.6.7 catch-up): discovered models filled in from models.dev by
their exposed name or the model the proxy sends them to (#74424), the reasoning efforts and default LiteLLM declares
in `/v1/model/info` (#69752), a browser sign-in bound to the proxy that issued it (the default-on part of #71623), and
the opt-in `litellm_gateways` (#71623): each provider config declares with `canonical: "litellm"` is a named gateway
with its own sign-in, discovery and catalog.

The proxies are `litellm251.Proxy` stand-ins on 127.0.0.1, on ports chosen once per suite run, so both binaries see
the same URLs; chat requests they forward to the suite's mock model, and the "browser" is urllib following the
proxy's authorize redirect. models.dev is the catalog each binary bundles. `litellm_gateways` is turned on by naming
it in `OPENCODE_FLAGS`; no scenario turns on `machines`."""
import json
import os
import time
import urllib.error
import urllib.parse
import urllib.request

from parity.litellm251 import UNSET, Proxy
from parity.mcp227 import _attempt_status
from parity.registry import scenario

MOCK = lambda ctx: {"name": "Mock", "package": "@opencode/ai/providers/openai-compatible",  # noqa: E731
                    "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1", "apiKey": "test"},
                    "models": {"m1": {"name": "Mock One", "limit": {"context": 100000, "output": 4096}}}}
# What the catalog rows are compared by: everything a model says, but not `time`, whose release date stands for
# models.dev's and is the same either way.
FIELDS = ("id", "providerID", "modelID", "name", "family", "capabilities", "limit", "cost", "status", "variants",
          "settings", "compatibility")


def _q(ctx):
    return urllib.parse.quote(ctx.project)


def _rows(ctx, path):
    _, body = ctx.call("rows", "GET", f"{path}?directory={_q(ctx)}", record=False)
    data = body.get("data", body) if isinstance(body, dict) else body
    return [row for row in data or [] if isinstance(row, dict)]


def _integrations(ctx, label, ids):
    ctx.rec(label, [row for row in _rows(ctx, "/api/integration") if row.get("id") in ids])


def _models(ctx, label, provider):
    rows = [row for row in _rows(ctx, "/api/model") if row.get("providerID") == provider]
    ctx.rec(label, sorted(({k: row.get(k) for k in FIELDS if k in row} for row in rows), key=lambda row: row.get("id")))


def _providers(ctx, label, ids):
    ctx.rec(label, [row for row in _rows(ctx, "/api/provider") if row.get("id") in ids])


def _until(ctx, pred, timeout=30):
    """Waits (unrecorded) until `pred` holds for the model list: discovery runs in the background."""
    deadline = time.time() + timeout
    while time.time() < deadline:
        if pred(_rows(ctx, "/api/model")):
            return
        time.sleep(0.2)


def _count(provider, n):
    return lambda rows: len([row for row in rows if row.get("providerID") == provider]) >= n


def _prompt(ctx, label, provider, model):
    sid = ctx.create_session(label=f"{label}.session", title=label, model={"providerID": provider, "id": model})
    ctx.prompt(sid, "hi", label=f"{label}.prompt")
    _, data = ctx.call(label, "GET", f"/api/session/{sid}/message", record=False)
    messages = (data or {}).get("data", []) if isinstance(data, dict) else []
    ctx.rec(f"{label}.messages", [{"type": m.get("type"), "error": m.get("error"),
                                   "text": "".join(p.get("text", "") for p in m.get("content") or [] if p.get("type") == "text")}
                                  for m in messages if m.get("type") != "user"])


def _sign_in(ctx, label, iid, proxy):
    """The browser sign-in of `iid`: the attempt (by shape), the listener's page and the finished attempt."""
    status, data = ctx.call(label, "POST", f"/api/integration/{iid}/connect/oauth", {"methodID": "browser"}, record=False)
    attempt = (data or {}).get("data", data) if isinstance(data, dict) else {}
    if not isinstance(attempt, dict) or "url" not in attempt:
        ctx.rec(label, {"status": status, "body": data})
        return
    url = urllib.parse.urlparse(attempt["url"])
    query = dict(urllib.parse.parse_qsl(url.query))
    shown = dict(attempt)
    shown["url"] = {"endpoint": f"{url.scheme}://{url.hostname}:<proxy>{url.path}", "params": list(query),
                    "resource": query.get("resource") == proxy.base}
    shown.pop("attemptID", None)
    ctx.rec(label, {"status": status, "body": shown})
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(attempt["url"], timeout=20) as response:
            page_status = response.status
    except urllib.error.HTTPError as e:
        page_status = e.code
    ctx.rec(f"{label}.browser", page_status)
    _attempt_status(ctx, f"{label}.attempt", iid, attempt)


def _requests(ctx, label, proxy):
    """What a proxy got: each request's method, path and Authorization."""
    with proxy.lock:
        ctx.rec(label, [{k: r.get(k) for k in ("method", "path", "authorization")} for r in proxy.requests])


@scenario("litellm267", timeout=180)
def litellm267_models_dev(ctx):
    """#74424: a key connection's models, each found on models.dev by the model LiteLLM sends it to, a `base_model`,
    or its exposed name, and LiteLLM's own limits, tools and prices kept ahead of it. A models.dev embedding model
    is left out unless config lists it, and a model nobody describes keeps tools off."""
    info = {"data": [
        {"model_name": "openai/gpt-6-astra", "litellm_params": {"model": "openai/gpt-6-astra"}, "model_info": {"mode": "chat"}},
        {"model_name": "team-sonnet", "litellm_params": {"model": "anthropic/claude-sonnet-4-6"}, "model_info": {"mode": "chat"}},
        {"model_name": "azure-claude", "litellm_params": {"model": "azure/my-claude-deployment", "base_model": "claude-sonnet-4-6"},
         "model_info": {"mode": "chat"}},
        {"model_name": "anthropic/claude-sonnet-4-6", "litellm_params": {"model": "openai/gpt-6-astra"}, "model_info": {"mode": "chat"}},
        {"model_name": "rich-gpt", "litellm_params": {"model": "openai/gpt-6-astra"}, "model_info": {
            "mode": "chat", "max_input_tokens": 200000, "max_output_tokens": 64000, "supports_function_calling": False,
            "supports_vision": False, "supports_pdf_input": False, "supports_reasoning": False,
            "input_cost_per_token": 0.000003, "output_cost_per_token": 0.000015}},
        {"model_name": "text-embedding-3-small", "litellm_params": {"model": "openai/text-embedding-3-small"}, "model_info": {"mode": "chat"}},
        {"model_name": "text-embedding-3-large", "litellm_params": {"model": "openai/text-embedding-3-large"}, "model_info": {"mode": "chat"}},
        {"model_name": "bare-custom", "litellm_params": {"model": "openai/bare-custom"}, "model_info": {"mode": "chat"}},
    ]}
    proxy = Proxy(ctx.mock.port, info=info)
    try:
        ctx.set_script([])
        ctx.env_extra.update(UNSET)
        ctx.make_project(config_extra={"providers": {"mock": MOCK(ctx), "litellm": {
            "settings": {"baseURL": proxy.base, "apiKey": "sk-key"},
            "models": {"text-embedding-3-large": {"name": "Configured embedding", "limit": {"context": 4096}}}}}})
        ctx.start()
        ctx.create_session()
        _until(ctx, _count("litellm", 7))
        ctx.settle(f"/api/model?directory={_q(ctx)}")
        _models(ctx, "models", "litellm")
    finally:
        proxy.close()


def _declared(name, **extra):
    return {"model_name": name, "litellm_params": {"model": f"openai/{name}"},
            "model_info": {"mode": "chat", "supports_reasoning": True, **extra}}


@scenario("litellm267", timeout=180)
def litellm267_reasoning_efforts(ctx):
    """#69752: the efforts LiteLLM declares (`reasoning_effort_levels`, without `default`, deduplicated) and its
    `default_reasoning_effort` as the model's default when it is offered; across deployments of one name only the
    efforts all of them declare, none when only some declare theirs, and a default only when all agree. Declared
    efforts win over models.dev's and imply reasoning support; a configured `reasoningEffort` wins over the default."""
    gpt = lambda name, **info: {"model_name": name, "litellm_params": {"model": "openai/gpt-6-astra"},  # noqa: E731
                                "model_info": {"mode": "chat", **info}}
    info = {"data": [
        _declared("exact", reasoning_effort_levels=["off", "low", "high", "xhigh"], default_reasoning_effort="high"),
        _declared("ladder", reasoning_effort_levels=["low", "high", "max"]),
        _declared("repeated", reasoning_effort_levels=["high", "low", "high"]),
        _declared("empty", reasoning_effort_levels=[]),
        _declared("filtered", reasoning_effort_levels=["default", "low"]),
        _declared("defaultOnly", default_reasoning_effort="high"),
        _declared("xhighDefault", default_reasoning_effort="xhigh"),
        _declared("defaultDefault", default_reasoning_effort="default"),
        _declared("unreported", supports_reasoning=None, reasoning_effort_levels=["low", "high"]),
        _declared("plain"),
        _declared("shared", reasoning_effort_levels=["low", "high", "xhigh"]),
        _declared("shared", reasoning_effort_levels=["low", "high"]),
        _declared("disjoint", reasoning_effort_levels=["low"]),
        _declared("disjoint", reasoning_effort_levels=["xhigh"]),
        _declared("partial", reasoning_effort_levels=["low", "high"]),
        _declared("partial"),
        _declared("agreed", reasoning_effort_levels=["low", "high"], default_reasoning_effort="high"),
        _declared("agreed", reasoning_effort_levels=["high", "low"], default_reasoning_effort="high"),
        _declared("conflicted", reasoning_effort_levels=["low", "high"], default_reasoning_effort="high"),
        _declared("conflicted", reasoning_effort_levels=["low", "high"], default_reasoning_effort="low"),
        _declared("configured", reasoning_effort_levels=["off", "low", "high"], default_reasoning_effort="high"),
        gpt("declared-gpt", supports_reasoning=True, reasoning_effort_levels=["off", "low"], default_reasoning_effort="off"),
        gpt("partial-gpt", supports_reasoning=True),
        gpt("partial-gpt", supports_reasoning=True, reasoning_effort_levels=["low", "high"]),
        gpt("default-gpt", default_reasoning_effort="high"),
        gpt("rejected-default-gpt", default_reasoning_effort="minimal"),
    ]}
    proxy = Proxy(ctx.mock.port, info=info)
    try:
        ctx.set_script([])
        ctx.env_extra.update(UNSET)
        ctx.make_project(config_extra={"providers": {"mock": MOCK(ctx), "litellm": {
            "settings": {"baseURL": proxy.base, "apiKey": "sk-key"},
            "models": {"configured": {"settings": {"reasoningEffort": "low"}}}}}})
        ctx.start()
        ctx.create_session()
        _until(ctx, _count("litellm", 20))
        ctx.settle(f"/api/model?directory={_q(ctx)}")
        rows = [row for row in _rows(ctx, "/api/model") if row.get("providerID") == "litellm"]
        ctx.rec("efforts", sorted(({"id": row.get("id"), "variants": row.get("variants"), "settings": row.get("settings")}
                                   for row in rows), key=lambda row: row["id"]))
    finally:
        proxy.close()


@scenario("litellm267", timeout=240)
def litellm267_moved_proxy(ctx):
    """The default-on part of #71623: a browser sign-in made for the configured proxy, then the config pointing
    `litellm` at another proxy. The connection asks to sign in again (`needs_auth`), the discovered models go, a
    prompt to a configured model fails asking for the sign-in, and the other proxy never gets the issued key."""
    first = Proxy(ctx.mock.port)
    other = Proxy(ctx.mock.port, name="litellm267_other")
    try:
        ctx.set_script([{"text": "signed in"}])
        ctx.env_extra.update(UNSET)
        config = lambda base: {"providers": {"mock": MOCK(ctx), "litellm": {  # noqa: E731
            "settings": {"baseURL": base}, "models": {"pinned": {"name": "Pinned"}}}}}
        ctx.make_project(config_extra=config(first.base))
        ctx.start()
        ctx.create_session()
        ctx.settle(f"/api/integration?directory={_q(ctx)}")
        _sign_in(ctx, "connect", "litellm", first)
        _until(ctx, _count("litellm", 4))
        ctx.settle(f"/api/model?directory={_q(ctx)}")
        _integrations(ctx, "integration.signed_in", ("litellm",))
        _prompt(ctx, "first", "litellm", "stub-chat")
        ctx.stop()

        cfg = json.loads(open(os.path.join(ctx.project, "opencode.json")).read())
        cfg["providers"]["litellm"]["settings"]["baseURL"] = other.base
        with open(os.path.join(ctx.project, "opencode.json"), "w") as f:
            f.write(json.dumps(cfg, indent=2))
        ctx.start()
        ctx.create_session(label="session.moved")
        ctx.settle(f"/api/integration?directory={_q(ctx)}")
        ctx.settle(f"/api/model?directory={_q(ctx)}")
        _integrations(ctx, "integration.moved", ("litellm",))
        _models(ctx, "models.moved", "litellm")
        _prompt(ctx, "moved", "litellm", "pinned")
        _requests(ctx, "other.requests", other)
    finally:
        first.close()
        other.close()


def _gateways(ctx, staging, production):
    return {"providers": {
        "mock": MOCK(ctx),
        "staging": {"canonical": "litellm", "settings": {"baseURL": staging.base}},
        "production": {"canonical": "litellm", "settings": {"baseURL": production.base}, "models": {"pinned": {}}}}}


@scenario("litellm267", timeout=120)
def litellm267_gateways_off(ctx):
    """Without `litellm_gateways`: in 2.6.7 (a release build) providers config gives `canonical: "litellm"` are ordinary
    providers, connected by config's own key method, and no gateway proxy is asked for its models. 2.7.0 has no such
    flag, so both are gateways here too (see `litellm270`)."""
    staging = Proxy(ctx.mock.port)
    production = Proxy(ctx.mock.port, name="litellm267_other")
    try:
        ctx.set_script([])
        ctx.env_extra.update(UNSET)
        ctx.make_project(config_extra=_gateways(ctx, staging, production))
        ctx.start()
        ctx.create_session()
        ctx.settle(f"/api/integration?directory={_q(ctx)}")
        _integrations(ctx, "integration", ("litellm", "staging", "production"))
        _providers(ctx, "providers", ("staging", "production"))
        _models(ctx, "models.production", "production")
        _requests(ctx, "staging.requests", staging)
        _requests(ctx, "production.requests", production)
    finally:
        staging.close()
        production.close()


@scenario("litellm267", timeout=300)
def litellm267_gateways(ctx):
    """`OPENCODE_FLAGS=litellm_gateways` (#71623): two named gateways, each its own integration (its browser sign-in
    and key, named after it, without LiteLLM's env variables) beside the built-in one. Signing in to `staging` gives
    it its proxy's models only; a prompt goes to its proxy with its key; `production` stays signed out; removing the
    sign-in revokes it at `staging`'s proxy alone and its models go."""
    staging = Proxy(ctx.mock.port, info={"data": [{"model_name": "shared"}, {"model_name": "stage-only"}]}, generation=10)
    production = Proxy(ctx.mock.port, name="litellm267_other", info={"data": [{"model_name": "shared"}]})
    try:
        ctx.set_script([{"text": "from staging"}])
        ctx.env_extra.update({"OPENCODE_FLAGS": "litellm_gateways", **UNSET})
        ctx.make_project(config_extra=_gateways(ctx, staging, production))
        ctx.start()
        ctx.create_session()
        ctx.settle(f"/api/integration?directory={_q(ctx)}")
        _integrations(ctx, "integration.before", ("litellm", "staging", "production"))
        _providers(ctx, "providers.before", ("staging", "production"))
        _sign_in(ctx, "connect", "staging", staging)
        _until(ctx, _count("staging", 2))
        ctx.settle(f"/api/model?directory={_q(ctx)}")
        _integrations(ctx, "integration.after", ("staging", "production"))
        _providers(ctx, "providers.after", ("staging", "production"))
        _models(ctx, "models.staging", "staging")
        _models(ctx, "models.production", "production")
        _prompt(ctx, "staging", "staging", "shared")
        _requests(ctx, "staging.requests", staging)
        _requests(ctx, "production.requests", production)
        _, body = ctx.call("integration", "GET", f"/api/integration/staging?directory={_q(ctx)}", record=False)
        connections = ((body or {}).get("data") or {}).get("connections") or [] if isinstance(body, dict) else []
        credential = next((c for c in connections if c.get("type") == "credential"), None)
        # Credentials are removed through the global config location's registry, and a sign-in method revokes only
        # once that location's plugins have registered it: boot it first.
        glob = os.path.join(ctx.state, "config", "opencode")
        for _ in range(2):
            ctx.call("global", "GET", f"/api/integration?directory={urllib.parse.quote(glob)}", record=False,
                     headers={"x-opencode-directory": glob})
            time.sleep(1)
        if credential:
            ctx.call("remove", "DELETE", f"/api/credential/{credential['id']}")
        _until(ctx, lambda rows: not _count("staging", 1)(rows))
        ctx.settle(f"/api/model?directory={_q(ctx)}")
        with staging.lock, production.lock:
            ctx.rec("revoked", {"staging": list(staging.revoked), "production": list(production.revoked)})
        _models(ctx, "models.removed", "staging")
    finally:
        staging.close()
        production.close()
