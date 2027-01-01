"""opencode 2.7.0's LiteLLM changes (batch S15 of the 2.7.0 catch-up; #75096 #75209 #75220 #75669 #75675): a provider
config declares with `canonical: "litellm"` is a named gateway without the `litellm_gateways` flag, which is gone; a
named gateway's own `discovery` source, read with the provider's client certificate; and discovered models named
`Name (id)` when the proxy exposes them under another name than models.dev's.

The proxies are stand-ins on 127.0.0.1 on ports chosen once per suite run: `litellm251.Proxy`, and `Gateway` below,
which answers the paths it is given (over HTTPS with `tls230`'s certificates where said). Chat requests go on to the
suite's mock model. models.dev is the catalog each binary bundles. No scenario turns on `machines`."""
import json
import os
import ssl
import threading
import time
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from parity.litellm251 import UNSET, Proxy, _send
from parity.litellm267 import (MOCK, _count, _gateways, _integrations, _models, _prompt, _providers, _q, _requests, _rows,
                               _sign_in, _until)
from parity.local import port
from parity.registry import scenario
from parity.tls230 import pki, tls


class Gateway:
    """A gateway that answers each path in `replies` with its `(status, body)`, asks for `key` when it has one, and
    sends chat on to the suite's mock. `requests` keeps each request's method, path with its query, Authorization and,
    over HTTPS, the client certificate's common name."""

    def __init__(self, mock_port, name, replies, key=None, certified=False):
        gateway = self
        self.lock = threading.Lock()
        self.requests = []
        self.replies = replies
        self.key = key
        self.base = f"{'https' if certified else 'http'}://127.0.0.1:{port(name)}"

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                pass

            def _note(self, method):
                request = {"method": method, "path": self.path, "authorization": self.headers.get("authorization")}
                if certified:
                    cert = self.connection.getpeercert() or {}
                    request["cn"] = next((v for rdn in cert.get("subject", ()) for k, v in rdn if k == "commonName"), None)
                with gateway.lock:
                    gateway.requests.append(request)

            def _authorized(self):
                return gateway.key is None or self.headers.get("authorization") == f"Bearer {gateway.key}"

            def do_GET(self):
                self._note("GET")
                if not self._authorized():
                    return _send(self, 401, {"error": {"message": "No api key passed in."}})
                status, body = gateway.replies.get(urllib.parse.urlparse(self.path).path, (404, {"detail": "Not Found"}))
                return _send(self, status, body)

            def do_POST(self):
                raw = self.rfile.read(int(self.headers.get("content-length") or 0))
                self._note("POST")
                if not self._authorized() or not self.path.endswith("/chat/completions"):
                    return _send(self, 401, {"error": {"message": "No api key passed in."}})
                request = urllib.request.Request(f"http://127.0.0.1:{mock_port}/v1/chat/completions", data=raw, method="POST",
                                                 headers={"content-type": "application/json", "authorization": "Bearer test"})
                with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(request, timeout=60) as response:
                    return _send(self, response.status, raw=response.read(),
                                 ctype=response.headers.get("content-type") or "text/event-stream")

        ThreadingHTTPServer.allow_reuse_address = True
        self.httpd = ThreadingHTTPServer(("127.0.0.1", port(name)), Handler)
        self.httpd.daemon_threads = True
        if certified:
            files = pki()
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            context.load_cert_chain(files["server.pem"], files["server.key"])
            context.load_verify_locations(files["ca.pem"])
            context.verify_mode = ssl.CERT_REQUIRED
            self.httpd.socket = context.wrap_socket(self.httpd.socket, server_side=True)
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def close(self):
        self.httpd.shutdown()
        self.httpd.server_close()

    def seen(self):
        with self.lock:
            return sorted((dict(r) for r in self.requests), key=lambda r: json.dumps(r, sort_keys=True))


def _until_status(ctx, iid, timeout=30):
    """Waits (unrecorded) until the integration's connection has a status."""
    deadline = time.time() + timeout
    while time.time() < deadline:
        row = next((r for r in _rows(ctx, "/api/integration") if r.get("id") == iid), {})
        if any(c.get("status") for c in row.get("connections") or []):
            return
        time.sleep(0.2)


def _chat(name):
    """A model as the proxy lists it, sent to `openai/<name>`."""
    return {"model_name": name, "litellm_params": {"model": f"openai/{name}"}, "model_info": {"mode": "chat"}}


