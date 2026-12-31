"""opencode 2.6.4's core opt-ins (batch S20 of the 2.6.4 catch-up): `media_blob` on the blob store (#67909: session
media as read-only files under `<data>/blobs` with a `blob_v2` row per session linked through `blob_ref_v2`, text kept
inline, the request naming each pasted attachment's stored file, and a referenced blob refusing deletion with 409).
`no_project`'s scratch folders (#71430) were compared here until 2.7.0 removed the flag and its route (#75716): what is
left of them is `foundation270_scratch`.

Compared against the official 2.6.4 binary. `idle_compaction` was never compared here (it needs an hour of cache
lifetime to pass) and is gone as in 2.6.7; `console_watches` would need the Console; and the `machines` home key check
is never run here: no scenario turns `machines` on."""
import base64
import os
import sqlite3
import time

from parity.artifact import database
from parity.media import PNG, PNG_URI, REFS, first_user, reads, rows
from parity.registry import scenario

ON = {"experimental": {"media_blob": True}}
TEXT_URI = "data:text/plain;base64," + base64.b64encode(b"workspace notes\n").decode()
# The blob store removes released files every 5 seconds.
RECLAIM = 6.5


def blob_folder(ctx):
    return os.path.join(ctx.state, "data", "opencode", "blobs")


def blobs(ctx, label):
    """`blob_v2` rows (without their random IDs and times), session refs with their row's hash, how many rows the
    legacy `blob` table has, and the files in the blob folder with their permission bits."""
    con = sqlite3.connect(database(ctx))
    try:
        b = con.execute("SELECT session_id, hash, mime, bytes, name, width, height FROM blob_v2 "
                        "ORDER BY session_id, hash, name").fetchall()
        r = con.execute("SELECT r.session_id, r.message_id, b.hash, r.seq FROM blob_ref_v2 r "
                        "JOIN blob_v2 b ON b.id = r.blob_id ORDER BY r.session_id, r.seq, r.message_id").fetchall()
        legacy = con.execute("SELECT count(*) FROM blob").fetchone()[0]
    finally:
        con.close()
    folder = blob_folder(ctx)
    files = []
    if os.path.isdir(folder):
        files = sorted([name, oct(os.stat(os.path.join(folder, name)).st_mode & 0o777)] for name in os.listdir(folder))
    ctx.rec(label, {"blob_v2": [list(x) for x in b], "blob_ref_v2": [list(x) for x in r], "blob": legacy,
                    "files": files})


def setup(ctx, config=ON):
    ctx.set_script([
        {"tools": [{"name": "read", "id": "call_read", "args": {"path": "$PROJECT/shot.png"}}]},
        {"text": "A pixel."},
        {"text": "Again."},
    ])
    ctx.make_project(config_extra=config)
    with open(os.path.join(ctx.project, "shot.png"), "wb") as f:
        f.write(PNG)
    ctx.start()


@scenario("optin264")
def optin264_media_blob_store(ctx):
    """media_blob on: a pasted image and a read tool's image share one read-only file and one `blob_v2` row for the
    session; a text attachment stays inline; reads hydrate or keep refs as before; the request names the image's
    stored file ("The attached file ... is also saved, read-only, at ..."), and again on the next turn."""
    setup(ctx)
    sid = ctx.create_session()
    ctx.prompt(sid, "What is in [Image 1]", files=[
        {"uri": PNG_URI, "name": "shot.png", "mention": {"start": 11, "end": 20, "text": "[Image 1]"}},
        {"uri": TEXT_URI, "name": "notes.txt"},
    ])
    blobs(ctx, "blobs")
    rows(ctx, "rows", sid)
    reads(ctx, "read", sid, first_user(ctx, sid))
    ctx.prompt(sid, "And now?")
    ctx.record_llm()


@scenario("optin264")
def optin264_media_blob_in_use(ctx):
    """A blob a pending prompt references answers `409 ConflictError` on delete; once the prompt is cancelled its row
    is gone (404) and the file is removed when the store next reclaims released bytes."""
    setup(ctx)
    sid = ctx.create_session()
    ctx.call("pending", "POST", f"/api/session/{sid}/prompt",
             {"text": "later", "files": [{"uri": PNG_URI, "name": "later.png"}], "resume": False})
    blobs(ctx, "blobs.pending")
    _, listed = ctx.call("list", "GET", f"/api/experimental/blob?sessionID={sid}", record=False)
    ids = [b["id"] for b in (listed or {}).get("data", [])]
    ctx.rec("listed", len(ids))
    for i in ids:
        status, body = ctx.call("remove", "DELETE", f"/api/experimental/blob/{i}", record=False)
        if isinstance(body, dict) and body.get("data", {}).get("resource") == i:
            body["data"]["resource"] = "<blob>"
        if isinstance(body, dict) and isinstance(body.get("data", {}).get("message"), str):
            body["data"]["message"] = body["data"]["message"].replace(i, "<blob>")
        ctx.rec("remove", {"status": status, "body": body})
    _, inbox = ctx.call("inbox", "GET", f"/api/session/{sid}/inbox", record=False)
    for item in (inbox or {}).get("data", []):
        ctx.call("cancel", "DELETE", f"/api/session/{sid}/inbox/{item['id']}")
    for i in ids:
        status, _ = ctx.call("get", "GET", f"/api/experimental/blob/{i}", record=False)
        ctx.rec("get.cancelled", status)
    time.sleep(RECLAIM)
    blobs(ctx, "blobs.cancelled")
