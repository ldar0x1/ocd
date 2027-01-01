"""opencode 2.7.0's catalog (batch S13 of the 2.7.0 catch-up; #77052, #77087, #75357, #76283, #77073, #76508): the
compiled catalog the 2.7.0 binary embeds with the provider plugins over it (a model without per-token prices has
`cost: []`, the tool-list changes each route can apply, Claude's 1M windows capped on `input` with the reply's room
kept in `context`, Sol and Terra at 500k on every provider, MiniMax's effort values as variants, each model on the
package of its type); signed out, only the models priced at nothing; a catalog from a mock models.dev cached under
`models-dev:v11` with the `v10` rows freed (a provider's default package from its chat models, ties, the URL that
goes with it); and the config's provider and model overlay (a model of another type on the entrypoint for its type,
a canonical followed through a chain, a provider pointed at another canonical starting again).

Every fetch goes to the harness's mock: `OPENCODE_MODELS_URL` names it, and the dead proxy stays in front of
everything else. No scenario sends a prompt, and none turns on `machines`."""
import hashlib
import json
import re
import sqlite3
import time
import urllib.parse

from parity.artifact import database
from parity.catalog251 import KEYS, _fetches, _kv_rows, _models, _snapshot, _wait_models
from parity.catalog264 import CATALOG_PATH, ROW, _hash_of
from parity.registry import scenario

OTHER_TYPES = ("decision", "embedding", "image", "realtime", "speech", "transcription", "video")
SOL_TERRA = re.compile(r"(?:^|[/.])gpt-\d+(?:\.\d+)?-(sol|terra)\b")
# No `AZURE_RESOURCE_NAME`: upstream's Azure plugin writes the resource it names into the provider's and each model's
# listed settings (`resourceName`, the base URL's `${AZURE_RESOURCE_NAME}` filled in); ocd lists them as the catalog
# has them and fills the URL in when it resolves a model. That difference is older than 2.7.0 (`azure.ts` is the same
# in 2.6.7) and would hide everything else about Azure here.
BUNDLED_KEYS = {**KEYS, "AZURE_API_KEY": "test", "OPENCODE_API_KEY": "test", "OPENROUTER_API_KEY": "test",
                "MINIMAX_API_KEY": "test"}


def _plain(value):
    """Whole floats as integers, so `1` and `1.0` hash alike."""
    if isinstance(value, float) and value.is_integer():
        return int(value)
    if isinstance(value, list):
        return [_plain(v) for v in value]
    if isinstance(value, dict):
        return {k: _plain(v) for k, v in value.items()}
    return value


def _digest(value):
    return hashlib.sha256(json.dumps(_plain(value), sort_keys=True, ensure_ascii=False).encode()).hexdigest()[:16]


def _typed(ctx, types):
    """`GET /api/model?types=…`: the enabled models of the given types, by provider and ID."""
    q = urllib.parse.quote(ctx.project)
    query = "".join(f"&types={t}" for t in types)
    _, body = ctx.call("typed", "GET", f"/api/model?directory={q}{query}", record=False)
    data = body.get("data", body) if isinstance(body, dict) else body
    return sorted(data, key=lambda m: (m.get("providerID", ""), m.get("id", ""))) if isinstance(data, list) else []


def _providers(ctx):
    q = urllib.parse.quote(ctx.project)
    _, body = ctx.call("provider", "GET", f"/api/provider?directory={q}", record=False)
    data = body.get("data", body) if isinstance(body, dict) else body
    return sorted(data, key=lambda p: p.get("id", "")) if isinstance(data, list) else []


def _route(m):
    """What a model runs on: its package and base URL."""
    return {"model": f"{m.get('providerID')}/{m.get('id')}", "type": m.get("type"), "package": m.get("package"),
            "baseURL": (m.get("settings") or {}).get("baseURL")}