@scenario("litellm270", timeout=240)
def litellm270_graduated_flag(ctx):
    """A leftover `experimental.litellm_gateways: false` and `OPENCODE_FLAGS=-litellm_gateways` change nothing: the
    config drops the key, and both gateways are listed with their package and methods and discover (`staging` with a
    configured key, `production` signed out). A later document that gives one another `canonical` takes it away."""
    staging = Proxy(ctx.mock.port)
    production = Proxy(ctx.mock.port, name="litellm267_other")
    try:
        ctx.set_script([])
        ctx.env_extra.update({"OPENCODE_FLAGS": "-litellm_gateways", **UNSET})
        config = _gateways(ctx, staging, production)
        config["providers"]["staging"]["settings"]["apiKey"] = "sk-key"
        config["providers"]["moved"] = {"canonical": "litellm", "settings": {"baseURL": staging.base}}
        ctx.make_project(config_extra={**config, "experimental": {"litellm_gateways": False, "portkey": False}})
        nested = os.path.join(ctx.project, ".opencode")
        os.makedirs(nested, exist_ok=True)
        with open(os.path.join(nested, "opencode.json"), "w") as f:
            json.dump({"providers": {"moved": {"canonical": "openai"}}}, f)
        ctx.start()
        ctx.create_session()
        _until(ctx, _count("staging", 3))
        ctx.settle(f"/api/model?directory={_q(ctx)}")
        ids = ("litellm", "staging", "production", "moved")
        _integrations(ctx, "integration", ids)
        _providers(ctx, "providers", ids)
        for provider in ("staging", "production"):
            _models(ctx, f"models.{provider}", provider)
        _requests(ctx, "staging.requests", staging)
        _requests(ctx, "production.requests", production)
        _, body = ctx.call("config", "GET", f"/api/config?directory={_q(ctx)}", record=False)
        entries = body.get("data") if isinstance(body, dict) and "data" in body else body
        ctx.rec("config.experimental", [e["info"]["experimental"] for e in entries or []
                                        if isinstance(e, dict) and "experimental" in (e.get("info") or {})])
    finally:
        staging.close()
        production.close()


@scenario("litellm270", timeout=300)
def litellm270_gateways(ctx):
    """Two named gateways without any flag: signing in to `staging` in the browser gives it its proxy's models, a
    prompt goes there with its key, a key connected to `production` in `/connect` gives it its own, and a key its
    proxy refuses asks for a new one."""
    staging = Proxy(ctx.mock.port, info={"data": [{"model_name": "shared"}, {"model_name": "stage-only"}]}, generation=10)
    production = Proxy(ctx.mock.port, name="litellm267_other", info={"data": [{"model_name": "shared"}]})
    try:
        ctx.set_script([{"text": "from the gateway"}])
        ctx.env_extra.update(UNSET)
        ctx.make_project(config_extra=_gateways(ctx, staging, production))
        ctx.start()
        ctx.create_session()
        ctx.settle(f"/api/integration?directory={_q(ctx)}")
        _integrations(ctx, "integration.before", ("staging", "production"))
        _sign_in(ctx, "connect", "staging", staging)
        _until(ctx, _count("staging", 2))
        ctx.settle(f"/api/model?directory={_q(ctx)}")
        _integrations(ctx, "integration.after", ("staging", "production"))
        _models(ctx, "models.staging", "staging")
        _models(ctx, "models.production", "production")
        _prompt(ctx, "staging", "staging", "shared")
        ctx.call("connect.key", "POST", "/api/integration/production/connect/key", {"key": "sk-key"})
        _until(ctx, _count("production", 2))
        ctx.settle(f"/api/model?directory={_q(ctx)}")
        _models(ctx, "models.production.connected", "production")
        ctx.call("connect.key.refused", "POST", "/api/integration/production/connect/key", {"key": "sk-wrong"})
        _until_status(ctx, "production")
        ctx.settle(f"/api/model?directory={_q(ctx)}")
        _integrations(ctx, "integration.refused", ("production",))
        _models(ctx, "models.production.refused", "production")
        _requests(ctx, "staging.requests", staging)
        _requests(ctx, "production.requests", production)
    finally:
        staging.close()
        production.close()


