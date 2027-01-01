"""opencode 2.7.0's command line changes (batch S21 of the 2.7.0 catch-up), against the official 2.7.0 binary: `api`'s
output and header error (#75796, #72487), `models` and `debug agents` without an active plugin (#67954), `run --fork
--title` (#76368), secret values in the log (#72487), `stats` units (#76493), a terminal plugin without an install
directory (#69760) and the standalone server's readiness limit (#68571).

Commands that need an answer no healthy server gives talk to `Stub`, an API server on loopback; the others to the
binary's own server on a free port. Nothing reaches a background service or a provider."""
import base64
import hashlib
import http.server
import io
import json
import os
import re
import signal
import subprocess
import tarfile
import threading
import time

from parity.harness import PASSWORD, _s
from parity.registry import scenario


# The stack frames bun prints under an inspected error; ocd prints the error without them.
FRAME = re.compile(r"(?m)^ {4}at .*\((?:/\$bunfs/root/|node:)[^)]*\)\n?")


class Stub:
    """An API server on 127.0.0.1: `/api/info` answers, `routes` maps a path to `(status, content type, bytes)` or to a
    function of the call's number giving one, and anything else is an empty list. `log` has every request."""

    def __init__(self, routes=None):
        self.routes = routes or {}
        self.log = []
        stub = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def _answer(self):
                self.rfile.read(int(self.headers.get("content-length") or 0))
                path = self.path.split("?")[0]
                stub.log.append(f"{self.command} {path}")
                route = stub.routes.get(path)
                if callable(route):
                    route = route(stub.log.count(f"{self.command} {path}"))
                if route is None:
                    route = located([])
                    if path == "/api/info":
                        route = as_json({"version": "0.0.1", "pid": 0, "urls": [], "paths": {"tmp": "/tmp"}})
                status, ctype, body = route
                self.send_response(status)
                self.send_header("content-type", ctype)
                self.send_header("content-length", str(len(body)))
                self.end_headers()
                if self.command != "HEAD":
                    self.wfile.write(body)

            do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = do_HEAD = _answer

            def log_message(self, *args):
                pass

        self.http = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.http.daemon_threads = True
        self.url = f"http://127.0.0.1:{self.http.server_address[1]}"
        threading.Thread(target=self.http.serve_forever, daemon=True).start()

    def close(self):
        self.http.shutdown()
        self.http.server_close()


def as_json(value, status=200):
    return status, "application/json", json.dumps(value).encode()


def located(data):
    return as_json({"location": {"directory": "/workspace", "project": {"id": "proj_test", "directory": "/workspace"}},
                    "data": data})


def _stub(ctx, routes=None):
    ctx.set_script([])
    ctx.make_project()
    stub = Stub(routes)
    # Masked as the server's address.
    ctx.server_url = stub.url
    return stub


def _env(ctx):
    return dict(ctx.env(), PWD=ctx.project)


def _bytes(ctx, label, args, tty=False, env_extra=None):
    """One run with its exact stdout bytes, through a pipe or (`tty`) a terminal; stderr is always a pipe."""
    master = slave = None
    out = subprocess.PIPE
    if tty:
        master, slave = os.openpty()
        out = slave
    p = subprocess.Popen([ctx.binary, *args], cwd=ctx.project, env=dict(_env(ctx), **(env_extra or {})),
                         stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.PIPE)
    try:
        if tty:
            os.close(slave)
            chunks = []

            def drain():
                while True:
                    try:
                        chunk = os.read(master, 65536)
                    except OSError:
                        return
                    if not chunk:
                        return
                    chunks.append(chunk)

            reader = threading.Thread(target=drain, daemon=True)
            reader.start()
            _, err = p.communicate(timeout=60)
            reader.join(10)
            stdout = b"".join(chunks)
        else:
            stdout, err = p.communicate(timeout=60)
    finally:
        if p.poll() is None:
            p.kill()
            p.wait()
        if master is not None:
            os.close(master)
    ctx.rec(label, {"code": p.returncode, "bytes": repr(stdout), "errors": FRAME.sub("", err.decode("utf-8", "replace"))})


