"""opencode 2.7.0's plugins, skills and small tools (batch S11 of the 2.7.0 catch-up), against the official 2.7.0 binary:

- the definition of every built-in tool, offered directly and in Code Mode, and the per-model system prompts (the Trinity
  override is gone, #69238);
- `write`'s file diff in its result (#74327), `patch`'s Add File over an existing file (#68594), globs that start with
  `./` (#76150), patterns ripgrep refuses to build (#73825), `automation.update` with nothing to change (#73649), and
  diffs whose `a/` and `b/` prefixes no Git config changes;
- plugins: host methods that answer from the location their input names (#76286), a session's permissions and forms where
  it lives (#76420, #76421), disk and MCP skills before plugins (#76371), linked plugin folders and files (#76149,
  #76155), and folders that are not the server's (#74971, #76149).
"""
import json
import os
import shutil
import time

from parity import plugins
from parity.loop import run_prompt
from parity.registry import scenario
from parity.tools22 import gpt_provider

# MASK: definitions the batch named here still owes. Each is left out of both dumps, so the scenarios compare every
# other tool; the batch removes its entry.
PENDING = {"shell": "S2", "subagent": "S2"}
PENDING_CODEMODE = {"tools.opencode.session.search": "S26", "tools.opencode.session.read": "S26"}


def call(name, args, id):
    return {"name": name, "args": args, "id": id}


def execute(code, id):
    return call("execute", {"code": code}, id)


# Every Code Mode tool with its description and signature, whatever the catalog shows.
SEARCH_ALL = "const found = search({ query: \"\", limit: 500 }); return found.items ?? found"


def _definitions(ctx, label="definitions"):
    """The tools of the first model request, and the Code Mode tools `search` found."""
    requests = ctx.mock.main_requests()
    tools = [t["function"] for t in requests[0]["body"].get("tools") or []]
    ctx.rec(f"{label}.names", [t["name"] for t in tools])
    ctx.rec(f"{label}.direct", [t for t in tools if t["name"] not in PENDING])


def _search(ctx, label="definitions.codemode"):
    for request in ctx.mock.main_requests():
        for message in request["body"].get("messages", []):
            if message.get("role") == "tool" and message.get("tool_call_id") == "call_search":
                text = message["content"] if isinstance(message["content"], str) else json.dumps(message["content"])
                try:
                    text = [t for t in json.loads(text) if t["path"] not in PENDING_CODEMODE]
                except ValueError:
                    pass
                ctx.rec(label, text)
                return
    ctx.rec(label, None)


def _definition_run(ctx, extra, label="definitions"):
    ctx.set_script([{"tools": [execute(SEARCH_ALL, "call_search")]}, {"text": "Done."}])
    ctx.make_project(config_extra={"tools": {"maxBytes": 400000, "maxLines": 20000}, **extra})
    ctx.start()
    sid = ctx.create_session()
    ctx.prompt(sid, "list the tools")
    _definitions(ctx, label)
    _search(ctx, f"{label}.codemode")
    ctx.stop()


@scenario("tools270")
def tools270_definitions(ctx):
    """Every tool the default setup offers, directly (`edit`, `write`, `read`, `glob`, `grep`, `skill`, `todowrite`,
    `websearch`, `execute`, ...) and in Code Mode (`automation.*`, `opencode.*`, `read`, `edit`, `write`, ...) with its
    description, input and output. `shell` and `subagent` are masked until S2."""
    _definition_run(ctx, {})


@scenario("tools270")
def tools270_definitions_patch(ctx):
    """The same for a GPT model, which patches instead of editing."""
    _definition_run(ctx, gpt_provider(ctx.mock.port, {"gpt-9": {"name": "GPT Nine", "limit": {"context": 400000, "output": 4096}}}))