def _by_provider(models):
    """Per provider: how many models, how many unpriced (`cost: []`), how many free (priced, no input price), how
    many list tool updates, and a digest of the whole list."""
    out = {}
    for m in models:
        out.setdefault(m.get("providerID"), []).append(m)
    return {pid: {"count": len(items),
                  "unpriced": sum(1 for m in items if m.get("cost") == []),
                  "free": sum(1 for m in items if m.get("cost") and all(c.get("input") == 0 for c in m["cost"])),
                  "toolUpdates": sum(1 for m in items if "supportsToolUpdates" in (m.get("compatibility") or {})),
                  "digest": _digest(items)}
            for pid, items in sorted(out.items())}


def _is_free(m):
    return bool(m.get("cost")) and all(c.get("input") == 0 for c in m["cost"])


@scenario("catalog270", timeout=300)
def catalog270_bundled(ctx):
    """The compiled catalog the 2.7.0 binary embeds, with keys for ten providers: each provider's package and URL;
    per provider the number of models, unpriced ones, free ones, ones listing tool updates, and a digest of its
    whole list; then the models 2.7.0 changes: Claude's (input capped at 432k, context `input + output`), Sol and
    Terra on every provider (500k from 6.1), MiniMax's variants, the tool updates each route lists, the chat models
    without prices, and the models of the other types with the package each runs on."""
    ctx.set_script([])
    ctx.make_project()
    ctx.env_extra.update(BUNDLED_KEYS)
    ctx.start()
    ctx.booted()
    wanted = {"anthropic", "azure", "minimax", "openai", "opencode", "openrouter"}
    ctx.rec("bundled.ready", _wait_models(ctx, lambda models: wanted <= {m.get("providerID") for m in models}))
    ctx.rec("bundled.provider", _providers(ctx))
    models = _models(ctx, "bundled.model", record=False)
    ctx.rec("bundled.chat", _by_provider(models))
    ctx.rec("bundled.claude", [{"model": f"{m['providerID']}/{m['id']}", "limit": m.get("limit")} for m in models
                               if (m.get("family") or "").startswith("claude") and (m.get("limit") or {}).get("input")])
    ctx.rec("bundled.sol-terra", [{"model": f"{m['providerID']}/{m['id']}", "modelID": m.get("modelID"),
                                   "limit": m.get("limit")} for m in models
                                  if SOL_TERRA.search(m.get("modelID") or "") or SOL_TERRA.search(m.get("id") or "")])
    ctx.rec("bundled.minimax", [{"model": f"{m['providerID']}/{m['id']}", "package": m.get("package"),
                                 "variants": m.get("variants")} for m in models
                                if (m.get("providerID") or "").startswith("minimax")])
    ctx.rec("bundled.tool-updates", sorted(
        f"{m['providerID']}/{m['id']}={','.join(m['compatibility']['supportsToolUpdates'])}" for m in models
        if "supportsToolUpdates" in (m.get("compatibility") or {}) and m.get("providerID") != "openrouter"))
    ctx.rec("bundled.unpriced-chat", sorted(f"{m['providerID']}/{m['id']}" for m in models if m.get("cost") == []))
    other = _typed(ctx, OTHER_TYPES)
    by_type = {}
    for m in other:
        by_type.setdefault(m.get("type"), []).append(m)
    ctx.rec("bundled.other", {kind: _by_provider(items) for kind, items in sorted(by_type.items())})
    ctx.rec("bundled.other.routes", [{**_route(m), "cost": m.get("cost")} for m in other
                                     if m.get("providerID") in ("opencode", "minimax", "openai")])
    ctx.call("bundled.default", "GET", f"/api/model/default?directory={urllib.parse.quote(ctx.project)}")


