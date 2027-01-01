"""`opencode acp` over stdio, 2.7.0 (batch S22 of the 2.7.0 catch-up): a new session's options show the default agent's
pinned model and variant (#71015); `modes` beside the mode option, and `current_mode_update` (#68550); images and
resources meant only for the user stay away from the model (#76601); a permission hook's reason in the request (#70910);
a slash command's arguments verbatim (#69012); one message ID per text part, and text that only arrives when its part
ends (#76172, #76121); and a closed session's MCP servers removed (#71965).

Each scenario records every JSON-RPC message in both directions, in order. What the protocol doesn't show (the servers of
a Location, another client's switch) goes through the agent's private server, found through `/proc`."""
import base64
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

from parity.acp227 import CHILD_UPDATES, Acp, child_update, launch
from parity.acp243 import update_kind
from parity.plugins import BUN
from parity.registry import scenario

MCP_SERVER = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fake_mcp.py")
PNG = ("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")
VARIANTS = [{"id": "low"}, {"id": "high"}]
LIMIT = {"context": 100000, "output": 4096}


class Client(Acp):
    """Keeps what it sent among what it received."""

    def __init__(self, ctx, **kw):
        self.wire = []
        super().__init__(ctx, **kw)

    def send(self, msg):
        with self.cond:
            self.wire.append((len(self.messages), msg))
        super().send(msg)

    def call(self, method, params, timeout=60):
        """Sends a request once nothing has arrived for a while, so the order of the two directions is the same."""
        self.quiet(gap=0.7)
        return self.request(method, params, timeout)

    def transcript(self):
        with self.cond:
            received, wire = list(self.messages), list(self.wire)
        out = []
        for i in range(len(received) + 1):
            out += [{"client": msg} for at, msg in wire if at == i]
            if i < len(received):
                out.append({"agent": received[i]})
        out = json.loads(json.dumps(out))
        for entry in out:
            result = entry.get("agent", {}).get("result")
            if isinstance(result, dict) and "authMethods" in result:
                del result["authMethods"]  # names the program
        return out


class Peer:
    """Another client of the agent's private server: its port and password, read from `/proc`."""

    def __init__(self, acp):
        deadline = time.time() + 20
        while True:
            found = self._find(acp.proc.pid)
            if found:
                break
            if time.time() > deadline:
                raise RuntimeError("the agent's private server was not found")
            time.sleep(0.1)
        port, password = found
        self.base = f"http://127.0.0.1:{port}"
        self.auth = "Basic " + base64.b64encode(f"opencode:{password}".encode()).decode()

    @staticmethod
    def _find(parent):
        for pid in filter(str.isdigit, os.listdir("/proc")):
            try:
                with open(f"/proc/{pid}/stat") as f:
                    if int(f.read().rsplit(")", 1)[1].split()[1]) != parent:
                        continue
                with open(f"/proc/{pid}/environ", "rb") as f:
                    env = dict(e.split(b"=", 1) for e in f.read().split(b"\0") if b"=" in e)
                sockets = {os.readlink(f"/proc/{pid}/fd/{fd}") for fd in os.listdir(f"/proc/{pid}/fd")}
                with open(f"/proc/{pid}/net/tcp") as f:
                    rows = [line.split() for line in f.readlines()[1:]]
            except (OSError, ValueError, IndexError):
                continue
            ports = [int(r[1].split(":")[1], 16) for r in rows if r[3] == "0A" and f"socket:[{r[9]}]" in sockets]
            if ports and b"OPENCODE_PASSWORD" in env:
                return ports[0], env[b"OPENCODE_PASSWORD"].decode()
        return None

    def request(self, method, path, body=None):
        req = urllib.request.Request(self.base + path, method=method, data=None if body is None else json.dumps(body).encode(),
                                     headers={"authorization": self.auth, "content-type": "application/json"})
        try:
            with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=30) as res:
                data = res.read()
        except urllib.error.HTTPError as e:
            return {"status": e.code}
        return json.loads(data) if data else None

    def ready(self, directory):
        """Waits for the Location's own config: on a busy machine 2.7.0 answers a first `session/new` from the built-in
        catalog, before the project's providers and agents are there."""
        deadline = time.time() + 30
        while True:
            reply = self.request("GET", "/api/model/default?" + urllib.parse.urlencode({"location[directory]": directory}))
            if ((reply or {}).get("data") or {}).get("providerID") == "mock":
                return
            if time.time() > deadline:
                raise RuntimeError(f"the project's config did not load: {reply}")
            time.sleep(0.1)

    def servers(self, directory):
        """The Location's MCP servers once none is still connecting."""
        deadline = time.time() + 20
        while True:
            rows = self.request("GET", "/api/mcp?" + urllib.parse.urlencode({"location[directory]": directory}))["data"]
            listed = sorted([row["name"], row["status"]["status"]] for row in rows)
            if all(status != "pending" for _, status in listed) or time.time() > deadline:
                return listed
            time.sleep(0.1)