@scenario("litellm270", timeout=240)
def litellm270_names(ctx):
    """Model names (#75669): an exposed name that is neither models.dev's ID nor `<provider>/<ID>` follows the model's
    name, `Name (id)`; one that is keeps the plain name, and so does a name config gives. From model info (found by
    target, `base_model` or exposed name, a provider prefix models.dev spells differently included) for the built-in
    provider, and from the plain list of a gateway whose key can't read model info."""
    def to(name, target, **params):
        return {**_chat(name), "litellm_params": {"model": target, **params}}
    info = {"data": [
        _chat("gpt-6-astra"), to("openai/gpt-6-astra", "openai/gpt-6-astra"), to("fast", "openai/gpt-6-astra"),
        to("azure/gpt-6-astra", "azure/gpt-6-astra"), to("azure-east", "azure/my-deployment", base_model="gpt-6-astra"),
        to("anthropic/claude-sonnet-5-6", "openai/gpt-6-astra"), to("gemini/gemini-3.8-flash", "gemini/gemini-3.8-flash"),
        to("claude-sonnet-5-6", "bedrock/claude-sonnet-5-6"), to("named", "openai/gpt-6-astra"),
        to("retired", "openai/gpt-4o"), _chat("nobody-knows")]}
    plain = {"data": [
        {"id": "team-primary", "model": "openai/gpt-6-astra"}, {"id": "team-fallback", "base_model": "gpt-6-astra"},
        {"id": "team-pinned", "model": "openai/gpt-6-astra"}, {"id": "gpt-6-astra"}, {"id": "openai/gpt-6-astra"},
        {"id": "nobody-knows"}]}
    proxy = Proxy(ctx.mock.port, info=info)
    limited = Gateway(ctx.mock.port, "litellm270_a", {
        "/v1/model/info": (401, {"error": {"message": "key not allowed to access route"}}), "/v1/models": (200, plain)})
    try:
        ctx.set_script([])
        ctx.env_extra.update(UNSET)
        ctx.make_project(config_extra={"providers": {
            "mock": MOCK(ctx),
            "litellm": {"settings": {"baseURL": proxy.base, "apiKey": "sk-key"}, "models": {"named": {"name": "Mine"}}},
            "limited": {"canonical": "litellm", "settings": {"baseURL": limited.base, "apiKey": "sk-limited"},
                        "models": {"team-pinned": {"name": "Pinned"}}}}})
        ctx.start()
        ctx.create_session()
        _until(ctx, lambda rows: _count("litellm", 11)(rows) and _count("limited", 6)(rows))
        ctx.settle(f"/api/model?directory={_q(ctx)}")
        _models(ctx, "models.litellm", "litellm")
        _models(ctx, "models.limited", "limited")
        ctx.rec("limited.requests", limited.seen())
    finally:
        proxy.close()
        limited.close()


