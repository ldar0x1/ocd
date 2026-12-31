"""opencode 2.7.0's foundation (batch S0 of the 2.7.0 catch-up): the OpenAPI document's operations (no
`experimental.location.scratch`), event types and schema changes (`Model.ToolUpdate`, `supportsToolUpdates`, the voice
token's `expiresAt`), the flag registry (`tool_updates` and `side_threads` added, `no_project` gone, every flag read
from the highest-priority config document that sets that key, #75956), the config keys and their schema text, the
database schema with migration 81 `20261228052453_tool_state` (fresh, and over a database as 2.6.7 left it), what is
left of scratch folders now that they can no longer be made (#75716), and timestamps outside the date range, which
fail decoding (#75521).

Compared against the official 2.7.0 binary. No scenario turns on `machines`: every `OPENCODE_FLAGS` with `all` names
`-machines` (the harness refuses it otherwise), and every `all_flags` in a config file sets `machines: false`.

Masks for what later batches of the catch-up still owe. Each is left out of both dumps, so the scenario compares
everything else; the batch named removes its entry (and the group must stay identical without it):
"""
import json
import os
import sqlite3
import time
import uuid

from parity.artifact import database
from parity.config251 import _write_global
from parity.foundation251 import _restart, _schema, _sub
from parity.registry import scenario

METHODS = ("get", "put", "post", "delete", "patch")
MIGRATION = "20261228052453_tool_state"

# MASK (S27): 2.7.0's three side-thread operations, which ocd gets with their implementation. S27 empties this.
PENDING_OPERATIONS = {
    "experimental.session.side.create",
    "experimental.session.side.list",
    "experimental.session.side.metadata",
}

# MASK: the five flags 2.7.0 graduates. ocd keeps each as a flag (in the registry, the config schema and the
# OpenAPI document) until the batch that makes its behaviour unconditional removes it, and its entry here:
PENDING_FLAGS = {
    "subagent_join": "S2",
    "codemode_shell_timeout": "S2",
    "compaction_jobs": "S3",
    "opencode_api": "S10",
    "litellm_gateways": "S15",
}


def _enum_of(v):
    if isinstance(v, dict):
        if isinstance(v.get("enum"), list) and len(v["enum"]) > 1:
            return v["enum"]
        return next((e for e in map(_enum_of, v.values()) if e), None)
    if isinstance(v, list):
        return next((e for e in map(_enum_of, v) if e), None)
    return None


def _resolve(doc, schema, depth=0):
    """A schema with its `$ref`s replaced by what they name (a binary names and deduplicates schemas differently at
    runtime, so names are not compared)."""
    if depth > 8:
        return "<deep>"
    if isinstance(schema, dict):
        ref = schema.get("$ref")
        if isinstance(ref, str) and ref.startswith("#/components/schemas/"):
            return _resolve(doc, doc["components"]["schemas"].get(ref.rsplit("/", 1)[1], {}), depth + 1)
        return {k: _resolve(doc, v, depth + 1) for k, v in schema.items()}
    if isinstance(schema, list):
        return [_resolve(doc, v, depth + 1) for v in schema]
    return schema


def _find(v, pred):
    """Every object schema `pred` accepts, wherever it is nested, in document order."""
    out = []
    if isinstance(v, dict):
        if pred(v):
            out.append(v)
        for x in v.values():
            out += _find(x, pred)
    elif isinstance(v, list):
        for x in v:
            out += _find(x, pred)
    return out


def _unmasked(experimental):
    """A config's `experimental` block without the flags that are still to graduate (see PENDING_FLAGS)."""
    if not isinstance(experimental, dict):
        return experimental
    return {k: v for k, v in experimental.items() if k not in PENDING_FLAGS}


def _flags(ctx, label, directory=None):
    _, body = ctx.call(label, "GET", "/api/experimental/flag", record=False,
                       **({"headers": {"x-opencode-directory": directory}} if directory else {}))
    ctx.rec(label, body.get("data") if isinstance(body, dict) and "data" in body else body)


