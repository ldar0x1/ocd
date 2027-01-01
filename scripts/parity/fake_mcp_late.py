#!/usr/bin/env python3
"""Stdio MCP servers whose answers come at awkward moments, for `mcp270` (upstream's `fixture/late-discovery.ts` and the
fake of `list-changed.test.ts`).

`fake_mcp_late.py LOG MODE`: answers `server/discover` only once the version probe has given up, and appends each
handshake it receives to LOG (`private` when the client declares roots, `shared` when not, `initialize`).
  modern  supports 2026-07-28 alone and says so to `initialize`
  dual    supports both eras and, like the Go SDK, counts discovery as the connection's `initialize`
  pinned  starts at once but leaves the first discovery of LOG unanswered
`fake_mcp_late.py LOG announce`: a legacy server that adds a tool and announces it while answering the first
`tools/list` with the list from before; each list is appended to LOG."""
import json
import os
import sys
import time

LOG, MODE = sys.argv[1], sys.argv[2]
SILENT = MODE == "pinned" and not os.path.exists(LOG)
SUPPORTED = ["2026-07-28", "2025-11-25"] if MODE == "dual" else ["2026-07-28"]
if MODE in ("modern", "dual"):
    time.sleep(6)  # the probe waits 5 s


def log(line):
    with open(LOG, "a") as f:
        f.write(line + "\n")


def send(message):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
    sys.stdout.flush()


discovered, lists = False, 0
for line in sys.stdin:
    request = json.loads(line)
    method, mid, params = request.get("method"), request.get("id"), request.get("params") or {}
    if mid is None:
        continue
    if method == "server/discover" and MODE != "announce":
        discovered = True
        capabilities = (params.get("_meta") or {}).get("io.modelcontextprotocol/clientCapabilities") or {}
        log("private" if "roots" in capabilities else "shared")
        if not SILENT:
            send({"id": mid, "result": {
                "resultType": "complete", "supportedVersions": SUPPORTED, "capabilities": {}, "ttlMs": 0, "cacheScope": "private",
                "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "late", "version": "1.0.0"}}}})
    elif method == "initialize":
        version = params.get("protocolVersion")
        if MODE == "announce" or (MODE == "dual" and not discovered):
            log("initialize")
            capabilities = {"tools": {"listChanged": True}} if MODE == "announce" else {}
            send({"id": mid, "result": {"protocolVersion": version, "capabilities": capabilities,
                                        "serverInfo": {"name": "late", "version": "1.0.0"}}})
            continue
        log("initialize")
        send({"id": mid, "error": {"code": -32603, "message": 'duplicate "initialize" received'} if MODE == "dual" else {
            "code": -32022, "message": "Unsupported protocol version", "data": {"supported": SUPPORTED, "requested": version}}})
    elif method == "tools/list" and MODE == "announce":
        lists += 1
        log("tools/list")
        tools = [{"name": "early", "inputSchema": {"type": "object"}}]
        if lists == 1:
            send({"method": "notifications/tools/list_changed"})
        else:
            tools.append({"name": "late", "inputSchema": {"type": "object"}})
        send({"id": mid, "result": {"tools": tools}})
    else:
        send({"id": mid, "error": {"code": -32601, "message": "Method not found"}})