@scenario("catalog270", timeout=300)
def catalog270_signed_out(ctx):
    """The bundled catalog without a key for anything: OpenCode's models priced at nothing are the ones listed (the
    image, video, speech and transcription models have no prices, so they are off; the free decision model stays),
    and the default. Then `OPENCODE_DISABLE_FREE_MODELS=1`: nothing of OpenCode's is left."""
    ctx.set_script([])
    ctx.make_project(config={"providers": {}})
    for flag in (None, "1"):
        label = "free-off" if flag else "signed-out"
        if flag:
            ctx.env_extra["OPENCODE_DISABLE_FREE_MODELS"] = flag
        ctx.start()
        ctx.booted()
        # With the free models off, LM Studio's are what is left; either binary may list nothing for a moment before.
        expected = "lmstudio" if flag else "opencode"
        _wait_models(ctx, lambda models: any(m.get("providerID") == expected for m in models), timeout=30)
        models = _models(ctx, f"{label}.model", record=False)
        ctx.rec(f"{label}.chat", [{"model": f"{m['providerID']}/{m['id']}", "free": _is_free(m), "cost": m.get("cost")}
                                  for m in models])
        ctx.rec(f"{label}.other", [{**_route(m), "cost": m.get("cost")} for m in _typed(ctx, OTHER_TYPES)])
        ctx.call(f"{label}.default", "GET", f"/api/model/default?directory={urllib.parse.quote(ctx.project)}")
        ctx.stop()


def _model(mid, kind="chat", **extra):
    return {"id": mid, "type": kind, "name": mid, "release_date": "2026-01-01",
            "modalities": {"input": ["text"], "output": ["text"]},
            "capabilities": {"tools": {"supported": True}, "reasoning": {"supported": False}},
            "limit": {"context": 128000, "output": 8192}, **extra}


def _api(package, url=None):
    return {"sdk": {"opencodeai": package}, **({"base_url": url} if url else {})}


def _chat(mid, protocol, package, url=None, **extra):
    return _model(mid, api={protocol: _api(package, url)}, **extra)


def _image(mid, package, url=None):
    return _model(mid, "image", modalities={"input": ["text"], "output": ["image"]}, api={"images": _api(package, url)})