@scenario("tools270")
def tools270_definitions_optin(ctx):
    """The tools of the opt-in flags with texts of their own: `todowrite`, `artifact_*` (and `session.search`
    and `session.read`, masked until S26). Full Code Mode's are S25's, `machines` stays off."""
    _definition_run(ctx, {"experimental": {"todo": True, "artifacts": True, "sqlite_fts": True}})


@scenario("tools270")
def tools270_prompts(ctx):
    """The system prompt of a model named Trinity (the fallback one since 2.7.0), of one that mentions another family,
    and of the plain mock model."""
    models = {m: {"name": m, "limit": {"context": 100000, "output": 4096}}
              for m in ("trinity-large", "trinity-gpt", "plain")}
    provider = gpt_provider(ctx.mock.port, models)
    ctx.set_script([{"text": "One."}, {"text": "Two."}, {"text": "Three."}])
    ctx.make_project(config_extra={**provider, "model": "mock/plain"})
    ctx.start()
    for model in models:
        sid = ctx.create_session(label=f"session.{model}", model={"providerID": "mock", "id": model})
        ctx.prompt(sid, "hello", label=f"prompt.{model}")
    for request in ctx.mock.main_requests():
        system = [m["content"] for m in request["body"]["messages"] if m.get("role") == "system"]
        ctx.rec(f"system.{request['body']['model']}", system)


FORMATTER = {"formatter": {"upper": {"command": ["sh", "-c", "tr a-z A-Z < \"$1\" > \"$1.t\" && mv \"$1.t\" \"$1\"", "sh",
                                                 "$FILE"], "extensions": [".up"]}}}


@scenario("tools270")
def tools270_write(ctx):
    """`write` creates, overwrites, rewrites the same text and is formatted: the result's metadata has the file's diff,
    as left on disk. A file outside the project, by absolute path."""
    outside = os.path.join(ctx.work, "outside.txt")
    if os.path.exists(outside):  # the other binary's
        os.remove(outside)
    run_prompt(ctx, [
        {"tools": [call("write", {"path": "src/new.txt", "content": "created\n"}, "call_create")]},
        {"tools": [call("write", {"path": "old.txt", "content": "after\nkept\n"}, "call_overwrite")]},
        {"tools": [call("write", {"path": "old.txt", "content": "after\nkept\n"}, "call_same")]},
        {"tools": [call("write", {"path": "a.up", "content": "format me\n"}, "call_format")]},
        {"tools": [call("write", {"path": "$PROJECT/../outside.txt", "content": "out\n"}, "call_outside")]},
        {"text": "Done."},
    ], text="write", files={"old.txt": "before\nkept\n"},
        config_extra={"permission": {"edit": "allow", "external_directory": "allow"}, **FORMATTER})


@scenario("tools270")
def tools270_patch_add(ctx):
    """`patch` with Add File over an existing file (`M`, with the removed text in the diff), over a file the same patch
    added, deleted or moved here, and over a folder."""
    def patch(*lines):
        return {"patchText": "\n".join(["*** Begin Patch", *lines, "*** End Patch"])}
    models = {"gpt-9": {"name": "GPT Nine", "limit": {"context": 100000, "output": 4096}}}
    run_prompt(ctx, [
        {"tools": [call("patch", patch("*** Add File: existing.txt", "+replacement"), "call_over")]},
        {"tools": [call("patch", patch("*** Add File: twice.txt", "+one", "*** Add File: twice.txt", "+two"), "call_twice")]},
        {"tools": [call("patch", patch("*** Delete File: gone.txt", "*** Add File: gone.txt", "+back"), "call_back")]},
        {"tools": [call("patch", patch("*** Update File: from.txt", "*** Move to: to.txt", "@@", "-a", "+A",
                                       "*** Add File: to.txt", "+over", "*** Add File: from.txt", "+new"), "call_moved")]},
        {"tools": [call("patch", patch("*** Add File: folder", "+text"), "call_folder")]},
        {"text": "Done."},
    ], text="patch", files={"existing.txt": "sentinel\n", "gone.txt": "was\n", "from.txt": "a\nb\n", "folder/x.txt": "x\n"},
        config_extra=gpt_provider(ctx.mock.port, models))