@scenario("cli270", hold_for_title=0)
def cli270_api_output(ctx):
    """`api` through a pipe writes JSON, text, binary and an error's body byte for byte; on a terminal a missing final
    newline is added. A header without a name or a colon fails without being repeated."""
    bodies = {
        "json": as_json({"ok": True}),
        "text": (200, "text/plain", b"no final newline"),
        "line": (200, "text/plain", b"one line\n"),
        "binary": (200, "application/octet-stream", bytes([0, 1, 0xFF, 0x0A, 0xFE])),
        "empty": (200, "text/plain", b""),
        "missing": as_json({"_tag": "NotFoundError", "message": "no such thing"}, 404),
    }
    stub = _stub(ctx, {f"/api/{name}": route for name, route in bodies.items()})
    try:
        for name in bodies:
            _bytes(ctx, f"{name}, pipe", ["api", "GET", f"/api/{name}", "--server", stub.url])
            _bytes(ctx, f"{name}, terminal", ["api", "GET", f"/api/{name}", "--server", stub.url], tty=True)
        for header in ("sesame", ":sesame", "", "x-key: fine"):
            _bytes(ctx, f"header {header!r}", ["api", "GET", "/api/json", "--server", stub.url, "--header", header])
    finally:
        stub.close()


@scenario("cli270", hold_for_title=0)
def cli270_api_server(ctx):
    """`api` against the binary's own server, through a pipe: an operation by name, a path, a file's bytes and an
    unknown session."""
    ctx.set_script([])
    ctx.make_project(files={"hello.txt": "no final newline"})
    with open(os.path.join(ctx.project, "raw.bin"), "wb") as f:
        f.write(bytes([0, 1, 0xFF, 0x0D, 0x0A, 0xFE]))
    ctx.start()
    password = {"OPENCODE_PASSWORD": PASSWORD}
    for label, args in (("path", ["GET", "/api/session"]), ("operation", ["session.list"]),
                        ("text file", ["GET", f"/api/fs/read/hello.txt?location%5Bdirectory%5D={ctx.project}"]),
                        ("binary file", ["GET", f"/api/fs/read/raw.bin?location%5Bdirectory%5D={ctx.project}"]),
                        ("unknown session", ["GET", "/api/session/ses_000000000000aaaaaaaaaaaaaa"])):
        _bytes(ctx, label, ["api", *args, "--server", ctx.server_url], env_extra=password)


@scenario("cli270", hold_for_title=0)
def cli270_plugins_not_loaded(ctx):
    """`models` and `debug agents` while the location lists no plugin: after 5 seconds the reason on stderr, exit 1 and
    nothing on stdout, without reading the catalog. They print once a plugin is listed, and leave a failed plugin
    request to the read that follows; `auth list` goes on with what is loaded."""
    plugin = {"id": "opencode.models.dev", "source": {"type": "builtin"}, "features": {}, "state": {"status": "active"}}
    commands = [["models"], ["debug", "agents"]]
    catalog = {"/api/model": located([{"providerID": "b", "id": "two"}, {"providerID": "a", "id": "one"}]),
               "/api/agent": located([{"id": "plan"}, {"id": "build"}])}
    cases = [("never", lambda call: located([]), [*commands, ["auth", "list"]]),
             ("third call", lambda call: located([plugin] if call >= 3 else []), commands),
             ("request fails", lambda call: as_json({"_tag": "UnknownError", "message": "offline"}, 400), commands)]
    stub = _stub(ctx)
    try:
        for name, route, runs in cases:
            stub.routes = dict(catalog, **{"/api/plugin": route})
            for args in runs:
                stub.log.clear()
                began = time.time()
                ctx.cli(f"{name}: {' '.join(args)}", ["--server", stub.url, *args], timeout=60)
                ctx.rec(f"{name}: {' '.join(args)} waited", time.time() - began > 4.5)
                ctx.rec(f"{name}: {' '.join(args)} read", sorted(set(stub.log) - {"GET /api/info"}))
    finally:
        stub.close()