def start(ctx, script, config_extra=None, files=None, capabilities=None, **kw):
    ctx.set_script(script)
    ctx.make_project(config_extra=config_extra, files=files)
    acp = Client(ctx, **kw)
    acp.request("initialize", {"protocolVersion": 1, "clientCapabilities": capabilities or {}})
    return acp


def attach(acp, method, **params):
    """A request that attaches a session, and the commands that follow its response."""
    if method == "session/new":
        Peer(acp).ready(params["cwd"])
    count = sum(1 for m in acp.messages if update_kind("available_commands_update")(m))
    response = acp.call(method, {"mcpServers": [], **params})
    acp.wait(lambda m: sum(1 for x in acp.messages if update_kind("available_commands_update")(x)) > count, timeout=10)
    return (response or {}).get("result") or {}


def text(value):
    return [{"type": "text", "text": value}]


def finish(ctx, acp, label="wire"):
    acp.quiet(gap=1.5)
    ctx.rec(label, acp.transcript())
    ctx.rec("acp.exit", acp.close())


def record_llm(ctx):
    ctx.rec("llm", [{"model": r["body"].get("model"), "effort": r["body"].get("reasoning_effort"),
                     "messages": [m for m in r["body"].get("messages", []) if m.get("role") != "system"]}
                    for r in ctx.mock.main_requests()])


def models(ctx):
    """Two models, the second with efforts."""
    variants = [{"id": v["id"], "body": {"reasoning_effort": v["id"]}} for v in VARIANTS]
    return {"mock": {"name": "Mock", "package": "@opencode/ai/providers/openai-compatible",
                     "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1", "apiKey": "test"},
                     "models": {"m1": {"name": "Mock One", "limit": LIMIT},
                                "m2": {"name": "Mock Two", "limit": LIMIT, "variants": variants},
                                "m3": {"name": "Mock Three", "limit": LIMIT,
                                       "variants": [{"id": "default", "body": {}}, *variants]}}}}


# ---- A1, A2 ------------------------------------------------------------------------------------------------------

def _agent_model(ctx, config, other):
    acp = start(ctx, [{"text": "Hello."}, {"text": "Planned."}], {"providers": models(ctx), **config})
    sid = attach(acp, "session/new", cwd=ctx.project)["sessionId"]
    acp.call("session/prompt", {"sessionId": sid, "prompt": text("hello")})
    # The effort of the session's model, then the other agent, which pins nothing.
    acp.call("session/set_config_option", {"sessionId": sid, "configId": "effort", "value": "low"})
    acp.call("session/set_mode", {"sessionId": sid, "modeId": other})
    acp.call("session/prompt", {"sessionId": sid, "prompt": text("go on")})
    attach(acp, "session/new", cwd=ctx.project)
    finish(ctx, acp)
    record_llm(ctx)