@scenario("foundation270")
def foundation270_openapi(ctx):
    """/openapi.json: every operation with its method and path (2.7.0 has 216: no `experimental.location.scratch`;
    the three `experimental.session.side.*` are masked until S27), the `types` of `GET /api/event` (unchanged), the
    `experimental` config keys in order with their descriptions, from every object schema with `all_flags`
    (`tool_updates` after `model_speeds`, `side_threads` last, no `no_project`; the five graduating flags masked), and
    the schemas 2.7.0 changes: `Model.ToolUpdate` wherever `supportsToolUpdates` names it, the voice token's
    `expiresAt`, and the automation trigger's description."""
    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    status, _, doc = ctx.server.request("GET", "/openapi.json")
    ops = sorted(f"{m.upper()} {p} {o['operationId']}" for p, item in doc["paths"].items()
                 for m, o in item.items() if m in METHODS and o["operationId"] not in PENDING_OPERATIONS)
    ctx.rec("openapi", {"status": status, "operations": len(ops)})
    ctx.rec("openapi.operations", ops)
    ctx.rec("openapi.scratch", [p for p in doc["paths"] if "scratch" in p])
    params = doc["paths"]["/api/event"]["get"].get("parameters", [])
    types = next((p for p in params if p.get("name") == "types"), {})
    ctx.rec("event.types", _enum_of(types.get("schema")) or [])
    schemas = doc["components"]["schemas"]
    described = {json.dumps([[k, (p or {}).get("description")] for k, p in s["properties"].items()
                             if k not in PENDING_FLAGS])
                 for s in _find(schemas, lambda s: isinstance(s.get("properties"), dict) and "all_flags" in s["properties"])}
    ctx.rec("config.experimental.descriptions", [json.loads(d) for d in sorted(described)])
    updates = {json.dumps(_resolve(doc, s["properties"]["supportsToolUpdates"]), sort_keys=True)
               for s in _find(schemas, lambda s: isinstance(s.get("properties"), dict) and "supportsToolUpdates" in s["properties"])}
    ctx.rec("model.supportsToolUpdates", [json.loads(u) for u in sorted(updates)])
    expires = {json.dumps(_resolve(doc, s["properties"]["expiresAt"]), sort_keys=True)
               for s in _find(schemas, lambda s: isinstance(s.get("properties"), dict)
                              and "expiresAt" in s["properties"] and "protocols" in s["properties"])}
    ctx.rec("voice.expiresAt", [json.loads(e) for e in sorted(expires)])
    triggers = {s["description"] for s in _find(schemas, lambda s: isinstance(s.get("description"), str)
                                                and s["description"].startswith("When it runs: "))}
    ctx.rec("automation.trigger.description", sorted(triggers))


@scenario("foundation270")
def foundation270_flags(ctx):
    """GET /api/experimental/flag reports `full_codemode`, `mcp_apps`, `sidebar_multi_select` and `side_threads`: off
    by default in a release build, on where a directory's config turns them on, and with `OPENCODE_FLAGS=all`; naming
    `tool_updates`, the removed `no_project` or a graduated flag changes nothing there."""
    ctx.set_script([])
    ctx.make_project()
    on = _sub(ctx, "on", {"sidebar_multi_select": True, "side_threads": True, "mcp_apps": True, "tool_updates": True,
                          "no_project": True, "subagent_join": False, "litellm_gateways": True})
    ctx.start()
    ctx.booted()
    _flags(ctx, "flag")
    _flags(ctx, "flag.config", on)
    for flags in ["all,-machines", "all,-machines,-side_threads", "tool_updates,side_threads", "no_project,mcp_apps",
                  "-full_codemode,-sidebar_multi_select,-side_threads",
                  "subagent_join,codemode_shell_timeout,opencode_api,compaction_jobs,litellm_gateways",
                  "all,-machines,-no_project,-subagent_join"]:
        _restart(ctx, flags)
        _flags(ctx, f"flag.env.{flags}")
        _flags(ctx, f"flag.env.{flags}.config", on)


@scenario("foundation270")
def foundation270_flag_priority(ctx):
    """Each flag is read from the highest-priority document that sets that key (#75956): a project's `experimental`
    block hides only the flags it names, so the global file's `mcp_apps` and `side_threads` survive a project that sets
    `subagent_depth`, a project's own `false` still wins, a global `all_flags` reaches a project that sets other keys,
    and a global per-flag `false` survives a project's `all_flags`."""
    ctx.set_script([])
    ctx.make_project()
    depth = _sub(ctx, "depth", {"subagent_depth": 2})
    off = _sub(ctx, "off", {"mcp_apps": False, "full_codemode": True})
    empty = _sub(ctx, "empty", {})
    every = _sub(ctx, "every", {"all_flags": True, "machines": False})
    _write_global(ctx, '{\n  $PROVIDERS,\n  "experimental": { "mcp_apps": true, "side_threads": true, "sidebar_multi_select": false }\n}\n')
    ctx.start()
    ctx.booted()
    for label, directory in [("global", None), ("depth", depth), ("off", off), ("empty", empty), ("every", every)]:
        _flags(ctx, f"flag.{label}", directory)
    _restart(ctx, "-mcp_apps,full_codemode")
    for label, directory in [("global", None), ("depth", depth), ("off", off), ("every", every)]:
        _flags(ctx, f"flag.env.{label}", directory)
    ctx.stop()
    _write_global(ctx, '{\n  $PROVIDERS,\n  "experimental": { "all_flags": true, "machines": false, "side_threads": false }\n}\n')
    ctx.env_extra.pop("OPENCODE_FLAGS", None)
    ctx.start()
    ctx.booted()
    for label, directory in [("global", None), ("depth", depth), ("off", off)]:
        _flags(ctx, f"flag.all_flags.{label}", directory)


