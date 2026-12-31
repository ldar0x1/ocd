"""opencode 2.7.0's normalized Git project IDs (batch S1 of the 2.7.0 catch-up, #75880 and #77079) and what follows a
repository from its old ID: a remote written without a user (`host:owner/repo`) is a remote, the six large hosts'
paths are lower-cased, and the first resolve of a repository an older release recorded moves its project metadata,
saved permissions, artifacts, automations, sessions and snapshot store to the new ID and archives the old row. Also
the project a model request names from a folder without version control (#75878), and that a nested repository's
icons are not its parent's.

Compared against the official 2.7.0 binary. The database an older release wrote is made by hand: the server makes
the schema, then the rows a 2.6.7 server would have left are put in its place (their `commands` spelled with spaces, which the
adoption writes back without). No scenario turns on `all` or `machines`."""
import hashlib
import json
import os
import sqlite3
import subprocess
import time

from parity.artifact import database
from parity.harness import git
from parity.registry import scenario

SVG = '<svg xmlns="http://www.w3.org/2000/svg"/>'


def _sha(text):
    return hashlib.sha1(text.encode()).hexdigest()


def _remote_id(normalized):
    return _sha("git-remote:" + normalized)


def _repo(root, name, remote=None, commit=True, cached=None):
    directory = os.path.join(root, name)
    os.makedirs(directory, exist_ok=True)
    git(directory, "init", "-q")
    if commit:
        # A different tree per repository, so no two share a root commit.
        with open(os.path.join(directory, "name.txt"), "w") as f:
            f.write(name + "\n")
        git(directory, "add", "-A")
        git(directory, "commit", "-q", "-m", "root")
    if remote is not None:
        git(directory, "remote", "add", "origin", remote)
    if cached is not None:
        with open(os.path.join(directory, ".git", "opencode"), "w") as f:
            f.write(cached)
    return directory


def _root_commit(directory):
    out = subprocess.run(["git", "rev-list", "--max-parents=0", "HEAD"], cwd=directory, capture_output=True, text=True)
    return out.stdout.strip() if out.returncode == 0 else None


def _location(ctx, directory):
    _, body = ctx.call("location", "GET", "/api/location", record=False, headers={"x-opencode-directory": directory})
    data = body.get("data", body) if isinstance(body, dict) else {}
    return data if isinstance(data, dict) else {}


def _project_id(ctx, directory):
    project = _location(ctx, directory).get("project")
    return project.get("id") if isinstance(project, dict) else project


# Each repository: its remote (None: no remote), and what else is unusual about it.
REMOTES = [
    ("https-mixed", "https://github.com/Owner/Repo.git", {}),
    ("https-lower", "https://github.com/owner/repo", {}),
    ("scp-user-upper", "git@github.com:OWNER/REPO.git", {}),
    ("scp-userless", "github.com:owner/repo", {}),
    ("scp-userless-mixed", "github.com:Owner/Repo.GIT", {}),
    ("scp-userless-slashes", "github.com:/Owner/Repo.git/", {}),
    ("scp-host-upper", "git@GitHub.com:Owner/Other.git", {}),
    ("ssh-url-port", "ssh://git@gitlab.com:2222/Group/Sub/App.git", {}),
    ("git-ssh-url", "git+ssh://git@github.com/Owner/Plus.git", {}),
    ("https-credentials", "https://user:secret@bitbucket.org/Team/Repo/", {}),
    ("https-port-query", "https://github.com:8443/Owner/Query.git?ref=main#frag", {}),
    ("https-host-upper", "https://GitLab.COM/Group/Upper.git", {}),
    ("azure-https", "https://dev.azure.com/Org/Project/_git/Repo", {}),
    ("azure-ssh", "git@ssh.dev.azure.com:v3/Org/Project/Repo", {}),
    ("visualstudio-ssh", "Org@vs-ssh.visualstudio.com:v3/Org/Project/Repo", {}),
    ("generic-scp", "git@git.example.com:Team/Repo.git", {}),
    ("generic-scp-userless", "git.example.com:Team/Repo.GIT", {}),
    ("generic-https", "https://Git.Example.com/Team/Repo.git", {}),
    ("subdomain", "git@api.github.com:Owner/Repo.git", {}),
    ("file-url", "file:///srv/git/Repo.git", {}),
    ("file-url-upper", "FILE:/srv/git/Repo.git", {}),
    ("local-path", "/srv/git/Local/Repo.git", {}),
    ("relative-path", "../Other/Repo.git", {}),
    ("drive-path", "C:/Users/me/Repo.git", {}),
    ("drive-backslash", "C:\\Users\\me\\Repo.git", {}),
    ("host-only", "https://github.com/", {}),
    ("scp-empty-path", "github.com:.git", {}),
    ("spaces", "  https://github.com/Owner/Spaces.git  ", {}),
    ("no-remote", None, {}),
    ("unborn", None, {"commit": False}),
    ("unborn-remote", "git@github.com:Gamma/App.git", {"commit": False}),
    ("cached", None, {"cached": "cached-id-one"}),
    ("cached-remote", "git@github.com:Delta/App.git", {"cached": "cached-id-two"}),
    ("cached-userless", "github.com:Delta/Userless", {"cached": "cached-id-three"}),
]