@scenario("litellm270", timeout=300)
def litellm270_discovery(ctx):
    """A named gateway's own `discovery`: an OpenAI-style list at a path of its own, an OpenRouter-style one and
    LiteLLM's model info next to the base URL as written (`/v1/` kept), each read by the generic rules (tools on for a
    model nobody describes, no `Name (id)`, limits and prices as listed) while chat goes to the proxy's `/v1`; a path
    that would leave the host is no config (the provider goes); the built-in `litellm` ignores one. Then the config changes: another
    source, and none, back to LiteLLM's model info."""
    native = {"data": [_chat("native"), {**_chat("fast"), "litellm_params": {"model": "openai/gpt-6-astra"}}]}
    gateway = Gateway(ctx.mock.port, "litellm270_a", {
        "/catalog": (200, {"object": "list", "data": [{"id": "coder"}, {"id": "openai/gpt-6-astra"}, {"id": "text-embedding-3-small"}]}),
        "/proxy/v1/models": (200, {"data": [
            {"id": "next", "context_length": 128000, "max_output_tokens": 4096, "supported_parameters": ["tools"],
             "pricing": {"prompt": "0.000002", "completion": "0.000008"}},
            {"id": "gpt-6-astra"}]}),
        "/proxy/v1/model/info": (200, native),
        "/v1/model/info": (200, native),
        "/admin/info": (200, native),
    }, key="sk-key")
    def config(discovery, base="/proxy/v1/"):
        provider = {"canonical": "litellm", "settings": {"baseURL": gateway.base + base, "apiKey": "sk-key"}}
        return {**provider, "discovery": discovery} if discovery else provider
    try:
        ctx.set_script([{"text": "from the proxy"}])
        # The config changes at the end are picked up from the file.
        ctx.env_extra.update({**UNSET, "OPENCODE_DISABLE_FILEWATCHER": "0"})
        ctx.make_project(config_extra={"providers": {
            "mock": MOCK(ctx),
            "openai-list": config({"format": "openai", "path": "/catalog"}),
            "openrouter-list": {**config({"format": "openrouter"}), "models": {"next": {"limit": {"output": 2048}}}},
            "litellm-list": config({"format": "litellm"}),
            "litellm-path": config({"format": "litellm", "path": "/admin/info"}),
            "off-host": {**config({"format": "openai", "path": "/\\other.test/v1/models"}), "models": {"pinned": {}}},
            "litellm": {"settings": {"baseURL": gateway.base, "apiKey": "sk-key"},
                        "discovery": {"format": "openai", "path": "/catalog"}}}})
        ctx.start()
        ctx.create_session()
        ids = ("openai-list", "openrouter-list", "litellm-list", "litellm-path", "off-host", "litellm")
        _until(ctx, lambda rows: all(_count(p, 2)(rows) for p in ids if p != "off-host"))
        ctx.settle(f"/api/model?directory={_q(ctx)}")
        _integrations(ctx, "integration", ids)
        _providers(ctx, "providers", ids)
        for provider in ids:
            _models(ctx, f"models.{provider}", provider)
        ctx.rec("requests", gateway.seen())
        _prompt(ctx, "coder", "openai-list", "coder")

        path = os.path.join(ctx.project, "opencode.json")
        with open(path) as f:
            written = json.load(f)
        for label, discovery, model in (("openrouter", {"format": "openrouter"}, "next"), ("none", None, "native")):
            with gateway.lock:
                gateway.requests.clear()
            changed = json.loads(json.dumps(written))
            changed["providers"] = {"mock": written["providers"]["mock"], "openai-list": config(discovery)}
            mark = len(ctx.server.events)
            with open(path, "w") as f:
                f.write(json.dumps(changed, indent=2))
            ctx.rec(f"changed.{label}.config.updated", ctx.wait_for("config.updated", start=mark, timeout=20) is not None)
            _until(ctx, lambda rows, model=model: any(r.get("providerID") == "openai-list" and r.get("id") == model for r in rows))
            ctx.settle(f"/api/model?directory={_q(ctx)}")
            _models(ctx, f"changed.{label}", "openai-list")
            ctx.rec(f"changed.{label}.requests", gateway.seen())
    finally:
        gateway.close()


@scenario("litellm270", timeout=240)
def litellm270_tls(ctx):
    """`settings.tls` on named gateways in front of a server that requires a client certificate: with a `discovery`
    source the list is read with it; without the certificate, with one that can't be used, or without a `discovery`
    source (LiteLLM's model info is asked without it) nothing is discovered. Chat presents it in each that has one."""
    gateway = Gateway(ctx.mock.port, "litellm270_tls", {
        "/v1/models": (200, {"data": [{"id": "coder"}]}), "/v1/model/info": (200, {"data": [_chat("native")]})}, certified=True)

    def provider(certificate, discovery=True):
        settings = {"baseURL": gateway.base + "/v1", "apiKey": "sk-key"}
        if certificate:
            settings["tls"] = certificate
        out = {"canonical": "litellm", "settings": settings, "models": {"pinned": {}}}
        return {**out, "discovery": {"format": "openai"}} if discovery else out
    try:
        ctx.set_script([{"text": "certified"}, {"text": "certified too"}])
        ctx.env_extra.update({**UNSET, "NODE_EXTRA_CA_CERTS": pki()["ca.pem"]})
        ctx.make_project(config_extra={"providers": {
            "mock": MOCK(ctx),
            "certified": provider(tls("client.pem", "client.key")),
            "uncertified": provider(None),
            "mismatch": provider(tls("client.pem", "p384.key")),
            "no-source": provider(tls("client.pem", "client.key"), discovery=False)}})
        ctx.start()
        ctx.create_session()
        _until(ctx, _count("certified", 2))
        time.sleep(3)
        ctx.settle(f"/api/model?directory={_q(ctx)}")
        for name in ("certified", "uncertified", "mismatch", "no-source"):
            _models(ctx, f"models.{name}", name)
        ctx.rec("requests", gateway.seen())
        _prompt(ctx, "certified", "certified", "coder")
        _prompt(ctx, "no-source", "no-source", "pinned")
        ctx.rec("requests.chat", [r for r in gateway.seen() if r["method"] == "POST"])
    finally:
        gateway.close()