@scenario("foundation270")
def foundation270_config(ctx):
    """The config keeps `tool_updates` and `side_threads` in schema order (`tool_updates` after `model_speeds`,
    `side_threads` after `sidebar_multi_select`) and drops the removed `no_project` like any unknown key; one of the
    new keys that isn't a boolean is dropped (in its own directory, so the rest of the document stays). The five
    graduating flags are named too and left out of the comparison until their batches (see PENDING_FLAGS)."""
    ctx.set_script([])
    ctx.make_project(config_extra={"experimental": {
        "side_threads": True, "sidebar_multi_select": False, "no_project": True, "tool_updates": False,
        "model_speeds": True, "sqlite_fts": False,
        "subagent_join": True, "codemode_shell_timeout": False, "opencode_api": True, "compaction_jobs": True,
        "litellm_gateways": False,
    }})
    bad = _sub(ctx, "bad", {"tool_updates": "yes", "side_threads": 1, "no_project": "on", "portkey": True})
    ctx.start()
    ctx.booted()
    for label, headers in [("config", {}), ("config.bad", {"x-opencode-directory": bad})]:
        status, body = ctx.call(label, "GET", "/api/config", record=False, **({"headers": headers} if headers else {}))
        entries = body.get("data") if isinstance(body, dict) and "data" in body else body
        if not isinstance(entries, list):
            ctx.rec(f"{label}.experimental", {"status": status, "body": body})
            continue
        blocks = []
        for entry in entries:
            experimental = (entry.get("info") or {}).get("experimental") if isinstance(entry, dict) else None
            if experimental is not None:
                kept = _unmasked(experimental)
                # The dump sorts keys, so the order the document was encoded in is recorded on its own.
                blocks.append({"path": entry.get("path"), "keys": list(kept), "experimental": kept})
        ctx.rec(f"{label}.experimental", {"status": status, "blocks": blocks})


@scenario("foundation270", timeout=240)
def foundation270_schema(ctx):
    """A fresh database's schema (81 migrations: `tool_blob` and `tool_state`, with the SQL each table was made from),
    then the same database taken back to 2.6.7 (the two tables and the migration record removed, a session kept) and
    started again: the migration runs whatever the flags, the schema matches the fresh one and the session survives."""
    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session(title="Kept")
    ctx.stop()
    path = database(ctx)
    fresh = _schema(path)
    ctx.rec("schema.fresh", fresh)

    def tables():
        con = sqlite3.connect(path)
        try:
            return [list(r) for r in con.execute(
                "SELECT name, sql FROM sqlite_master WHERE type = 'table' AND name LIKE 'tool\\_%' ESCAPE '\\' ORDER BY name")]
        finally:
            con.close()

    ctx.rec("schema.fresh.tool-tables", tables())
    con = sqlite3.connect(path)
    try:
        con.execute("DROP TABLE tool_state")
        con.execute("DROP TABLE tool_blob")
        con.execute("DELETE FROM migration WHERE id = ?", (MIGRATION,))
        con.commit()
        ctx.rec("schema.2.6.7.migrations", con.execute("SELECT count(*) FROM migration").fetchone()[0])
    finally:
        con.close()
    ctx.start()
    status, body = ctx.call("session.get", "GET", f"/api/session/{sid}", record=False)
    ctx.rec("session.kept", {"status": status, "title": (body.get("data") or {}).get("title")
                             if isinstance(body, dict) else body})
    ctx.stop()
    migrated = _schema(path)
    ctx.rec("schema.migrated.equals.fresh", migrated == fresh)
    if migrated != fresh:
        ctx.rec("schema.migrated", migrated)
    ctx.rec("schema.migrated.tool-tables", tables())