def _named(directories):
    """Names for the IDs a repository can get, so the record says which rule gave each one."""
    names = {"global": "global"}
    for name, directory in directories.items():
        names[_sha("directory:" + directory)] = f"directory({name})"
        root = _root_commit(directory)
        if root:
            names[root] = f"root-commit({name})"
    return names


@scenario("project270", hold_for_title=0)
def project270_ids(ctx):
    """One repository per shape of `origin`: every branch of the remote parser (a URL with and without a port,
    credentials, a query; the SCP form with and without a user; `file:`, local and drive paths), the six hosts whose
    paths are lower-cased and hosts whose are not, no remote, no commit, and a cached ID from a 1.x release beside
    each. Each one's project ID is recorded (a directory or root-commit ID by its rule), then the project list."""
    ctx.set_script([])
    ctx.make_project()
    root = os.path.join(ctx.project, "repos")
    directories = {name: _repo(root, name, remote, **extra) for name, remote, extra in REMOTES}
    names = _named(directories)
    ctx.start()
    ctx.booted()
    ids = {}
    for name, remote, _ in REMOTES:
        found = _project_id(ctx, directories[name])
        ids[name] = {"remote": remote, "project": names.get(found, found)}
    ctx.rec("ids", ids)
    _, listed = ctx.call("project.list", "GET", "/api/project", record=False)
    rows = listed.get("data", listed) if isinstance(listed, dict) else listed
    ctx.rec("projects", sorted(
        ({"id": names.get(r.get("id"), r.get("id")), "canonical": r.get("canonical"), "vcs": r.get("vcs")}
         for r in rows or [] if str(r.get("canonical", "")).startswith(root)),
        key=lambda r: (str(r["canonical"]), str(r["id"]))))
    # The same repository again is the same project, and nothing is recorded twice.
    again = {name: _project_id(ctx, directories[name]) for name in ("https-mixed", "scp-userless", "cached-remote")}
    ctx.rec("ids.again", {name: names.get(found, found) for name, found in again.items()})


def _rows(con, sql, params=()):
    cursor = con.execute(sql, params)
    columns = [c[0] for c in cursor.description]
    return [dict(zip(columns, row)) for row in cursor.fetchall()]


