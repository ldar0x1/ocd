"""opencode 2.6.7's stateless Code Mode `llm()` (batch S5 of the 2.6.7 catch-up, #73209), opt-in `codemode_agents`:
an `llm()` request carries only the caller's system text (none without one), the prompt, no tools but the forced
`respond`, a fresh `x-opencode-session` and no affinity headers; the `model.request` and `http.*` hooks still run,
scoped to the parent session, but its `generate` prompt hook doesn't; the client headers (User-Agent,
`x-opencode-project`, `x-opencode-client`) follow the fresh session header; and the usage is recorded on the parent
as `generate`.

The fixture plugin (crates/oc-plugin/tests/fixtures/llm267-plugin) adds system text in `generate`, reports what
`model.request` saw through `x-test-seen` and marks the wire request in `http.request`. Compared against the official
2.6.7 binary. Version-specific values are normalised: the parent's session ID, the fresh session IDs (whether they
look like a session ID and differ from each other), and the User-Agent's version part. No scenario turns on `all` or
`machines`."""
import json
import re

from parity.codemode230 import execute
from parity.plugins import BUN, plugin_files
from parity.registry import scenario

FLAG = {"experimental": {"codemode_agents": True}, "plugins": ["./plugins/llm267-plugin"]}

SCRIPT = "\n".join([
    "const a = await llm(\"PLAIN: Save crashes.\", { system: \"Classify the issue.\" })",
    "const b = await llm(\"PLAIN: Say ok\")",
    "const c = await llm(\"CLASSIFY: the weather is fine\", {",
    "  schema: { type: \"object\", properties: { k: { type: \"string\" } }, required: [\"k\"] }, system: \"Be brief.\" })",
    "return JSON.stringify([\"SCRIPT-DONE\", a, b, c])",
])

AFFINITY = ("x-opencode-session-id", "x-opencode-parent-session-id", "x-session-affinity", "x-session-id",
            "x-parent-session-id")


def _shape(r, sid, project_id, fresh):
    headers = {k.lower(): v for k, v in r["headers"].items()}
    body = r["body"] if isinstance(r["body"], dict) else {}
    session = headers.get("x-opencode-session", "")
    if session not in fresh:
        fresh.append(session)
    agent = headers.get("user-agent", "")
    return {
        "system": [m.get("content") for m in body.get("messages", []) if m.get("role") == "system"],
        "messages": [m for m in body.get("messages", []) if m.get("role") != "system"],
        "tools": sorted(t.get("function", {}).get("name", "?") for t in body.get("tools", []) or []),
        "tool_choice": body.get("tool_choice"),
        "cache": {k: body.get(k) for k in ("prompt_cache_key", "safety_identifier") if k in body},
        "session": {"looksLikeSession": bool(re.fullmatch(r"ses_[0-9A-Za-z]+", session)), "isParent": session == sid,
                    "fresh": fresh.index(session)},
        "affinity": sorted(h for h in AFFINITY if h in headers),
        "userAgent": re.sub(r"^opencode/[^/]+/[^/]+/", "opencode/<channel>/<version>/", agent),
        "projectMatches": headers.get("x-opencode-project") == project_id,
        "client": headers.get("x-opencode-client"),
        "provider": headers.get("x-test-provider"),
        "http": headers.get("x-test-http"),
        "seen": headers.get("x-test-seen", "").replace(sid, "<parent>"),
    }


@scenario("cma267")
def cma267_llm_request(ctx):
    """three llm() calls (system text, none, and a schema answered first time): each request's system and messages,
    tools and tool choice, cache keys, session and affinity headers, client headers and what the provider hooks
    saw; then the parent's usage events and token totals."""
    ctx.env_extra["OCD_BUN_PATH"] = BUN
    usage = {"prompt_tokens": 42, "completion_tokens": 1}
    ctx.set_script([
        {"match": "SCRIPT-DONE", "text": "Done."},
        {"match": "run the script", "tools": [execute(SCRIPT, "call_script")]},
        {"match": "PLAIN: Save crashes.", "text": "bug", "usage": usage},
        {"match": "PLAIN: Say ok", "text": "ok", "usage": usage},
        {"match": "CLASSIFY: the weather", "tools": [{"name": "respond", "id": "r1", "args": {"k": "fine"}}], "usage": usage},
    ])
    ctx.make_project(files=plugin_files("llm267-plugin"), config_extra=FLAG)
    ctx.start()
    sid = ctx.create_session()
    ctx.prompt(sid, "run the script", timeout=120)
    messages = ctx.data("messages", "GET", f"/api/session/{sid}/message", record=False)
    ctx.rec("execute", [part.get("state", {}).get("content") for m in messages if m.get("type") == "assistant"
                        for part in m.get("content", []) if part.get("type") == "tool" and part.get("id") == "call_script"])
    session = ctx.data("session", "GET", f"/api/session/{sid}", record=False) or {}
    project_id = session.get("projectID")
    fresh = []
    calls = [_shape(r, sid, project_id, fresh) for r in ctx.mock.main_requests()
             if any(m in json.dumps(r["body"]) for m in ("PLAIN:", "CLASSIFY:")) and "run the script" not in json.dumps(r["body"])]
    ctx.rec("llm.requests", calls)
    ctx.rec("usage", [{"source": (e.get("data") or {}).get("source"), "input": ((e.get("data") or {}).get("tokens") or {}).get("input")}
                      for e in ctx.events() if e.get("type") == "session.usage.recorded"
                      and (e.get("data") or {}).get("sessionID") == sid])
    ctx.rec("tokens", (session.get("tokens") or {}).get("input"))