@scenario("acp270")
def acp270_agent_model_and_variant(ctx):
    """The default agent pins a model with a variant: a new session's options, the model its prompts reach, and what
    switching the effort and the agent does."""
    _agent_model(ctx, {"agents": {"build": {"model": "mock/m2#high"}}}, "plan")


@scenario("acp270")
def acp270_agent_model_default_variant(ctx):
    """The default agent, named by `default_agent`, pins a model with a `default` variant but none of its own."""
    _agent_model(ctx, {"default_agent": "plan", "agents": {"plan": {"model": "mock/m3"}}}, "build")


@scenario("acp270")
def acp270_agent_model_unknown(ctx):
    """The default agent pins a model that doesn't exist, so the options show the configured one."""
    acp = start(ctx, [], {"providers": models(ctx), "model": "mock/m3", "agents": {"build": {"model": "mock/gone#high"}}})
    attach(acp, "session/new", cwd=ctx.project)
    finish(ctx, acp)


@scenario("acp270")
def acp270_modes(ctx):
    """`modes` in the responses of new, load, resume and fork; the client's own switches through `session/set_mode` and
    the mode option; another client's switch, which the agent reports as both updates; and the refused ones."""
    acp = start(ctx, [{"text": "Hello."}], {
        "providers": models(ctx),
        "agents": {"reviewer": {"mode": "primary", "description": "Reviews changes"}, "helper": {"mode": "subagent"},
                   "ghost": {"mode": "primary", "hidden": True}}})
    sid = attach(acp, "session/new", cwd=ctx.project)["sessionId"]
    peer = Peer(acp)
    acp.call("session/prompt", {"sessionId": sid, "prompt": text("hello")})
    acp.call("session/set_mode", {"sessionId": sid, "modeId": "plan"})
    acp.call("session/set_config_option", {"sessionId": sid, "configId": "mode", "value": "reviewer"})
    for mode in ("nope", "ghost"):
        acp.call("session/set_mode", {"sessionId": sid, "modeId": mode})
    for agent in ("build", "build", "plan"):
        acp.quiet(gap=0.7)
        ctx.rec(f"peer.{agent}", peer.request("POST", f"/api/session/{sid}/agent", {"agent": agent}))
    acp.quiet(gap=0.7)
    ctx.rec("peer.model", peer.request("POST", f"/api/session/{sid}/model", {"model": {"providerID": "mock", "id": "m2", "variant": "low"}}))
    for method in ("session/load", "session/resume", "session/fork"):
        attach(acp, method, cwd=ctx.project, sessionId=sid)
    finish(ctx, acp)


# ---- A3 ----------------------------------------------------------------------------------------------------------

@scenario("acp270")
def acp270_user_only_blocks(ctx):
    """Text, an image, a resource link and embedded resources for the user alone, next to the same for both, for the
    model alone and without an audience: what the model is sent, and what a replay shows."""
    def blocks(name, audience):
        notes = {} if audience is None else {"annotations": {"audience": audience}}
        return [
            {"type": "text", **notes, "text": f"{name} text"},
            {"type": "image", **notes, "mimeType": "image/png", "data": PNG, "uri": f"file:///{name}.png"},
            {"type": "resource_link", **notes, "uri": f"https://example.com/{name}", "name": f"{name}-link"},
            {"type": "resource_link", **notes, "uri": "file://" + os.path.join(ctx.project, "note.txt"), "name": f"{name}-note"},
            {"type": "resource", **notes, "resource": {"uri": f"file:///tmp/{name}.txt", "text": f"{name} resource"}},
            {"type": "resource", **notes, "resource": {"uri": f"mcp://context/{name}.txt", "mimeType": "text/plain",
                                                       "blob": base64.b64encode(f"{name} blob".encode()).decode()}},
        ]

    acp = start(ctx, [{"text": "One."}, {"text": "Two."}, {"text": "Three."}], files={"note.txt": "A note.\n"})
    sid = attach(acp, "session/new", cwd=ctx.project)["sessionId"]
    acp.call("session/prompt", {"sessionId": sid, "prompt": [*text("only mine"), *blocks("user", ["user"])]})
    acp.call("session/prompt", {"sessionId": sid, "prompt": [*blocks("both", ["user", "assistant"]), *blocks("user", ["user"])]})
    acp.call("session/prompt", {"sessionId": sid, "prompt": [*blocks("model", ["assistant"]), *blocks("plain", None),
                                                             *blocks("none", [])]})
    # An empty image is refused whoever it is for.
    acp.call("session/prompt", {"sessionId": sid, "prompt": [{"type": "image", "annotations": {"audience": ["user"]},
                                                              "mimeType": "image/png", "data": ""}]})
    attach(acp, "session/load", cwd=ctx.project, sessionId=sid)
    finish(ctx, acp)
    record_llm(ctx)