def _state(ctx, names, data):
    """What the database and the snapshot folder hold for the scenario's projects, IDs by name."""
    def name(value):
        return names.get(value, value)
    con = sqlite3.connect(database(ctx))
    try:
        out = {
            "project": [
                {**row, "id": name(row["id"]), "archived": row.pop("time_archived") is not None}
                for row in _rows(con, "SELECT id, worktree, vcs, name, icon_color, commands, time_created, time_updated, "
                                      "time_active, time_archived FROM project WHERE id != 'global' ORDER BY id")
                if row["id"] in names
            ],
            "worktree": [{**row, "project_id": name(row["project_id"])}
                         for row in _rows(con, "SELECT project_id, directory, strategy FROM worktree ORDER BY directory, project_id")
                         if row["project_id"] in names],
            "session": [{**row, "project_id": name(row["project_id"])}
                        for row in _rows(con, "SELECT title, project_id, directory, path FROM session_v2 ORDER BY title")],
            "permission": [{**row, "project_id": name(row["project_id"])}
                           for row in _rows(con, "SELECT id, project_id, action, resource, time_created, time_updated FROM permission ORDER BY id")],
            "artifact": [{**row, "project_id": name(row["project_id"])}
                         for row in _rows(con, "SELECT id, project_id, time_updated FROM artifact ORDER BY id")],
            "automation": [{**row, "project_id": name(row["project_id"])}
                           for row in _rows(con, "SELECT id, project_id, directory, time_updated FROM automation ORDER BY id")],
        }
    finally:
        con.close()
    for row in out["project"]:
        # A row this run made carries the time it was made; one brought from the old row carries the old row's.
        for key in ("time_created", "time_updated", "time_active"):
            if isinstance(row[key], int) and row[key] > 1_000_000:
                row[key] = "<now>"
    snapshots = []
    root = os.path.join(data, "snapshot")
    for project in sorted(os.listdir(root)) if os.path.isdir(root) else []:
        if project not in names:
            continue
        for store in sorted(os.listdir(os.path.join(root, project))):
            marker = os.path.join(root, project, store, "MARKER")
            if os.path.exists(marker):
                with open(marker) as f:
                    snapshots.append({"project": name(project), "store": f.read().strip()})
    out["snapshot"] = sorted(snapshots, key=lambda s: (s["store"], s["project"]))
    return out


def _older_release(ctx, data, repositories):
    """Puts the rows and folders a release before 2.7.0 left in place of the ones the server just made: each
    repository's project under its old ID with a name, a color, commands and old times, its sessions and its linked
    worktrees under that ID, one saved permission, artifact and automation each, and a snapshot store."""
    con = sqlite3.connect(database(ctx))
    con.execute("PRAGMA foreign_keys = OFF")
    try:
        for index, repo in enumerate(repositories):
            old, new, directory = repo["old"], repo["new"], repo["directory"]
            con.execute(
                "INSERT INTO project (id, worktree, vcs, name, icon_color, commands, sandboxes, time_created, time_updated, "
                "time_active, time_archived) VALUES (?, ?, 'git', ?, ?, ?, '[]', ?, ?, ?, ?)",
                (old, directory, repo["name"], "#12345" + str(index), json.dumps({"start": "bun dev " + repo["name"]}),
                 10 + index, 20 + index, 30 + index, repo.get("archived")))
            con.execute("UPDATE session_v2 SET project_id = ? WHERE project_id = ?", (old, new))
            if not repo.get("keep"):
                con.execute("UPDATE worktree SET project_id = ? WHERE project_id = ?", (old, new))
                con.execute("DELETE FROM project WHERE id = ?", (new,))
            con.execute("INSERT INTO permission (id, project_id, action, resource, time_created, time_updated) "
                        "VALUES (?, ?, 'shell', 'bun test', 100, 200)", (f"per_{repo['name']}_moved", old))
            con.execute("INSERT INTO permission (id, project_id, action, resource, time_created, time_updated) "
                        "VALUES (?, ?, 'edit', 'src/*', 110, 210)", (f"per_{repo['name']}_same", old))
            if repo.get("keep"):
                con.execute("INSERT INTO permission (id, project_id, action, resource, time_created, time_updated) "
                            "VALUES (?, ?, 'edit', 'src/*', 300, 400)", (f"per_{repo['name']}_kept", new))
            con.execute(
                "INSERT INTO artifact (id, project_id, directory, provider, title, entry, url, time_created, time_updated) "
                "VALUES (?, ?, ?, 'local', 'Report', 'index.html', 'http://localhost/report', 150, 250)",
                (f"art_{repo['name']}", old, directory))
            con.execute(
                "INSERT INTO automation (id, project_id, directory, name, trigger, tz, action, time_created, time_updated) "
                "VALUES (?, ?, ?, 'later', ?, 'UTC', ?, 1, 7)",
                (f"aut_{repo['name']}", old, repo.get("automation", directory),
                 json.dumps({"type": "at", "at": "2090-01-01T00:00:00Z"}), json.dumps({"type": "prompt", "prompt": "Run"})))
            for store in repo.get("stores", [directory]):
                for owner in [old] + ([new] if repo.get("keep") and store == directory else []):
                    path = os.path.join(data, "snapshot", owner, _sha(store))
                    os.makedirs(path, exist_ok=True)
                    with open(os.path.join(path, "MARKER"), "w") as f:
                        f.write(f"{os.path.relpath(store, ctx.project)} written under {'old' if owner == old else 'new'}\n")
        con.commit()
    finally:
        con.close()