def _catalog270():
    """A catalog of small providers, one per rule 2.7.0 changes:

    - `pictures`: one chat model against three image models; the chat package is the default, with its URL.
    - `studio`: no chat model, so every packaged model counts and the commonest package wins.
    - `tied`: four chat packages once each; the name decides, and that package's URL is the provider's.
    - `openai`: the provider's own package wins a tie over a name that sorts first.
    - `cloud`: a model without a URL; the package that builds its own URL wins the tie, and the provider has none.
    - `urls`: two URLs once each on the default package; the name decides.
    - `prices`: unpriced models (no cost, priced per image, a mode priced per character over a priced base, a dated
      multiplier on an unpriced one).
    - `tools`: `capabilities.tools.updates` as a list (known names once each) and as anything else (none).
    - `opencode`: OpenCode's own provider with a free, an output-only, an unpriced and a paid chat model, a free
      decision model and an unpriced image model, for the signed-out rule."""
    compatible = "@opencode/ai/providers/openai-compatible"
    responses = "@opencode/ai/providers/openai/responses"
    priced = {"text": {"input": {"price": 2, "overrides": [{"when": {"context": {"gt": 200000}}, "price": 4}]},
                       "output": {"price": 10}}}
    flex = {"tools": {"supported": True}, "reasoning": {"supported": False}, "service_tier": ["flex"]}

    def updates(value):
        return {"responses": {"base_url": "https://api.tools.test/v1", "sdk": {"opencodeai": responses},
                              "capabilities": {"tools": {"updates": value}}}}

    def zen(mid, cost=None, **extra):
        return _chat(mid, "chat-completions", compatible, "https://zen.test/v1", **({"cost": cost} if cost else {}),
                     **extra)

    def text(price_in, price_out):
        return {"text": {"input": {"price": price_in}, "output": {"price": price_out}}}

    return {
        "pictures": {"id": "pictures", "name": "Pictures", "env": ["PICTURES_KEY"], "models": {
            "draw-1": _image("draw-1", f"{compatible}/images", "https://img.pictures.test/v1"),
            "draw-2": _image("draw-2", f"{compatible}/images", "https://img.pictures.test/v1"),
            "draw-3": _image("draw-3", f"{compatible}/images", "https://img.pictures.test/v1"),
            "talk": _chat("talk", "chat-completions", compatible, "https://chat.pictures.test/v1")}},
        "studio": {"id": "studio", "name": "Studio", "env": ["STUDIO_KEY"], "models": {
            "paint-1": _image("paint-1", f"{compatible}/images", "https://a.studio.test/v1"),
            "paint-2": _image("paint-2", "@opencode/ai/providers/openai/images", "https://b.studio.test/v1"),
            "paint-3": _image("paint-3", "@opencode/ai/providers/openai/images", "https://c.studio.test/v1")}},
        "tied": {"id": "tied", "name": "Tied", "env": ["TIED_KEY"], "models": {
            "t-responses": _chat("t-responses", "responses", responses, "https://api.tied.test/v1"),
            "t-chat": _chat("t-chat", "chat-completions", "@opencode/ai/providers/openai/chat",
                            "https://api.tied.test/v1"),
            "t-compatible": _chat("t-compatible", "chat-completions", compatible, "https://open.tied.test/v1"),
            "t-messages": _chat("t-messages", "messages", "@opencode/ai/providers/anthropic",
                                "https://claude.tied.test/v1")}},
        "openai": {"id": "openai", "name": "OpenAI", "env": ["OPENAI_API_KEY"], "models": {
            "o-messages": _chat("o-messages", "messages", "@opencode/ai/providers/anthropic",
                                "https://api.openai.test/v1"),
            "o-responses": _chat("o-responses", "responses", responses, "https://api.openai.test/v1")}},
        "cloud": {"id": "cloud", "name": "Cloud", "env": ["CLOUD_KEY"], "models": {
            "c-messages": _chat("c-messages", "messages", "@opencode/ai/providers/anthropic",
                                "https://claude.cloud.test/v1"),
            "c-converse": _chat("c-converse", "converse", "@opencode/ai/providers/amazon-bedrock")}},
        "urls": {"id": "urls", "name": "Urls", "env": ["URLS_KEY"], "models": {
            "u-b": _chat("u-b", "chat-completions", compatible, "https://b.urls.test/v1"),
            "u-a": _chat("u-a", "chat-completions", compatible, "https://a.urls.test/v1")}},
        "prices": {"id": "prices", "name": "Prices", "env": ["PRICES_KEY"], "models": {
            "none": _chat("none", "responses", responses, "https://api.prices.test/v1"),
            "per-image": _chat("per-image", "responses", responses, "https://api.prices.test/v1",
                               cost={"image": {"output": {"price": 0.04}}}, capabilities=flex),
            "modes": _chat("modes", "responses", responses, "https://api.prices.test/v1", cost=priced,
                           experimental={"modes": {
                               "audio": {"cost": {"text": {"input": {"unit": "character", "price": 3}}}},
                               "cheap": {"cost": text(1, 2)}}}),
            "dated": _chat("dated", "responses", responses, "https://api.prices.test/v1", capabilities=flex,
                           cost={"image": {"output": {"price": 0.04}},
                                 "multipliers": [{"when": {"service_tier": {"equals": "flex"},
                                                           "date": {"lt": "2999-01-01"}}, "factor": 0.5}]})}},
        "tools": {"id": "tools", "name": "Tools", "env": ["TOOLS_KEY"], "models": {
            "all": _model("all", api=updates(["add", "remove", "replace"])),
            "mixed": _model("mixed", api=updates(["replace", "rename", "add", "replace", 7, None])),
            "unknown": _model("unknown", api=updates(["rename"])),
            "empty": _model("empty", api=updates([])),
            "legacy": _model("legacy", api=updates(True)),
            "word": _model("word", api=updates("add"))}},
        "opencode": {"id": "opencode", "name": "OpenCode", "env": ["OPENCODE_API_KEY"], "models": {
            "free-chat": zen("free-chat", text(0, 0)),
            "output-only": zen("output-only", text(0, 1)),
            "unpriced-chat": zen("unpriced-chat"),
            "paid-chat": zen("paid-chat", text(1, 2)),
            "free-judge": _model("free-judge", "decision", cost=text(0, 0),
                                 modalities={"input": ["text"], "output": ["decision"]},
                                 api={"systemone": _api("@opencode/ai/providers/opencode/decisions",
                                                        "https://zen.test/systemone/v1")}),
            "unpriced-draw": _image("unpriced-draw", "@opencode/ai/providers/openrouter/images",
                                    "https://zen.test/images/v1")}},
    }