@scenario("tools270")
def tools270_search(ctx):
    """`glob` and `grep` with a leading `./`, a negated one and a bare one; patterns ripgrep refuses (a literal newline, a
    regex over its size limit, a parse error); `read` with a limit of 0."""
    files = {"root.ts": "needle\n", "src/a.ts": "needle\n", "other/b.ts": "needle\n"}
    run_prompt(ctx, [
        {"tools": [call("glob", {"pattern": "./src/**/*.ts"}, "call_glob")]},
        {"tools": [call("glob", {"pattern": "./*.ts"}, "call_glob_root")]},
        {"tools": [call("glob", {"pattern": "././/other/*"}, "call_glob_twice")]},
        {"tools": [call("grep", {"pattern": "needle", "include": "./src/**/*.ts"}, "call_grep")]},
        {"tools": [call("grep", {"pattern": "foo\\nbar"}, "call_newline")]},
        {"tools": [call("grep", {"pattern": "a{1000}{1000}{1000}"}, "call_size")]},
        {"tools": [call("grep", {"pattern": "("}, "call_parse")]},
        {"tools": [call("read", {"path": "root.ts", "limit": 0}, "call_limit")]},
        {"text": "Done."},
    ], text="search", files=files)


@scenario("tools270")
def tools270_automation_update(ctx):
    """`automation.update` with only unknown keys, with nothing, with `state: null` and with an action."""
    code = "\n".join([
        "const made = await tools.automation.create({ name: \"ping\", trigger: { type: \"every\", every: \"2 hours\" }, action: { type: \"prompt\", prompt: \"ping\" } })",
        "const update = (changes) => tools.automation.update({ id: made.id, ...changes }).then((v) => [v.name, v.action.prompt, v.state ?? null], (e) => e.message)",
        "return [await update({ prompt: \"pong\" }), await update({}), await update({ state: null }), await update({ action: { type: \"prompt\", prompt: \"pong\" } })]",
    ])
    run_prompt(ctx, [{"tools": [execute(code, "call_update")]}, {"text": "Done."}], text="update",
               events=lambda e: e.get("type") != "session.tool.progress")  # throttled


@scenario("tools270")
def tools270_diff_prefixes(ctx):
    """`vcs.diff` in a repository whose config asks for other prefixes (`diff.mnemonicPrefix`, `diff.noprefix`,
    `diff.srcPrefix`): `a/` and `b/` stay."""
    ctx.set_script([])
    ctx.make_project(files={"keep.txt": "one\ntwo\n"}, git_repo=True)
    config = os.path.join(ctx.project, ".git", "config")
    with open(os.path.join(ctx.project, "keep.txt"), "w") as f:
        f.write("one\nthree\n")
    with open(os.path.join(ctx.project, "new.txt"), "w") as f:
        f.write("hello\n")
    ctx.start()
    ctx.booted()
    for name, text in [("plain", ""), ("mnemonic", "[diff]\n\tmnemonicPrefix = true\n"),
                       ("none", "[diff]\n\tmnemonicPrefix = false\n\tnoprefix = true\n"),
                       ("own", "[diff]\n\tnoprefix = false\n\tsrcPrefix = x/\n\tdstPrefix = y/\n")]:
        with open(config, "a") as f:
            f.write(text)
        ctx.call(f"diff.{name}", "GET", "/api/vcs/diff?mode=working")


def _probe(ctx, label, path, input):
    return ctx.call(label, "POST", "/api/rpc/fixture.probe/call", {"input": {"path": path, "input": input}})


def _failed(ctx, label, path, input):
    """A call that fails: 2.7.0 hands the plugin a tagged error without a message, ocd the API's text."""
    _, body = ctx.call(label, "POST", "/api/rpc/fixture.probe/call", {"input": {"path": path, "input": input}}, record=False)
    ctx.rec(label, {"failed": "error" in body["output"], "value": body["output"].get("value")})