@scenario("cli270", hold_for_title=0)
def cli270_fork_title(ctx):
    """`run --session <id> --fork` with a title, an empty title and `--archived` names and archives the fork and leaves
    the parent alone; a resumed session keeps its own title and stays unarchived whatever the flags."""
    ctx.set_script([{"text": f"Answer {n}."} for n in range(1, 9)])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session(title="Parent title")
    ctx.prompt(sid, "first question")
    password = {"OPENCODE_PASSWORD": PASSWORD}
    known = {sid}
    long = "a question of more than fifty characters, so that the title is cut short"
    for label, flags, text in (("title", ["--fork", "--title", "Review"], "hi"),
                               ("empty title", ["--fork", "--title", ""], long),
                               ("title and archived", ["--fork", "--title", "Put away", "--archived"], "hi"),
                               ("resumed", ["--title", "Ignored", "--archived"], "hi")):
        ctx.cli(f"run {label}", ["run", "--server", ctx.server_url, "--session", sid, "-m", "mock/m1", *flags, text],
                timeout=90, env_extra=password)
        found = {s["id"]: s for archived in ("false", "true") for s in
                 ctx.data("sessions", "GET", f"/api/session?archived={archived}&limit=50", record=False)}
        ctx.rec(f"{label}: new sessions", [{"title": s.get("title"), "archived": bool((s.get("time") or {}).get("archived"))}
                                           for i, s in found.items() if i not in known])
        known |= set(found)
        parent = ctx.data("parent", "GET", f"/api/session/{sid}", record=False)
        ctx.rec(f"{label}: parent", {"title": parent.get("title"), "archived": bool((parent.get("time") or {}).get("archived"))})


LOGGED = [
    ["auth", "login", "openai", "--answer", "key=sesame", "--answer=org=sesame", "--help"],
    ["mcp", "add", "s", "--url", "https://u:sesame@x.dev/mcp?apiKey=sesame", "--header", "Authorization=sesame",
     "--env=KEY=sesame", "--help"],
    ["mcp", "add", "s", "--url=https://sesame@x.dev/a@b?c@d", "--env", "KEY=sesame", "--header=A=sesame", "--help"],
    ["api", "POST", "/session", "-H", "Authorization:sesame", "-H=X:sesame", "-d", "sesame", "--data=sesame", "--help"],
    ["api", "POST", "/session", "--H", "X:sesame", "--d=sesame", "--help"],
    ["--server", "http://sesame@127.0.0.1:9", "models", "--help"],
    ["--server=u:sesame@127.0.0.1:9/p?q=sesame", "models", "--help"],
    ["--server", "u@v@127.0.0.1:9", "--server=", "models", "--data", "--url", "https://u@x.dev", "--help"],
    ["service", "set", "env", "KEY", "sesame", "--data", "sesame", "--help"],
    ["service", "set", "password", "sesame", "--help"],
    ["run", "--title", "a=b", "--data", "--help"],
    ["models", "--header=", "--frob"],
]


def _logged_args(ctx):
    """The `args` of every log line that has them, with the line's message, in order."""
    out = []
    folder = os.path.join(ctx.state, "data", "opencode", "log")
    for name in sorted(n for n in os.listdir(folder) if n.endswith(".log")):
        with open(os.path.join(folder, name), encoding="utf-8") as f:
            for line in f:
                message = re.search(r"cli starting|cli process failed", line)
                at = line.find("args=")
                if not message or at < 0:
                    continue
                text = line[at + 5:].lstrip()
                # The array as the log formats it: JSON itself, or JSON inside a quoted string.
                value = json.JSONDecoder().raw_decode(text)[0]
                out.append([message.group(0), json.loads(value) if isinstance(value, str) else value])
    return out