# ---- A4 ----------------------------------------------------------------------------------------------------------

REASON_PLUGIN = """import { Plugin } from "@opencode/plugin"

export default Plugin.define({
  id: "fixture.reason",
  setup: async (ctx) => {
    await ctx.permission.hook("evaluate", (event) => {
      if (event.resources.some((resource) => resource.endsWith("plain.txt"))) event.effect = "ask"
      if (!event.resources.some((resource) => /secret|edited|blank/.test(resource))) return
      event.effect = "ask"
      event.message = event.resources.some((resource) => resource.includes("blank")) ? "" : `Flagged by policy: ${event.action}`
    })
  },
})
"""


@scenario("acp270", timeout=240)
def acp270_permission_reason(ctx):
    """A plugin's permission hook asks with a reason, without one and with an empty one, before a read, a shell command
    and an edit with a preview; a subagent's request with a reason; each answered `once`."""
    ctx.env_extra["OCD_BUN_PATH"] = BUN
    names = ("secret", "plain", "blank", "edited")
    acp = start(ctx, [
        *({"tools": [{"name": "read", "id": f"call_{name}", "args": {"path": f"{name}.txt"}}]} for name in names[:3]),
        {"tools": [{"name": "edit", "id": "call_edit", "args": {"path": "edited.txt", "oldString": "edited", "newString": "changed"}}]},
        {"tools": [{"name": "shell", "id": "call_shell", "args": {"command": "echo secret"}}]},
        {"text": "All asked."},
        launch("CHILD-R: read the secret"),
        {"match": "working in the background", "text": "Launched."},
        {"match": "CHILD-R: read the secret", "delay": 1.0,
         "tools": [{"name": "read", "id": "call_child", "args": {"path": "secret.txt"}}]},
        {"match": "secret line", "text": "Child report: read."},
        {"match": "Child report: read", "text": "Noted."},
    ], {"plugins": ["./plugins/reason"], "permission": {"*": "allow"}},
        files={"plugins/reason/index.ts": REASON_PLUGIN, **{f"{name}.txt": f"{name} line\n" for name in names}},
        capabilities=CHILD_UPDATES)
    sid = attach(acp, "session/new", cwd=ctx.project)["sessionId"]
    acp.call("session/prompt", {"sessionId": sid, "prompt": text("ask about everything")}, timeout=90)
    acp.quiet(gap=1.5)
    mark = len(acp.messages)
    ctx.rec("wire.root", acp.transcript())
    acp.call("session/prompt", {"sessionId": sid, "prompt": text("start the research")}, timeout=90)
    acp.wait(child_update("completed"), timeout=60)
    acp.quiet(gap=2.0)
    # The child's updates race the root's: its request alone.
    ctx.rec("child.requests", [m for m in acp.messages[mark:] if m.get("method") == "session/request_permission"])
    ctx.rec("acp.exit", acp.close())


# ---- A5 ----------------------------------------------------------------------------------------------------------