def _two_projects(ctx):
    """A project whose `host-probe` plugin calls any host method, and another with a plugin that registers one of
    everything; waits until both plugins are in."""
    plugins.boot(ctx, ["./plugins/host-probe"], ["host-probe", "other-location"])
    other = os.path.join(ctx.work, "other")
    shutil.rmtree(other, ignore_errors=True)
    os.makedirs(other)
    shutil.copytree(os.path.join(ctx.project, "plugins", "other-location"), os.path.join(other, "plugins", "other-location"))
    with open(os.path.join(other, "opencode.json"), "w") as f:
        json.dump({"plugins": ["./plugins/other-location"]}, f)
    deadline = time.time() + 60
    while time.time() < deadline:
        _, body = ctx.call("ready", "POST", "/api/rpc/fixture.probe/call",
                           {"input": {"path": "websearch.providers", "input": {"location": {"directory": other}}}}, record=False)
        rows = ((body.get("output") or {}).get("value") or {}).get("data") or []
        if any(row["id"] == "other-search" for row in rows):
            # The browser plugin, among the last ones, adds its rules to every agent.
            _, body = ctx.call("ready", "POST", "/api/rpc/fixture.probe/call",
                               {"input": {"path": "agent.get", "input": {"agentID": "other-agent", "location": {"directory": other}}}}, record=False)
            if "browser" in json.dumps(body["output"]):
                return other
        time.sleep(0.3)
    raise RuntimeError("the plugins did not load")


@scenario("tools270")
def tools270_host_locations(ctx):
    """Every read of a plugin's context with a `location`, which a second project's plugin answers, and without one; then
    the session permissions and forms of a session in a third, unloaded project, which listing does not boot."""
    other = _two_projects(ctx)
    idle = os.path.join(ctx.work, "idle")
    shutil.rmtree(idle, ignore_errors=True)
    os.makedirs(idle)
    with open(os.path.join(idle, "opencode.json"), "w") as f:
        json.dump({"permissions": [{"action": "probe", "resource": "*", "effect": "ask"}]}, f)
    reads = [
        ("agent.get", {"agentID": "other-agent"}), ("command.list", {}), ("integration.get", {"integrationID": "other-integration"}),
        ("mcp.list", {}), ("model.default", {}), ("provider.get", {"providerID": "other-provider"}), ("reference.list", {}),
        ("vcs.get", {}), ("vcs.base", {}), ("vcs.branch.list", {}), ("vcs.status", {}), ("vcs.diff", {"mode": "working"}),
        ("websearch.query", {"query": "q", "providerID": "other-search"}),
    ]
    for path, input in reads:
        _probe(ctx, f"{path}.other", path, {**input, "location": {"directory": other}})
        (_failed if path == "websearch.query" else _probe)(ctx, f"{path}.own", path, input)
    # Long lists: only what the other project's plugin registered, and the location they name.
    for path, key, wanted in [("agent.list", "id", "other-agent"), ("integration.list", "id", "other-integration"),
                              ("model.list", "id", "other-model"), ("plugin.list", "id", "fixture.other"),
                              ("provider.list", "id", "other-provider"), ("skill.list", "id", "other-skill"),
                              ("websearch.providers", "id", "other-search")]:
        for label, input in [("other", {"location": {"directory": other}}), ("own", {})]:
            _, body = ctx.call(path, "POST", "/api/rpc/fixture.probe/call", {"input": {"path": path, "input": input}}, record=False)
            value = body["output"].get("value") or {}
            rows = value.get("data") or []
            ctx.rec(f"{path}.{label}", {"error": body["output"].get("error"), "location": value.get("location"),
                                        "rows": [r for r in rows if r.get(key) == wanted]})
    _, made = _probe(ctx, "session.create", "session.create", {"title": "Idle", "location": {"directory": idle}})
    sid = made["output"]["value"]["id"]
    _probe(ctx, "permission.list.idle", "permission.list", {"sessionID": sid})
    _probe(ctx, "form.list.idle", "session.form.list", {"sessionID": sid})
    ctx.call("location.list.idle", "GET", "/api/debug/location")
    fields = [{"key": "a", "type": "string"}]
    _, form = _probe(ctx, "form.create.idle", "session.form.create", {"sessionID": sid, "title": "Pick", "fields": fields})
    _probe(ctx, "form.list.loaded", "session.form.list", {"sessionID": sid})
    # The project's own rule asks. 2.7.0 answers by the rules loaded so far (denied at first, then allowed), so wait.
    deadline = time.time() + 60
    while time.time() < deadline:
        _, agents = ctx.call("ready", "GET", f"/api/agent?location[directory]={idle}", record=False)
        if all(any(rule["action"] == "probe" for rule in a["permissions"]) for a in agents["data"]):
            break
        time.sleep(0.3)
    _, asked = ctx.call("permission.create", "POST", f"/api/session/{sid}/permission", {"action": "probe", "resources": ["x"]})
    _probe(ctx, "permission.list.pending", "permission.list", {"sessionID": sid})
    key = {"sessionID": sid, "requestID": asked["data"]["id"]}
    _probe(ctx, "permission.get", "permission.get", key)
    _probe(ctx, "permission.reply", "permission.reply", {**key, "decision": "once"})
    _probe(ctx, "permission.list.replied", "permission.list", {"sessionID": sid})
    own = ctx.create_session()
    _probe(ctx, "form.create.own", "session.form.create", {"sessionID": own, "title": "Own", "fields": fields})
    time.sleep(1)
    ctx.rec("form.created", [e for e in ctx.events() if e.get("type") == "form.created"])


