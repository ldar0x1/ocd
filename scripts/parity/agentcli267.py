"""2.6.7's changes to the local agent CLI provider (`opencode.provider.claude-agent`), on the `claude` group's
stand-in (see `claude.py`, whose setup these reuse; the stand-in also plays `claude mcp serve`): tool calls the model
writes without the `mcp__opencode__` prefix (#73106), and web searches on one pooled search process (#74882 #74993
#75024). Never runs the real CLI."""
import json
import os
import time

from parity import claude
from parity.registry import scenario

FOUND = {"query": "Node.js release schedule", "results": [
    {"tool_use_id": "srv_1", "content": [{"title": "Node.js Releases", "url": "https://nodejs.org/en/about/releases/"}]},
    "Node.js ships a major release every year."]}


def _spawns(ctx, log):
    """Each spawn's kind and working directory relative to the isolated state (chat, check or search)."""
    out = []
    if os.path.exists(log):
        for line in open(log):
            entry = json.loads(line)
            if entry["event"] != "spawn":
                continue
            argv = entry["argv"]
            kind = "search" if argv[-2:] == ["mcp", "serve"] else "chat" if "--include-partial-messages" in argv else "check"
            cwd = os.path.relpath(entry["cwd"], ctx.state) if entry["cwd"].startswith(ctx.state) else "<outside>"
            out.append([kind, argv if kind == "search" else None, cwd if kind == "search" else None])
    ctx.rec("claude.spawns", out)


def _offered(ctx, timeout=20):
    deadline = time.time() + timeout
    while time.time() < deadline:
        providers = ctx.data("websearch.poll", "GET", "/api/websearch/provider", record=False)
        if isinstance(providers, list) and any(p.get("id") == "claude-agent" for p in providers):
            return
        time.sleep(0.3)


@scenario("agentcli267")
def agentcli267_bare_tool(ctx):
    """The model calls `read` by its bare name: `initialize` aliases every offered tool's bare name to its
    `mcp__opencode__` name, the hooks and the tool server get the resolved name, and the call reaches OpenCode as
    `read` (the tool runs, the next step answers)."""
    log = claude._setup(ctx, {"turns": [[{"tools": [{"name": "read", "bare": True, "input": {"filePath": "$PROJECT"}}]},
                                         {"text": "The marker is LEMON-IBIS."}]]},
                        files={"marker.txt": "LEMON-IBIS\n"})
    spec = os.path.join(ctx.state, "claude-scenario.json")
    body = json.load(open(spec))
    body["turns"][0][0]["tools"][0]["input"]["filePath"] = os.path.join(ctx.project, "marker.txt")
    json.dump(body, open(spec, "w"))
    ctx.start()
    ctx.booted()
    claude._connect(ctx)
    sid = claude._session(ctx)
    ctx.prompt(sid, "Read marker.txt")
    claude._record(ctx, sid, log)


@scenario("agentcli267")
def agentcli267_websearch_pool(ctx):
    """Three searches on one `claude --setting-sources= mcp serve` (haiku, `<cache>/opencode/claude-websearch`, no
    settings files): two that find results, then a logged-out answer, which says how to log in. The stand-in's wire
    shows the MCP handshake and the `WebSearch` calls (the query alone, no `mode`)."""
    log = claude._setup(ctx, {"turns": [[{"websearch": FOUND}], [{"websearch": FOUND}],
                                        [{"error": "Not logged in · Please run /login"}]]})
    ctx.start()
    ctx.booted()
    claude._connect(ctx)
    _offered(ctx)
    ctx.call("websearch.query", "POST", "/api/websearch", {"query": "Node.js release schedule", "providerID": "claude-agent"})
    ctx.call("websearch.query.again", "POST", "/api/websearch", {"query": "Node.js LTS", "providerID": "claude-agent"})
    ctx.call("websearch.query.logged_out", "POST", "/api/websearch", {"query": "q3", "providerID": "claude-agent"})
    _spawns(ctx, log)
    claude._wire(ctx, log)