@scenario("acp270")
def acp270_slash_arguments(ctx):
    """Arguments of several lines and with runs of spaces, tabs and blank lines, on the command's line and under it, for
    a template that takes them whole and one without a place for them; a `/skill` prompt; and no argument."""
    prompts = ['/review def greet():\n    return "hello  world"', "/review\n  indented first line", "/review",
               "  /review   a \t b  ", "/review \t\n\n  after a blank line\n", "/review one\r\n  two",
               "/plain first\n\n    second", "/notes  keep\n    this"]
    acp = start(ctx, [{"text": f"Answer {i}."} for i in range(len(prompts))], {
        "command": {"review": {"template": "Review:\n$ARGUMENTS\nEnd.", "description": "Review code"},
                    "plain": {"template": "Plain command.", "description": "Takes nothing"}}},
        files={".opencode/skill/notes/SKILL.md": "---\nname: notes\ndescription: Keep notes\n---\nKeep them.\n"})
    sid = attach(acp, "session/new", cwd=ctx.project)["sessionId"]
    for i, prompt in enumerate(prompts):
        acp.call("session/prompt", {"sessionId": sid, "prompt": text(prompt)})
        # A command answers once admitted; its turn streams afterwards.
        acp.wait(lambda m, i=i: update_kind("agent_message_chunk")(m) and f"Answer {i}." in json.dumps(m), timeout=30)
        acp.quiet(gap=1.0)
    finish(ctx, acp)
    record_llm(ctx)


# ---- A6 ----------------------------------------------------------------------------------------------------------

def _message(index, mid, deltas, whole):
    """A Responses message item that streams `deltas` and ends with `whole`."""
    item = {"type": "message", "id": mid, "role": "assistant"}
    out = [{"type": "response.output_item.added", "output_index": index, "item": {**item, "status": "in_progress", "content": []}}]
    for delta in deltas:
        out += [{"type": "response.output_text.delta", "item_id": mid, "output_index": index, "content_index": 0, "delta": delta}, 0.4]
    out.append({"type": "response.output_item.done", "output_index": index,
                "item": {**item, "status": "completed", "content": [{"type": "output_text", "text": whole, "annotations": []}]}})
    return out


def _reasoning(index, rid, deltas, whole):
    item = {"type": "reasoning", "id": rid}
    out = [{"type": "response.output_item.added", "output_index": index, "item": {**item, "summary": []}},
           {"type": "response.reasoning_summary_part.added", "item_id": rid, "output_index": index, "summary_index": 0,
            "part": {"type": "summary_text", "text": ""}}]
    for delta in deltas:
        out += [{"type": "response.reasoning_summary_text.delta", "item_id": rid, "output_index": index, "summary_index": 0,
                 "delta": delta}, 0.4]
    out.append({"type": "response.output_item.done", "output_index": index,
                "item": {**item, "summary": [{"type": "summary_text", "text": whole}]}})
    return out


def _response(rid, *items):
    usage = {"input_tokens": 10, "output_tokens": 5, "total_tokens": 15}
    events = [{"type": "response.created", "response": {"id": rid, "model": "m1", "status": "in_progress"}}]
    for item in items:
        events += item
    events.append({"type": "response.completed", "response": {"id": rid, "model": "m1", "status": "completed", "usage": usage,
                                                             "output": []}})
    for number, event in enumerate(e for e in events if isinstance(e, dict)):
        event["sequence_number"] = number
    return {"raw": events}


def _call(index, call, name, args):
    item = {"type": "function_call", "id": f"fc_{call}", "call_id": call, "name": name, "arguments": json.dumps(args)}
    return [{"type": "response.output_item.added", "output_index": index, "item": {**item, "arguments": "", "status": "in_progress"}},
            {"type": "response.function_call_arguments.done", "item_id": item["id"], "output_index": index, "arguments": item["arguments"]},
            {"type": "response.output_item.done", "output_index": index, "item": {**item, "status": "completed"}}]