@scenario("tools270")
def tools270_host_integrations(ctx):
    """A plugin connects another project's integration with a key and with an OAuth code, and cancels an attempt; the same
    attempt looked up in its own project, and a code callback the plugin rejects."""
    other = _two_projects(ctx)
    base = {"location": {"directory": other}, "integrationID": "other-integration"}
    _probe(ctx, "connect.key", "integration.connect.key", {**base, "key": "secret"})
    _, attempt = _probe(ctx, "oauth.connect", "integration.oauth.connect", {**base, "methodID": "other-method"})
    attempt = {"attemptID": attempt["output"]["value"]["data"]["attemptID"]}
    _probe(ctx, "oauth.status", "integration.oauth.status", {**base, **attempt})
    _failed(ctx, "oauth.status.own", "integration.oauth.status", {"integrationID": "other-integration", **attempt})
    _probe(ctx, "oauth.cancel", "integration.oauth.cancel", {**base, **attempt})
    _failed(ctx, "oauth.status.cancelled", "integration.oauth.status", {**base, **attempt})
    for code in ("bad", "code"):
        _, attempt = _probe(ctx, f"oauth.connect.{code}", "integration.oauth.connect", {**base, "methodID": "other-method"})
        attempt = {"attemptID": attempt["output"]["value"]["data"]["attemptID"]}
        _probe(ctx, f"oauth.complete.{code}", "integration.oauth.complete", {**base, **attempt, "code": code})
        _probe(ctx, f"oauth.status.{code}", "integration.oauth.status", {**base, **attempt})
    _probe(ctx, "integration", "integration.get", base)


SKILL_SCOPE = """export default {
  id: "skill-scope",
  async setup(ctx) {
    await ctx.skill.transform((editor) => {
      editor.update("disk-skill", (skill) => { skill.autoinvoke = false })
      editor.update("compat-skill", (skill) => { skill.description = "Changed" })
      editor.remove("removed-skill")
      editor.add({ id: "denied-skill", name: "Denied", description: "Blocked by policy", path: "skill://denied-skill/SKILL.md", content: "denied" })
      editor.add({ id: "seen", name: "Seen", path: "skill://seen/SKILL.md", content: editor.list().map((skill) => skill.id).join(" ") })
    })
  },
}
"""