@scenario("foundation270")
def foundation270_scratch(ctx):
    """`experimental.location.scratch` is gone (#75716): an unknown route, though the project's config still names
    `no_project`, and nothing is made under `<data>/scratch`. Scratch folders the experiment made keep working: a UUID v4 folder right under `<data>/scratch` is
    its own `scratch-<uuid>` project, never listed or editable as a project, and a session there moves into a listed
    folder; a folder there with another name, or one nested in a scratch folder, is an ordinary directory."""
    ctx.set_script([])
    ctx.make_project(config_extra={"experimental": {"no_project": True}})
    target = os.path.join(ctx.work, "target")
    os.makedirs(target, exist_ok=True)
    target = os.path.realpath(target)
    ctx.start()
    ctx.booted()
    # Every request below is for the project, whose config still names `no_project`.
    route = "/api/experimental/location/scratch"
    ctx.call("scratch.route", "POST", route)
    ctx.call("scratch.route.body", "POST", route, {"x": 1})
    ctx.call("scratch.route.get", "GET", route)
    ctx.call("scratch.route.missing-location", "POST", route,
             headers={"x-opencode-directory": os.path.join(ctx.project, "nowhere")})
    root = os.path.realpath(os.path.join(ctx.state, "data", "opencode"))
    ctx.rec("scratch.route.made-nothing", not os.path.exists(os.path.join(root, "scratch")))

    def folder(name):
        directory = os.path.join(root, "scratch", name)
        os.makedirs(directory, exist_ok=True)
        return directory

    def create(label, directory):
        status, _, body = ctx.server.request("POST", "/api/session", {"location": {"directory": directory}})
        info = (body or {}).get("data", {}) if isinstance(body, dict) else {}
        project = info.get("projectID", "")
        ctx.rec(label, {"status": status, "scratch": project.startswith("scratch-"),
                        "project-matches-folder": project == "scratch-" + os.path.basename(directory),
                        "location": info.get("location", {}).get("directory") == directory})
        return info

    first, second = folder(str(uuid.uuid4())), folder(str(uuid.uuid4()))
    sessions = [create("session.create", d) for d in (first, second)]
    ctx.rec("session.projects.distinct", sessions[0].get("projectID") != sessions[1].get("projectID"))
    create("session.not-a-uuid", folder("not-a-uuid"))
    # A version 1 UUID is no scratch folder.
    create("session.uuid-v1", folder("1b4e28ba-2fa1-11d2-883f-0016d3cca427"))
    nested = os.path.join(first, "inner")
    os.makedirs(nested, exist_ok=True)
    create("session.nested", nested)
    _, _, projects = ctx.server.request("GET", "/api/project?archived=true")
    ctx.rec("project.list.scratch", sorted({p.get("id", "").startswith("scratch-") for p in projects or []
                                            if isinstance(p, dict)}))
    pid = sessions[0].get("projectID")
    status, _, body = ctx.server.request("PATCH", f"/api/project/{pid}", {"name": "x"})
    if isinstance(body, dict) and isinstance(body.get("data"), dict):
        body["data"] = {k: (v.replace(pid, "<project>") if isinstance(v, str) else v) for k, v in body["data"].items()}
    ctx.rec("project.update", {"status": status, "body": body})
    sid = sessions[0].get("id")
    status, _, _ = ctx.server.request("POST", f"/api/session/{sid}/move", {"directory": target})
    ctx.rec("move", status)
    moved = {}
    for _ in range(100):
        _, _, got = ctx.server.request("GET", f"/api/session/{sid}")
        moved = (got or {}).get("data", {}) if isinstance(got, dict) else {}
        if moved.get("location", {}).get("directory") == target:
            break
        time.sleep(0.1)
    ctx.rec("moved", {"location": moved.get("location", {}).get("directory") == target,
                      "scratch": str(moved.get("projectID", "")).startswith("scratch-")})
    _, _, got = ctx.server.request("GET", f"/api/session/{sessions[1].get('id')}")
    other = (got or {}).get("data", {}) if isinstance(got, dict) else {}
    ctx.rec("other.stays", {"location": other.get("location", {}).get("directory") == second,
                            "project": other.get("projectID") == sessions[1].get("projectID")})
    _, _, projects = ctx.server.request("GET", "/api/project")
    ctx.rec("project.list.target", any(isinstance(p, dict) and target in (p.get("worktree"), p.get("canonical"))
                                       for p in projects or []))