@scenario("project270", hold_for_title=0)
def project270_adopt(ctx):
    """Four repositories an older release recorded, each with sessions, a saved permission, an artifact, an
    automation and a snapshot store under its old ID: a mixed-case GitHub remote with a session in a subfolder and
    a linked worktree; a remote without a user (old ID: the root commit); one whose old row was archived and whose
    new row already exists with a rule and a snapshot store of its own; and a host whose paths keep their case
    (nothing moves). After a restart each is resolved once: the rows and the snapshot folders, then the project
    list, then a second resolve after one rule was revoked (the old duplicate does not come back)."""
    ctx.set_script([])
    ctx.make_project()
    root = os.path.join(ctx.project, "repos")
    app = _repo(root, "app", "git@github.com:Acme/App.git")
    os.makedirs(os.path.join(app, "packages", "app"))
    linked = os.path.join(root, "app-linked")
    git(app, "worktree", "add", "-q", linked, "-b", "feature")
    scp = _repo(root, "scp", "github.com:owner/repo")
    kept = _repo(root, "kept", "https://gitlab.com/Group/Kept.git")
    plain = _repo(root, "plain", "git@git.example.com:Team/Plain.git")
    repositories = [
        {"name": "app", "directory": app, "old": _remote_id("github.com/Acme/App"), "new": _remote_id("github.com/acme/app"),
         "stores": [app, linked], "automation": os.path.join(app, "packages", "app")},
        {"name": "scp", "directory": scp, "old": _root_commit(scp), "new": _remote_id("github.com/owner/repo")},
        {"name": "kept", "directory": kept, "old": _remote_id("gitlab.com/Group/Kept"), "new": _remote_id("gitlab.com/group/kept"),
         "archived": 50, "keep": True},
    ]
    names = {}
    for repo in repositories:
        names[repo["old"]] = f"old({repo['name']})"
        names[repo["new"]] = f"new({repo['name']})"
    names[_remote_id("git.example.com/Team/Plain")] = "plain"
    ctx.start()
    ctx.booted()
    for title, directory in [("app root", app), ("app sub", os.path.join(app, "packages", "app")), ("app linked", linked),
                             ("scp root", scp), ("kept root", kept), ("plain root", plain)]:
        ctx.call("session.create", "POST", "/api/session", {"title": title, "location": {"directory": directory}}, record=False)
    ctx.stop()
    data = os.path.join(ctx.state, "data", "opencode")
    _older_release(ctx, data, repositories)
    ctx.rec("before", _state(ctx, names, data))

    ctx.start()
    resolved = {name: _project_id(ctx, directory)
                for name, directory in [("app", app), ("app sub", os.path.join(app, "packages", "app")), ("app linked", linked),
                                        ("scp", scp), ("kept", kept), ("plain", plain)]}
    ctx.rec("resolved", {name: names.get(found, found) for name, found in resolved.items()})
    _, listed = ctx.call("project.list", "GET", "/api/project", record=False)
    rows = listed.get("data", listed) if isinstance(listed, dict) else listed
    ctx.rec("project.list", sorted(
        ({"id": names.get(r.get("id"), r.get("id")), "name": r.get("name"), "icon": r.get("icon"), "commands": r.get("commands"),
          "canonical": r.get("canonical")}
         for r in rows or [] if r.get("id") in names), key=lambda r: str(r["id"])))
    ctx.stop()
    ctx.rec("after", _state(ctx, names, data))

    # Revoking the rule the new project kept must not bring the old duplicate back at the next resolve.
    con = sqlite3.connect(database(ctx))
    try:
        con.execute("DELETE FROM permission WHERE id = 'per_kept_kept'")
        con.commit()
    finally:
        con.close()
    ctx.start()
    for directory in (app, linked, scp, kept):
        _project_id(ctx, directory)
    ctx.stop()
    ctx.rec("after.second", _state(ctx, names, data))