def _markdown(name, description):
    return f"---\nname: {name}\ndescription: {description}\n---\n# {name}\n"


@scenario("tools270")
def tools270_skill_order(ctx):
    """Skills on disk, in `.agents` and named `browser`, which a plugin lists, changes and removes before the policy; the
    whole skill and plugin lists in order, and the skill guidance the model gets."""
    ctx.env_extra["OCD_BUN_PATH"] = plugins.BUN
    ctx.set_script([{"tools": [call("skill", {"id": "browser"}, "call_browser")]}, {"text": "Done."}])
    ctx.make_project(files={
        ".opencode/skills/disk-skill/SKILL.md": _markdown("disk-skill", "From .opencode"),
        ".opencode/skills/browser/SKILL.md": _markdown("browser", "Custom browser"),
        ".opencode/skills/removed-skill/SKILL.md": _markdown("removed-skill", "Removed"),
        ".agents/skills/compat-skill/SKILL.md": _markdown("compat-skill", "From .agents"),
        "skill-scope/index.ts": SKILL_SCOPE,
    }, config_extra={"plugins": ["./skill-scope"],
                     "policies": [{"action": "skill.use", "resource": "denied-skill", "effect": "deny"}]})
    ctx.start()
    ctx.booted()
    ctx.settle("/api/skill")
    ctx.call("skill.list", "GET", "/api/skill")
    _, listed = ctx.call("plugin.list", "GET", "/api/plugin", record=False)
    # MASK: ChatGPT's plugin comes after OpenAI's in 2.7.0 (S16).
    ctx.rec("plugin.list", [[p["id"], p["source"], p["state"]] for p in listed["data"] if p.get("id") != "opencode.provider.chatgpt"])
    sid = ctx.create_session()
    ctx.prompt(sid, "use the browser skill")
    ctx.call("messages", "GET", f"/api/session/{sid}/message")
    ctx.rec("system", [m["content"] for m in ctx.mock.main_requests()[0]["body"]["messages"] if m.get("role") == "system"])


def _greeter(command):
    return (f"export default {{ id: \"greeter\", async setup(ctx) {{ await ctx.command.transform((editor) => "
            f"editor.add({{ name: {json.dumps(command)}, execute: async () => {{}} }})) }} }}\n")


def _external(ctx, label):
    _, body = ctx.call(label, "GET", "/api/plugin", record=False)
    ctx.rec(label, [p for p in body["data"] if p["source"]["type"] != "builtin"])


def _await_command(ctx, name, timeout=20):
    """Waits for a command, then records the plugins and which greetings exist."""
    deadline = time.time() + timeout
    while time.time() < deadline:
        _, body = ctx.call("command.list", "GET", "/api/command", record=False)
        names = [c["name"] for c in body["data"]]
        if name in names:
            break
        time.sleep(0.2)
    ctx.rec(f"commands.{name}", [n for n in names if n.startswith("greet-")])
    ctx.settle("/api/plugin")  # the list follows the command
    _external(ctx, f"plugins.{name}")