@scenario("foundation270")
def foundation270_timestamps(ctx):
    """Timestamps outside the date range (±8,640,000,000,000,000 ms) fail decoding (#75521): `session.view`'s `idle`
    at the limits and past them, not a number, and for a session that doesn't exist (the body is decoded first); what
    the statistics route answers for a `from` or `to` at and past the limits; and an import whose session or message
    times are past them. (A JSON number too large for a double, such as `1e400`, is left out: upstream reads it as
    Infinity and reports `Expected a finite number`, ocd's JSON parser refuses the body; both answer 400.)"""
    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session()
    view = f"/api/session/{sid}/view"
    limit = 8_640_000_000_000_000
    for label, raw in [
        ("zero", "0"), ("now", "1767139200000"), ("max", str(limit)), ("min", str(-limit)),
        ("fraction", "1767139200000.5"), ("past-max", str(limit + 1)), ("past-min", str(-limit - 1)),
        ("1e16", "1e16"), ("-1e16", "-1e16"), ("string", '"not-a-number"'),
        ("numeric-string", '"0"'), ("null", "null"),
    ]:
        status, _, body = ctx.server.request("POST", view, raw_body=('{"idle": %s}' % raw).encode(),
                                             headers={"content-type": "application/json"})
        ctx.rec(f"view.{label}", {"status": status, "body": body})
    ctx.call("view.missing", "POST", view, {})
    missing = "/api/session/ses_000000000000aaaaaaaaaaaaaa/view"
    ctx.call("view.unknown-session", "POST", missing, {"idle": 0})
    ctx.call("view.unknown-session.past-max", "POST", missing, {"idle": 1e16})
    # The statistics route takes its range as numbers and answers with dates. Ranges are kept a millisecond or two
    # long: a wide one is walked day by day (both binaries take minutes over `from=0&to=8640000000000000`), and an
    # infinite one never ends.
    stats = "/api/experimental/session/stats"
    for label, query in [
        ("in-range", "from=0&to=1"),
        ("at-max", f"from={limit - 1}&to={limit}"),
        ("at-min", f"from={-limit}&to={-limit + 1}"),
        ("to.past-max", f"from={limit - 1}&to={limit + 1}"),
        ("from.past-min", f"from={-limit - 1}&to={-limit}"),
        ("both.past-max", f"from={limit + 1}&to={limit + 2}"),
        ("to.1e16", "from=9999999999999998&to=1e16"),
        ("from.-1e16", "from=-1e16&to=-9999999999999998"),
        # The range itself is checked first: one that doesn't end after it starts is refused wherever it lies.
        ("equal.max", f"from={limit}&to={limit}"),
        ("inverted.past-max", f"from={limit + 2}&to={limit + 1}"),
        ("inverted.past-min", f"from={-limit - 1}&to={-limit - 2}"),
    ]:
        status, body = ctx.call(f"stats.{label}", "GET", f"{stats}?{query}", record=False)
        if isinstance(body, dict) and isinstance(body.get("data"), dict):
            body = {"range": body["data"].get("range"), "sessions": body["data"].get("sessions")}
        elif isinstance(body, dict) and "ref" in body:
            body = {**body, "ref": "<ref>"}
        ctx.rec(f"stats.{label}", {"status": status, "body": body})
    # An import decodes the session's and its messages' times the same way.
    ctx.set_script([{"text": "Exported."}])
    ctx.prompt(sid, "export me")
    _, exported = ctx.call("export", "GET", f"/api/experimental/session/{sid}/export", record=False)
    data = (exported or {}).get("data", exported) if isinstance(exported, dict) else {}
    ctx.rec("export.shape", sorted(data) if isinstance(data, dict) else data)
    ctx.call("remove", "DELETE", f"/api/session/{sid}")

    def changed(path, value):
        copy = json.loads(json.dumps(data))
        node = copy
        for key in path[:-1]:
            node = node[key]
        node[path[-1]] = value
        return copy

    messages = data.get("messages") if isinstance(data, dict) else None
    info = next((k for k in ("info", "session") if isinstance(data, dict) and isinstance(data.get(k), dict)), None)
    probes = []
    if info:
        probes += [("session.created.past-max", [info, "time", "created"], limit + 1),
                   ("session.updated.1e16", [info, "time", "updated"], 1e16),
                   ("session.created.max", [info, "time", "created"], limit)]
    if isinstance(messages, list) and messages:
        probes += [("message.created.past-max", ["messages", 0, "time", "created"], limit + 1),
                   ("message.created.past-min", ["messages", len(messages) - 1, "time", "created"], -limit - 1)]
    for label, path, value in probes:
        status, body = ctx.call(f"import.{label}", "POST", "/api/experimental/session/import",
                                changed(path, value), record=False)
        if isinstance(body, dict) and "ref" in body:
            body = {**body, "ref": "<ref>"}
        ctx.rec(f"import.{label}", {"status": status, "body": body if status != 200 else "<imported>"})
        if status == 200:
            ctx.call(f"import.{label}.remove", "DELETE", f"/api/session/{sid}", record=False)