@scenario("project270", hold_for_title=0)
def project270_cached(ctx):
    """A repository that carries a 1.x release's cached ID and that an older release also recorded under its
    mixed-case remote: sessions under both follow into the lower-cased remote's project. And a repository that had
    no commit when it was first resolved, then got a commit and a mixed-case remote: its directory's sessions
    follow too."""
    ctx.set_script([])
    ctx.make_project()
    root = os.path.join(ctx.project, "repos")
    both = _repo(root, "both", "git@github.com:Acme/Both.git", cached="v1-cached-id")
    unborn = _repo(root, "unborn", None, commit=False)
    names = {
        _remote_id("github.com/Acme/Both"): "old(both)", _remote_id("github.com/acme/both"): "new(both)",
        "v1-cached-id": "cached(both)", _sha("directory:" + unborn): "directory(unborn)",
        _remote_id("github.com/gamma/app"): "new(unborn)", _remote_id("github.com/Gamma/App"): "old(unborn)",
    }
    ctx.start()
    ctx.booted()
    for title, directory in [("both from 1.x", both), ("both from 2.6", both), ("unborn", unborn)]:
        ctx.call("session.create", "POST", "/api/session", {"title": title, "location": {"directory": directory}}, record=False)
    ctx.stop()
    data = os.path.join(ctx.state, "data", "opencode")
    con = sqlite3.connect(database(ctx))
    con.execute("PRAGMA foreign_keys = OFF")
    try:
        for project in ("v1-cached-id", _remote_id("github.com/Acme/Both")):
            con.execute("INSERT INTO project (id, worktree, vcs, sandboxes, time_created, time_updated) VALUES (?, ?, 'git', '[]', 1, 1)",
                        (project, both))
        con.execute("UPDATE session_v2 SET project_id = 'v1-cached-id' WHERE title = 'both from 1.x'")
        con.execute("UPDATE session_v2 SET project_id = ? WHERE title = 'both from 2.6'", (_remote_id("github.com/Acme/Both"),))
        con.execute("DELETE FROM worktree WHERE project_id = ?", (_remote_id("github.com/acme/both"),))
        con.execute("DELETE FROM project WHERE id = ?", (_remote_id("github.com/acme/both"),))
        con.commit()
    finally:
        con.close()
    with open(os.path.join(unborn, "name.txt"), "w") as f:
        f.write("unborn\n")
    git(unborn, "add", "-A")
    git(unborn, "commit", "-q", "-m", "root")
    git(unborn, "remote", "add", "origin", "git@github.com:Gamma/App.git")
    ctx.rec("before", _state(ctx, names, data))
    ctx.start()
    ctx.rec("resolved", {name: names.get(found, found)
                         for name, found in [("both", _project_id(ctx, both)), ("unborn", _project_id(ctx, unborn))]})
    ctx.stop()
    ctx.rec("after", _state(ctx, names, data))