@scenario("acp270", timeout=240)
def acp270_text_parts(ctx):
    """A Responses model whose messages hold several text and reasoning parts, around a tool call too; parts that arrive
    whole at their end, grow there, are rewritten there or stay empty: the chunks and their message IDs live, and in a
    replay of the session."""
    script = [
        _response("resp_a", _message(0, "msg_1", ["Checking the", " file."], "Checking the file."),
                  _reasoning(1, "rs_1", ["think"], "think"), _message(2, "msg_2", ["Found"], "Found it."),
                  _call(3, "call_read", "read", {"path": "note.txt"}), [1], _message(4, "msg_3", [], "Reading it.")),
        _response("resp_b", _reasoning(0, "rs_2", [], "only at the end"), _message(1, "msg_4", [], "Answer at the end.")),
        _response("resp_c", _message(0, "msg_5", ["draft"], "revised"), _message(1, "msg_6", [], ""),
                  _message(2, "msg_7", ["same"], "same")),
    ]
    acp = start(ctx, script, {"providers": {"mock": {
        "name": "Mock", "package": "@opencode/ai/providers/openai-compatible/responses",
        "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1", "apiKey": "test"},
        "models": {"m1": {"name": "Mock One", "limit": LIMIT}}}}}, files={"note.txt": "A note.\n"})
    sid = attach(acp, "session/new", cwd=ctx.project)["sessionId"]
    acp.call("session/prompt", {"sessionId": sid, "prompt": text("read it")})
    acp.call("session/prompt", {"sessionId": sid, "prompt": text("again")})
    attach(acp, "session/load", cwd=ctx.project, sessionId=sid)
    finish(ctx, acp)


@scenario("acp270", hold_for_title=0, timeout=240)
def acp270_child_text_across_prompts(ctx):
    """A background subagent streams its answer while the next prompt runs and ends: its text arrives once. How it is cut
    into chunks is timing, so they are joined by message."""
    words = [f"word{i} " for i in range(40)]
    acp = start(ctx, [
        launch("CHILD-T: write a long report"),
        {"match": "working in the background", "text": "Launched."},
        {"match": "CHILD-T: write", "delay": 1.0, "pace": 0.15, "text": words},
        {"match": "meanwhile", "text": "Meanwhile, this."},
        {"match": "word39", "text": "Noted the report."},
    ], capabilities=CHILD_UPDATES)
    sid = attach(acp, "session/new", cwd=ctx.project)["sessionId"]
    acp.call("session/prompt", {"sessionId": sid, "prompt": text("start the research")})
    acp.wait(lambda m: child_update()(m) and "word1" in json.dumps(m), timeout=60)
    response = acp.request("session/prompt", {"sessionId": sid, "prompt": text("meanwhile")})
    acp.wait(child_update("completed"), timeout=60)
    acp.wait(lambda m: update_kind("agent_message_chunk")(m) and "Noted the report." in json.dumps(m), timeout=60)
    acp.quiet(gap=1.5)
    at = acp.messages.index(response)
    chunks = [(i, m["params"]["update"]) for i, m in enumerate(acp.messages)
              if child_update()(m) and (m["params"].get("update") or {}).get("sessionUpdate") == "agent_message_chunk"]
    joined = {}
    for _, update in chunks:
        joined[update["messageId"]] = joined.get(update["messageId"], "") + update["content"]["text"]
    ctx.rec("child.text", list(joined.values()))
    ctx.rec("streamed.before_and_after_the_response", [any(i < at for i, _ in chunks), any(i > at for i, _ in chunks)])
    ctx.rec("prompt.response", response)
    ctx.rec("acp.exit", acp.close())


# ---- A7 ----------------------------------------------------------------------------------------------------------

def stdio(name, *args):
    return {"name": name, "command": sys.executable, "args": [MCP_SERVER, *args], "env": []}


class Servers:
    """Records a directory's servers after each step."""

    def __init__(self, ctx, acp, *directories):
        self.ctx, self.acp, self.peer, self.directories = ctx, acp, Peer(acp), directories

    def rec(self, label):
        self.acp.quiet(gap=0.7)
        self.ctx.rec(f"servers.{label}", {os.path.relpath(d, self.ctx.project): self.peer.servers(d) for d in self.directories})