@scenario("tools270", timeout=180)
def tools270_linked_plugins(ctx):
    """A plugin folder and a plugin file that are links: pointed elsewhere (to sources of the same age), pointed back,
    their target replaced, and removed."""
    ctx.env_extra["OCD_BUN_PATH"] = plugins.BUN
    ctx.env_extra["OPENCODE_DISABLE_FILEWATCHER"] = "0"
    ctx.set_script([])
    store = os.path.join(ctx.work, "store")
    shutil.rmtree(store, ignore_errors=True)

    def write(path, command):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path + ".next", "w") as f:
            f.write(_greeter(command))
        os.utime(path + ".next", (1, 1))
        os.replace(path + ".next", path)

    for version in ("v1", "v2"):
        write(os.path.join(store, version, "index.js"), f"greet-{version}")
    ctx.make_project(files={".opencode/plugins/.keep": ""})
    link = os.path.join(ctx.project, ".opencode", "plugins", "greeter")
    os.symlink(os.path.join(store, "v1"), link)
    ctx.start()
    ctx.booted()
    _await_command(ctx, "greet-v1")
    for version in ("v2", "v1"):
        os.unlink(link)
        os.symlink(os.path.join(store, version), link)
        _await_command(ctx, f"greet-{version}")
    write(os.path.join(store, "v1", "index.js"), "greet-edited")
    _await_command(ctx, "greet-edited")
    os.unlink(link)
    write(os.path.join(store, "one.js"), "greet-one")
    write(os.path.join(store, "two.js"), "greet-two")
    link = os.path.join(ctx.project, ".opencode", "plugins", "single.js")
    os.symlink(os.path.join(store, "one.js"), link)
    _await_command(ctx, "greet-one")
    write(os.path.join(store, "one.js"), "greet-one-edited")
    _await_command(ctx, "greet-one-edited")
    os.unlink(link)
    os.symlink(os.path.join(store, "two.js"), link)
    _await_command(ctx, "greet-two")
    os.unlink(link)
    deadline = time.time() + 20
    while time.time() < deadline:
        _, body = ctx.call("plugin.list", "GET", "/api/plugin", record=False)
        if all(p["source"]["type"] == "builtin" for p in body["data"]):
            break
        time.sleep(0.2)
    _external(ctx, "plugins.removed")


@scenario("tools270")
def tools270_ignored_plugins(ctx):
    """Plugin folders in the project and in the config: with only a TUI part, with a native TUI `plugin.toml` (contract
    2.x) alone, beside a server and beside a legacy bundle, with a desktop `plugin.toml`, empty, missing, and with a server
    entry that leads outside the folder. Only those with a server or desktop part, and the missing one, are listed."""
    outside = os.path.join(ctx.work, "outside")
    shutil.rmtree(outside, ignore_errors=True)
    os.makedirs(outside)
    with open(os.path.join(outside, "index.js"), "w") as f:
        f.write(_greeter("greet-escaped"))
    native = "id = \"native\"\ncontract = \"2.0\"\n"
    base = ".opencode/plugins/"
    ctx.env_extra["OCD_BUN_PATH"] = plugins.BUN
    ctx.set_script([])
    ctx.make_project(files={
        base + "a-tui/tui.ts": "export default {}\n",
        base + "b-native/plugin.toml": native, base + "b-native/init.js": "export default {}\n",
        base + "c-native-server/plugin.toml": native, base + "c-native-server/index.js": _greeter("greet-c").replace("greeter", "c"),
        base + "d-native-legacy/plugin.toml": native, base + "d-native-legacy/gui-experimental.cjs": "module.exports = {}\n",
        base + "e-desktop/plugin.toml": "id = \"desktop\"\ncontract = \"1.0\"\n",
        base + "f-escaped/package.json": json.dumps({"name": "escaped", "type": "module", "exports": {".": "./sub/index.js"}}),
        base + "g-exports-tui/package.json": json.dumps({"name": "g", "exports": {"./tui": "./tui.js"}}),
        base + "g-exports-tui/index.js": _greeter("greet-g"),
        base + "h-exports-gui/package.json": json.dumps({"name": "h", "exports": {"./gui-experimental": "./gone.toml"}}),
        base + "i-plain.js": _greeter("greet-i").replace("greeter", "i"),
        "configured/plugin.toml": native,
        "empty/.keep": "",
    }, config_extra={"plugins": ["./configured", "./empty", "./missing"]})
    os.symlink(outside, os.path.join(ctx.project, base, "f-escaped", "sub"))
    ctx.start()
    ctx.booted()
    _await_command(ctx, "greet-c")
    _await_command(ctx, "greet-i")