def _headers(ctx, names):
    """Each model request's `x-opencode-project`, by name, with the last user text it carried."""
    out = {"title": [], "main": []}
    for request in ctx.mock.requests:
        if request["kind"] not in out:
            continue
        headers = {k.lower(): v for k, v in request["headers"].items()}
        body = request.get("body") or {}
        users = [m for m in body.get("messages") or [] if m.get("role") == "user"]
        text = users[-1].get("content") if users else None
        if isinstance(text, list):
            text = " ".join(p.get("text", "") for p in text if isinstance(p, dict))
        project = headers.get("x-opencode-project")
        tools = sum(1 for m in body.get("messages") or [] if m.get("role") == "tool")
        entry = {"project": names.get(project, project)}
        if request["kind"] == "main":
            entry = {"user": (text or "")[:60], "tools": tools, **entry}
        out[request["kind"]].append(entry)
    return out


@scenario("project270", hold_for_title=5)
def project270_fallback(ctx):
    """A session in a folder without version control whose tool calls touch two repositories: each model request's
    `x-opencode-project`. The first names the folder's own project; after a `read` in repository A the next
    request names A; a turn of talk alone still names A; an `edit` in repository B wins over a later `read` in A;
    a shell command that only mentions a folder changes nothing; a file in a folder without a repository changes
    nothing. Then the same from a session inside a repository: always that repository's project."""
    ctx.make_project(config_extra={"permission": {"*": "allow"}})
    root = os.path.join(ctx.project, "repos")
    a = _repo(root, "a", "https://github.com/Example/Repo-A.git")
    b = _repo(root, "b", "github.com:Example/Repo-B")
    plain = os.path.join(ctx.project, "plain")
    os.makedirs(plain)
    for path, text in [(os.path.join(a, "a.txt"), "a\n"), (os.path.join(b, "b.txt"), "b\n"), (os.path.join(plain, "p.txt"), "p\n")]:
        with open(path, "w") as f:
            f.write(text)
    names = {
        _sha("directory:" + ctx.project): "own", _remote_id("github.com/example/repo-a"): "repo-a",
        _remote_id("github.com/example/repo-b"): "repo-b", _sha("directory:" + plain): "directory(plain)",
    }
    ctx.set_script([
        {"tools": [{"name": "read", "args": {"path": os.path.join(a, "a.txt")}}]},
        {"text": "Read."},
        {"text": "Still here."},
        {"tools": [{"name": "edit", "args": {"path": os.path.join(b, "b.txt"), "oldString": "b", "newString": "c"}}]},
        {"tools": [{"name": "read", "args": {"path": os.path.join(a, "a.txt")}}]},
        {"text": "Edited."},
        {"tools": [{"name": "shell", "args": {"command": f"cd {a} && pwd"}}]},
        {"tools": [{"name": "read", "args": {"path": os.path.join(plain, "p.txt")}}]},
        {"text": "Looked."},
        {"tools": [{"name": "read", "args": {"path": os.path.join(b, "b.txt")}}]},
        {"text": "Inside."},
    ])
    ctx.start()
    ctx.booted()
    sid = ctx.create_session(title="Fixed")
    ctx.prompt(sid, "read repository a")
    ctx.prompt(sid, "say something")
    ctx.prompt(sid, "edit repository b")
    ctx.prompt(sid, "look around")
    ctx.rec("outside", _headers(ctx, names))
    seen = len(ctx.mock.requests)
    inside = ctx.data("session.inside", "POST", "/api/session", {"title": "Fixed", "location": {"directory": a}}, record=False)["id"]
    ctx.prompt(inside, "read repository b")
    ctx.mock.requests[:seen] = []
    ctx.rec("inside", _headers(ctx, names))


