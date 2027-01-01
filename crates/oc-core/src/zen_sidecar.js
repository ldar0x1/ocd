// ocd Zen sidecar: forwards loopback HTTP requests to Zen over Bun's own TLS stack.
//
// Zen's free tier only answers a genuine OpenCode (Bun) transport, and ocd's inference
// transport is rustls, so anonymous (`public`-key) Zen requests are rewritten to this
// loopback server (see `zen_proxy_rewrite` in oc-ai) and Bun re-issues them here: same
// method, headers and streaming body/response, Bun's TLS ClientHello on the wire out.
//
// Exit with the parent: the server may `process::exit` without running destructors, so
// stdin EOF and a ppid change both end this process instead of leaving an orphan behind.
const target = (process.env.OCD_ZEN_PROXY_TARGET || "https://opencode.ai").replace(/\/+$/, "");

try {
  process.stdin.on("end", () => process.exit(0));
  process.stdin.resume();
} catch {
  // ppid poll below still covers parent exit.
}
const parent = process.ppid;
setInterval(() => {
  if (process.ppid !== parent) process.exit(0);
}, 1000);

const server = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  // Bun closes connections idle for 10s by default, including mid-stream; a Zen
  // generation that pauses longer between chunks would be severed here. ocd's own
  // chunk timeout bounds the wait instead.
  idleTimeout: 0,
  async fetch(req) {
    const url = new URL(req.url);
    const headers = new Headers(req.headers);
    // The loopback authority and framing describe this hop, not the Zen one.
    headers.delete("host");
    headers.delete("connection");
    headers.delete("content-length");
    try {
      // Buffer the request (bounded by the caller's own in-memory body) so Bun sends a plain
      // content-length body instead of a chunked stream; the response stays streamed below.
      // arrayBuffer, not text: the body may be gzip bytes (the caller's content-encoding is
      // forwarded untouched), and text() would corrupt invalid UTF-8 sequences.
      const buf = req.method === "GET" || req.method === "HEAD" ? null : await req.arrayBuffer();
      const resp = await fetch(target + url.pathname + url.search, {
        method: req.method,
        headers,
        body: buf && buf.byteLength ? buf : undefined,
        redirect: "manual",
      });
      const out = new Headers(resp.headers);
      // Bun's fetch already decoded the body; the stale length/encoding would corrupt it.
      out.delete("content-length");
      out.delete("content-encoding");
      out.delete("connection");
      out.delete("transfer-encoding");
      return new Response(resp.body, { status: resp.status, headers: out });
    } catch (err) {
      return Response.json(
        { error: { type: "ocd_zen_sidecar", message: String((err && err.message) || err) } },
        { status: 502 },
      );
    }
  },
});

console.log(`OCD_ZEN_PROXY_READY ${server.port}`);