@scenario("cli270", hold_for_title=0)
def cli270_logged_arguments(ctx):
    """The arguments the log records: the values of `--answer`, `--header`, `--env`, `--data`, `-H` and `-d` (separate
    or after `=`), the credentials and query of `--url` and `--server`, and what follows `service set`. Every command
    ends at its help or a parse error."""
    ctx.set_script([])
    ctx.make_project()
    for args in LOGGED:
        subprocess.run([ctx.binary, *args], cwd=ctx.project, env=_env(ctx), stdin=subprocess.DEVNULL,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=60)
    logged = _logged_args(ctx)
    ctx.rec("logged", logged)
    ctx.rec("secrets in the log", "sesame" in json.dumps(logged))


def _stats(values):
    """Session statistics whose token counts, steps and calls are `values`, one model and one tool per value."""
    tokens = {"input": values[0], "output": values[1], "reasoning": values[2],
              "cache": {"read": values[3], "write": values[4]}}
    none = {"output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}}
    return {
        "range": {"from": 0, "to": 1}, "sessions": values[0], "subagents": values[1], "prompts": values[2],
        "steps": values[3], "activeDays": 1, "streak": 1, "cost": values[4] / 800, "tokens": tokens, "activity": [],
        "models": [{"model": {"providerID": "p", "id": f"m{v}"}, "steps": v, "cost": v / 8,
                    "tokens": {"input": v, **none}} for v in values],
        "tools": {"mode": "detail", "totals": {"calls": 2 * values[0], "succeeded": values[0], "failed": values[1],
                                               "unfinished": values[2]},
                  "usage": [{"name": f"t{v}", "calls": v, "succeeded": 7, "failed": n, "unfinished": 0, "durationP50": v}
                            for n, v in enumerate(values)]},
    }


@scenario("cli270", hold_for_title=0)
def cli270_stats_units(ctx):
    """`stats --full` for counts around each unit's limit (a count that rounds up to 1000 of a unit is 1 of the next) and
    counts, costs, rates and durations halfway between two results."""
    sets = {
        "upstream's test": [999_949, 999_960, 999_960_000, 999_500, 1_250_000],
        "thousands": [0, 1, 999, 1_000, 1_049],
        "halves": [1_050, 1_250, 1_350, 12_250, 99_950],
        "millions": [999_950, 1_000_000, 1_049_999, 999_949_999, 999_950_000],
        "billions": [1_000_000_000, 1_250_000_000, 999_960_000_000, 1_000_000_000_000, 2_750_000_000],
        "fractions": [0.4, 0.5, 999.4, 999.5, 999.96],
    }
    stub = _stub(ctx)
    try:
        for name, values in sets.items():
            stub.routes = {"/api/experimental/session/stats": as_json({"data": _stats(values)})}
            ctx.cli(f"{name}: --full", ["--server", stub.url, "stats", "--full", "--limit", "20", "--all"])
            ctx.cli(f"{name}: --cost", ["--server", stub.url, "stats", "--cost", "--all"])
    finally:
        stub.close()


def _package(name, version):
    """An npm tarball of a package with a terminal part, and its entry in the registry's document (without the URL)."""
    manifest = {"name": name, "version": version, "exports": {"./tui": "./tui.js"}}
    packed = io.BytesIO()
    with tarfile.open(fileobj=packed, mode="w:gz") as tar:
        for path, text in (("package/package.json", json.dumps(manifest)), ("package/tui.js", "export default {}\n")):
            info = tarfile.TarInfo(path)
            info.size = len(text)
            info.mode = 0o644
            tar.addfile(info, io.BytesIO(text.encode()))
    tgz = packed.getvalue()
    integrity = "sha512-" + base64.b64encode(hashlib.sha512(tgz).digest()).decode()
    return tgz, dict(manifest, dist={"integrity": integrity, "shasum": hashlib.sha1(tgz).hexdigest()})


@scenario("cli270", hold_for_title=0)
def cli270_plugin_inventory(ctx):
    """`plugin check` of terminal plugins whose install directory does not exist, pinned or not: each has an update
    available and npm is not asked (its registry is a stand-in on loopback). `plugin update` then installs them, and
    the next check finds them current; one the registry lacks fails to install."""
    stub = _stub(ctx)
    registry = Stub()
    for name in ("missing", "pinned"):
        tgz, entry = _package(f"@fixture/{name}", "1.0.0")
        entry["dist"]["tarball"] = f"{registry.url}/{name}.tgz"
        document = as_json({"name": f"@fixture/{name}", "dist-tags": {"latest": "1.0.0"}, "versions": {"1.0.0": entry},
                            "time": {"1.0.0": "2026-01-01T00:00:00.000Z"}})
        # npm asks for `@fixture%2fmissing`.
        registry.routes.update({f"/@fixture{slash}{name}": document for slash in ("/", "%2f", "%2F")})
        registry.routes[f"/{name}.tgz"] = (200, "application/octet-stream", tgz)
    for slash in ("/", "%2f", "%2F"):
        registry.routes[f"/@fixture{slash}unknown"] = as_json({"error": "Not found"}, 404)
    folder = os.path.join(ctx.state, "config", "opencode")
    os.makedirs(folder, exist_ok=True)
    extra = {"npm_config_registry": registry.url + "/"}

    def configure(*plugins):
        with open(os.path.join(folder, "cli.json"), "w") as f:
            json.dump({"plugins": list(plugins)}, f)

    def run(*args):
        ctx.cli(f"plugin {' '.join(args)}", ["--server", stub.url, "plugin", *args], env_extra=extra, timeout=90)
        result = ctx.log[-1][1]
        result["stderr"] = FRAME.sub("", result["stderr"])
        return result

    try:
        configure("@fixture/missing", "@fixture/pinned@1.0.0", "./local")
        run("check")
        run("check", "@fixture/missing")
        run("check", "@fixture/other")
        ctx.rec("registry requests", list(registry.log))
        run("update", "@fixture/missing")
        run("check")
        run("update")
        run("check")
        configure("@fixture/unknown")
        run("check")
        result = run("update")
        # The installer's own words differ (npm in 2.7.0, bun in ocd).
        result["stderr"] = re.sub(r'(?s)(Failed to update TUI plugin "@fixture/unknown": ).*', r"\1<reason>", result["stderr"])
    finally:
        registry.close()
        stub.close()


def _children(pid):
    try:
        with open(f"/proc/{pid}/task/{pid}/children") as f:
            direct = [int(c) for c in f.read().split()]
        for task in os.listdir(f"/proc/{pid}/task"):
            with open(f"/proc/{pid}/task/{task}/children") as f:
                direct += [int(c) for c in f.read().split()]
        return sorted(set(direct))
    except OSError:
        return []


def _serves(pid):
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as f:
            return b"--stdio" in f.read().split(b"\0")
    except OSError:
        return False


@scenario("cli270", hold_for_title=0, timeout=240)
def cli270_readiness_timeout(ctx):
    """A command's private server that stalls before its ready line (stopped with SIGSTOP as soon as it exists): the
    command gives up after a minute, names `OPENCODE_PRINT_LOGS`, exits 1 and leaves no server behind."""
    ctx.set_script([])
    ctx.make_project()
    p = subprocess.Popen([ctx.binary, "models", "--standalone"], cwd=ctx.project, env=_env(ctx),
                         stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    child = None
    began = time.time()
    try:
        while child is None and p.poll() is None and time.time() - began < 30:
            child = next((c for c in _children(p.pid) if _serves(c)), None)
        if child is not None:
            os.kill(child, signal.SIGSTOP)
            began = time.time()
        try:
            out, err = p.communicate(timeout=120)
        except subprocess.TimeoutExpired:
            p.kill()
            out, err = p.communicate()
        took = time.time() - began
        time.sleep(0.5)
        ctx.rec("models", {"exit": p.returncode, "stdout": _s(out), "stderr": FRAME.sub("", _s(err))})
        ctx.rec("gave up", "after a minute" if 55 < took < 90 else f"after {took:.0f} s")
        ctx.rec("server left", child is not None and _serves(child))
    finally:
        if child is not None and _serves(child):
            os.kill(child, signal.SIGKILL)
        if p.poll() is None:
            p.kill()