def _seed_old(ctx, source):
    """Rows as 2.5.1 (`v7`) to 2.6.7 (`v10`) cached them, for the default source and this one."""
    con = sqlite3.connect(database(ctx))
    now = int(time.time() * 1000)
    try:
        for version in ("v7", "v8", "v9", "v10"):
            for key in (f"models-dev:{version}:catalog", f"models-dev:{version}:catalog:{source}"):
                for k, v in ((key, {"updatedAt": now, "digest": "old", "version": "old", "base": "", "dateCosts": []}),
                             (f"{key}:meta", {"updatedAt": now, "digest": "old", "version": "old"})):
                    con.execute("INSERT OR REPLACE INTO kv (key, value, time_created, time_updated) VALUES (?, ?, ?, ?)",
                                (k, json.dumps(v), now, now))
        con.commit()
    finally:
        con.close()


MOCK_KEYS = {"PICTURES_KEY": "test", "STUDIO_KEY": "test", "TIED_KEY": "test", "OPENAI_API_KEY": "test",
             "CLOUD_KEY": "test", "URLS_KEY": "test", "PRICES_KEY": "test", "TOOLS_KEY": "test"}


@scenario("catalog270", timeout=300)
def catalog270_fetch_and_cache(ctx):
    """A catalog fetched from a mock models.dev, one small provider per rule: `/api/provider` (each default package
    and the URL that goes with it), `/api/model` (unpriced models, tool updates, OpenCode's own provider signed out)
    and the models of the other types; the one fetch, and the `models-dev:v11:catalog:<hash>` row and its check row
    as written (the normalized snapshots). Then `v7` to `v10` rows put beside it for this source and the default one:
    the next start frees this source's, keeps the default source's, and reads its own row without fetching."""
    ctx.set_script([])
    ctx.make_project(config={"providers": {}})
    ctx.mock.routes[CATALOG_PATH] = (200, json.dumps(_catalog270()), {"etag": 'W/"cat270"'})
    ctx.env_extra.update(MOCK_KEYS)
    ctx.env_extra["OPENCODE_DISABLE_MODELS_FETCH"] = "0"
    ctx.env_extra["OPENCODE_MODELS_URL"] = f"http://127.0.0.1:{ctx.mock.port}"
    ctx.start()
    ctx.booted()
    ctx.rec("fetched", _wait_models(ctx, lambda models: any(m.get("providerID") == "tied" for m in models)))
    ctx.rec("fetched.provider", _providers(ctx))
    _models(ctx, "fetched.model")
    ctx.rec("fetched.other", _typed(ctx, OTHER_TYPES))
    ctx.call("fetched.default", "GET", f"/api/model/default?directory={urllib.parse.quote(ctx.project)}")
    ctx.stop()
    ctx.rec("fetch.calls", _fetches(ctx.mock.requests))
    ctx.rec("kv.after-fetch", _kv_rows(ctx))

    source = _hash_of(ctx)
    ctx.rec("kv.row", bool(source) and ROW)
    _seed_old(ctx, source)
    ctx.rec("kv.seeded", sorted(k.replace(source or "-", "<hash>") for k in _kv_rows(ctx) or {}))
    before = len(ctx.mock.requests)
    ctx.start()
    ctx.booted()
    _wait_models(ctx, lambda models: any(m.get("providerID") == "tied" for m in models))
    _models(ctx, "restart.model")
    ctx.stop()
    ctx.rec("restart.fetch.calls", _fetches(ctx.mock.requests[before:]))
    ctx.rec("kv.after-restart", sorted(k.replace(source or "-", "<hash>") for k in _kv_rows(ctx) or {}))