@scenario("acp270", timeout=240)
def acp270_mcp_close(ctx):
    """Two sessions of one directory (the second's path ends in a slash) share a server, a third in another directory has
    one of them too; each closed or deleted in turn, with the servers of both directories after each step. A server of
    the project's own config stays, and a session attached again with other servers keeps the earlier ones until it is
    closed."""
    other = os.path.join(ctx.project, "other")
    acp = start(ctx, [{"text": "Hello."}], {"mcp": {"servers": {"own": {"type": "local", "command": [sys.executable, MCP_SERVER]}}}},
                files={"other/keep.txt": "keep\n"})
    first = attach(acp, "session/new", cwd=ctx.project, mcpServers=[stdio("tools"), stdio("docs")])["sessionId"]
    servers = Servers(ctx, acp, ctx.project, other)
    acp.call("session/prompt", {"sessionId": first, "prompt": text("hello")})
    second = attach(acp, "session/new", cwd=ctx.project + "/", mcpServers=[stdio("tools")])["sessionId"]
    third = attach(acp, "session/new", cwd=other, mcpServers=[stdio("docs")])["sessionId"]
    servers.rec("opened")
    acp.call("session/close", {"sessionId": first})
    servers.rec("first.closed")
    attach(acp, "session/load", cwd=ctx.project, sessionId=first, mcpServers=[stdio("docs")])
    attach(acp, "session/resume", cwd=ctx.project, sessionId=first, mcpServers=[stdio("extra", "--echo")])
    servers.rec("first.loaded_and_resumed")
    acp.call("session/close", {"sessionId": second})
    servers.rec("second.closed")
    acp.call("session/delete", {"sessionId": first})
    servers.rec("first.deleted")
    acp.call("session/close", {"sessionId": third})
    acp.call("session/close", {"sessionId": third})
    servers.rec("third.closed")
    finish(ctx, acp)


@scenario("acp270", timeout=240)
def acp270_mcp_failed_attach(ctx):
    """A session attached with a server that can't be added (it has no name) next to one that can: the error, and the
    added one is gone again; then the same session attached with the good one."""
    acp = start(ctx, [{"text": "Hello."}])
    sid = attach(acp, "session/new", cwd=ctx.project)["sessionId"]
    servers = Servers(ctx, acp, ctx.project)
    acp.call("session/prompt", {"sessionId": sid, "prompt": text("hello")})
    for method in ("session/load", "session/resume", "session/fork"):
        acp.call(method, {"cwd": ctx.project, "sessionId": sid, "mcpServers": [stdio("tools"), stdio("")]})
        servers.rec(method)
    acp.call("session/prompt", {"sessionId": sid, "prompt": text("still there?")})
    attach(acp, "session/resume", cwd=ctx.project, sessionId=sid, mcpServers=[stdio("tools")])
    servers.rec("resumed")
    finish(ctx, acp)


@scenario("acp270", timeout=240)
def acp270_mcp_after_reload(ctx):
    """The Location shuts down under two sessions with servers, which drops them: closing one removes nothing, and the
    other's next prompt adds its server again, which closing it removes."""
    acp = start(ctx, [{"text": "Hello."}])
    first = attach(acp, "session/new", cwd=ctx.project, mcpServers=[stdio("tools")])["sessionId"]
    second = attach(acp, "session/new", cwd=ctx.project, mcpServers=[stdio("docs"), stdio("tools")])["sessionId"]
    servers = Servers(ctx, acp, ctx.project)
    servers.rec("opened")
    ctx.rec("reload", servers.peer.request("POST", "/api/location/reload"))
    time.sleep(2)
    servers.rec("reloaded")
    acp.call("session/close", {"sessionId": first})
    servers.rec("first.closed")
    acp.call("session/prompt", {"sessionId": second, "prompt": text("hello")})
    servers.rec("second.prompted")
    acp.call("session/close", {"sessionId": second})
    servers.rec("second.closed")
    finish(ctx, acp)