@scenario("project270", hold_for_title=0)
def project270_nested_icon(ctx):
    """A project's icon is not taken from a repository nested inside it (#77254): a project whose only icon is in a
    nested repository has none, and one with a deeper icon of its own beside a nested repository's shallower one
    takes its own."""
    ctx.set_script([])
    ctx.make_project()
    root = os.path.join(ctx.project, "projects")
    for rel, content in [
        ("only-nested/vendor/lib/.git/HEAD", "ref: refs/heads/main\n"),
        ("only-nested/vendor/lib/favicon.svg", SVG),
        ("own-deeper/vendor/.git/HEAD", "ref: refs/heads/main\n"),
        ("own-deeper/vendor/favicon.svg", SVG),
        ("own-deeper/site/public/logo.svg", '<svg xmlns="http://www.w3.org/2000/svg"><circle r="2"/></svg>'),
        ("worktree-file/sub/.git", "gitdir: ../elsewhere\n"),
        ("worktree-file/sub/favicon.svg", SVG),
    ]:
        path = os.path.join(root, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(content)
    ctx.start()
    ctx.booted()
    for name in ("only-nested", "own-deeper", "worktree-file"):
        _location(ctx, os.path.join(root, name))

    def icons():
        _, listed = ctx.call("project.list", "GET", "/api/project", record=False)
        rows = listed.get("data", listed) if isinstance(listed, dict) else listed
        return {os.path.basename(str(r.get("canonical"))): r.get("icon") for r in rows or []
                if os.path.dirname(str(r.get("canonical", ""))) == root}
    deadline = time.time() + 20
    found = icons()
    while time.time() < deadline and not (len(found) == 3 and (found.get("own-deeper") or {}).get("url")):
        time.sleep(0.3)
        found = icons()
    # The refresh of the two without an icon has nothing to announce: give it the time the third one took.
    time.sleep(2)
    ctx.rec("icons", dict(sorted(icons().items())))



WORKSPACE = "wrk_000000000000aaaaaaaaaaaaaa"


@scenario("project270", hold_for_title=0)
def project270_public_location(ctx):
    """The public API names no workspace (`workspaceID` is not part of a public location), so 2.7.0's project lookup
    for workspaces cannot be reached through it: a session created with a location that carries one is created on
    this host as if it did not, in a repository (its Git project), in a folder that does not exist (the directory's
    own project) and in a subfolder of that one (its own, too). The rows they leave, a new project's
    `time_active` included."""
    ctx.set_script([])
    ctx.make_project()
    local = _repo(os.path.join(ctx.project, "repos"), "local", "https://github.com/Owner/Local.git")
    root, sub = "/workspace/repo", "/workspace/repo/packages/app"
    names = {
        _sha("directory:" + root): "directory(root)", _sha("directory:" + sub): "directory(sub)",
        _sha("directory:" + local): "directory(local)", _remote_id("github.com/owner/local"): "git(local)",
        _root_commit(local): "root-commit(local)",
    }
    ctx.start()
    ctx.booted()

    def create(title, directory):
        status, body = ctx.call("session.create", "POST", "/api/session",
                                {"title": title, "location": {"directory": directory, "workspaceID": WORKSPACE}}, record=False)
        data = body.get("data", body) if isinstance(body, dict) else {}
        project = data.get("projectID") if isinstance(data, dict) else None
        return {"status": status, "project": names.get(project, project) if status == 200 else body,
                "location": data.get("location") if isinstance(data, dict) else None}
    ctx.rec("created", {"repository": create("repository", local), "root": create("root", root), "sub": create("sub", sub)})
    ctx.stop()
    ctx.rec("state", _state(ctx, names, os.path.join(ctx.state, "data", "opencode")))