def _overlay_config(port):
    """The project's providers: `local` (models of several types without packages of their own, one image model that
    names one, reasoning options to spell), `first` and `second` (a canonical through a chain), `moved` (a canonical's
    model on another package) and `work` (a canonical the second document changes)."""
    compatible = "@opencode/ai/providers/openai-compatible"
    url = f"http://127.0.0.1:{port}/v1"
    reasoning = {"supported": True, "effort": ["low", "high"]}
    return {"model": "local/chat", "providers": {
        "local": {"name": "Local", "package": compatible, "settings": {"baseURL": url, "apiKey": "test"}, "models": {
            "chat": {"name": "Chat", "limit": {"context": 100000, "output": 4096}},
            "think": {"capabilities": {"reasoning": reasoning}},
            "think-responses": {"package": "@opencode/ai/providers/openai/responses",
                                "capabilities": {"reasoning": reasoning}},
            "priced": {"cost": {"input": 1, "output": 2}},
            "off": {"disabled": True},
            "embed": {"type": "embedding"},
            "judge": {"type": "decision"},
            "speak": {"type": "speech"},
            "listen": {"type": "transcription"},
            "draw": {"type": "image"},
            "draw-xai": {"type": "image", "package": "@opencode/ai/providers/xai/images",
                         "settings": {"baseURL": "http://127.0.0.1:9/images"}},
            "draw-off": {"type": "image", "package": "@opencode/ai/providers/openai/images", "disabled": True}}},
        "bare": {"name": "Bare", "settings": {"baseURL": url, "apiKey": "test"}, "models": {
            "chat": {}, "embed": {"type": "embedding"}, "clip": {"type": "video"}, "listen": {"type": "transcription"}}},
        "first": {"canonical": "anthropic", "settings": {"apiKey": "test"}, "models": {"claude-opus-5-5": {}}},
        "second": {"canonical": "first", "models": {"claude-opus-5-5": {"name": "Second Opus"}}},
        "moved": {"canonical": "anthropic", "package": compatible, "settings": {"baseURL": url, "apiKey": "test"},
                  "models": {"claude-opus-5-5": {}, "claude-haiku-5-5": {"capabilities": {"reasoning": reasoning}}}},
        "work": {"canonical": "openai", "name": "Work", "settings": {"apiKey": "test"},
                 "models": {"gpt-5.5": {"limit": {"output": 10}}, "shared": {"name": "Shared"}}},
        "same": {"canonical": "openai", "name": "Same", "settings": {"apiKey": "test"},
                 "models": {"gpt-5.5": {"limit": {"output": 10}}}},
    }}


OVERLAY = ("bare", "first", "local", "moved", "same", "second", "work")


@scenario("catalog270", timeout=300)
def catalog270_config_overlay(ctx):
    """Providers and models from two config documents over the bundled catalog: each configured provider as
    `/api/provider` lists it (a canonical followed to the end of a chain, `work` pointed at another canonical by the
    second document and `same` at the same one again), their chat models (reasoning options spelled for the package
    each ends up on, an alias on another package respelled, cost and `disabled`), and their models of the other types
    with the package each takes (the entrypoint for its type, what its enabled siblings use)."""
    ctx.set_script([])
    second = {"providers": {
        "work": {"canonical": "anthropic", "models": {"gpt-5.5": {"family": "mine"}, "claude-opus-5-5": {}}},
        "same": {"canonical": "openai", "models": {"gpt-5.5": {"family": "mine"}}}}}
    ctx.make_project(config=_overlay_config(ctx.mock.port),
                     files={".opencode/opencode.json": json.dumps(second, indent=2)})
    ctx.start()
    ctx.booted()
    ctx.rec("overlay.ready", _wait_models(ctx, lambda models: {"local", "second", "work"} <= {m.get("providerID")
                                                                                            for m in models}))
    ctx.rec("overlay.provider", [p for p in _providers(ctx) if p.get("id") in OVERLAY])
    models = _models(ctx, "overlay.model", record=False)
    ctx.rec("overlay.model", [m for m in models if m.get("providerID") in OVERLAY])
    ctx.rec("overlay.other", [m for m in _typed(ctx, OTHER_TYPES) if m.get("providerID") in OVERLAY])
    ctx.call("overlay.default", "GET", f"/api/model/default?directory={urllib.parse.quote(ctx.project)}")
