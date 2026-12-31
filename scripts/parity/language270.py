"""opencode 2.7.0's language (batch S8 of the 2.7.0 catch-up, psychoscript 0.22.0) through the Code Mode `execute`
tool: `DOMException`, `AbortController` and `AbortSignal` (with `AbortSignal.abort`, `any` and `timeout`) as globals,
a listener that throws reported as a warning, a program woken by nothing but a timeout, `fetch(url, { signal })`
giving up a request that is held with the signal's reason, the two messages for a template literal a backtick closed
early, and the TypeScript the parser reads differently.

Compared against the official 2.7.0 binary."""
import time

from parity.codemode230 import execute
from parity.loop import run_prompt
from parity.registry import scenario


def _language(event):
    """The events the language decides. Left out: `session.created` (it carries the binary's version) and the
    instructions' hashes, whose 2.7.0 prompt texts other batches of the catch-up port."""
    return event.get("type") not in ("session.created", "session.instructions.updated")


def _run(ctx, calls, text, config_extra=None):
    # One program per step, so the order of the results is not a race between parallel calls.
    script = [{"tools": [execute(code, f"call_{i}")]} for i, code in enumerate(calls)]
    run_prompt(ctx, script + [{"text": "Done."}], text=text, events=_language, config_extra=config_extra)


@scenario("language270")
def language270_dom_exception(ctx):
    """`DOMException`: names and legacy codes, its place under `Error`, a subclass, `structuredClone`, the console,
    a returned one, and an uncaught one with its stack."""
    _run(ctx, [
        "\n".join([
            "const e = new DOMException('gone', 'AbortError')",
            "class Mine extends DOMException { constructor() { super('mine', 'TimeoutError') } }",
            "const m = new Mine(), c = structuredClone(e)",
            "console.log(e, [m], { e })",
            "return [e.name, e.message, e.code, String(e), e instanceof Error, Object.prototype.toString.call(e),",
            "  new DOMException().name, DOMException.ABORT_ERR, m.code, m instanceof DOMException, c !== e, c.name, c.code,",
            "  Object.getPrototypeOf(DOMException) === Error, e]",
        ]),
        "throw new DOMException('stop here', 'AbortError')",
        "DOMException('no new')",
    ], "domexception")


@scenario("language270")
def language270_abort(ctx):
    """`AbortController` and `AbortSignal`: reasons, `throwIfAborted`, listeners in order with `once` and `signal`,
    `onabort`, the event, `AbortSignal.abort` and `any`, what can't be done with them, and how they print."""
    _run(ctx, [
        "\n".join([
            "const c = new AbortController(), s = c.signal, seen = []",
            "const stop = new AbortController()",
            "s.addEventListener('abort', (event) => seen.push(['first', event.type, event.target === s, event.isTrusted]))",
            "s.onabort = function () { seen.push(['onabort', this === s]) }",
            "s.addEventListener('abort', () => seen.push('once'), { once: true })",
            "s.addEventListener('abort', () => seen.push('removed'), { signal: stop.signal })",
            "s.addEventListener('abort', { handleEvent(event) { seen.push(['object', event.currentTarget === s]) } })",
            "stop.abort()",
            "const before = [s.aborted, s.reason]",
            "c.abort(); c.abort('again')",
            "let thrown; try { s.throwIfAborted() } catch (e) { thrown = [e === s.reason, e.name, e.message, e.code] }",
            "const any = AbortSignal.any([new AbortController().signal, AbortSignal.abort('why'), s])",
            "console.log(c, AbortSignal.abort(5))",
            "return [before, seen, thrown, any.aborted, any.reason, String(s), JSON.stringify({ s }), typeof AbortSignal.timeout]",
        ]),
        "\n".join([
            "const out = []",
            "for (const f of [() => new AbortSignal(), () => AbortController(), () => AbortSignal.any(5), () => AbortSignal.timeout(-1),",
            "  () => structuredClone(new AbortController().signal), () => new AbortController().signal + '',",
            "  () => { new AbortController().signal.aborted = true }, () => (class extends AbortSignal {})]) {",
            "  try { f(); out.push('ok') } catch (e) { out.push(e.name + ': ' + e.message) }",
            "}",
            "return out",
        ]),
        # Listeners that throw end nothing: each is a warning of the run.
        "\n".join([
            "const c = new AbortController()",
            "c.signal.addEventListener('abort', () => { throw new Error('listener failed') })",
            "c.signal.addEventListener('abort', { handleEvent: 5 })",
            "c.signal.addEventListener('abort', () => { throw 'text' })",
            "c.abort()",
            "return 'went on'",
        ]),
    ], "abort")


@scenario("language270")
def language270_timeout(ctx):
    """`AbortSignal.timeout`: not aborted until time passed, a busy loop that ends when it does, a program woken by
    nothing but the timeout's listener, `any` over two timeouts, and a program nothing can wake."""
    _run(ctx, [
        "\n".join([
            "const s = AbortSignal.timeout(20), early = s.aborted",
            "let spins = 0; while (!s.aborted) spins++",
            "const order = []",
            "const a = AbortSignal.timeout(120), b = AbortSignal.timeout(30)",
            "a.addEventListener('abort', () => order.push('a')); b.addEventListener('abort', () => order.push('b'))",
            "const any = AbortSignal.any([a, b])",
            "await new Promise((resolve) => any.addEventListener('abort', resolve))",
            "const first = [...order, any.reason === b.reason, a.aborted]",
            "await new Promise((resolve) => a.addEventListener('abort', resolve))",
            "return [early, spins > 0, s.reason.name, s.reason.message, s.reason.code, s.reason.stack, first, order]",
        ]),
        "const s = AbortSignal.timeout(20); await new Promise((resolve) => s.addEventListener('other', resolve))",
    ], "timeout")


@scenario("language270")
def language270_fetch_signal(ctx):
    """`fetch(url, { signal })`: a held request given up by a timeout and by a controller with the signal's reason,
    a signal that aborted before the call, a plain response under a signal, and what is no signal refused first."""
    def held(handler):
        # Answers long after every program gave the request up.
        time.sleep(3)
        try:
            handler.send_response(200)
            handler.send_header("content-length", "4")
            handler.end_headers()
            handler.wfile.write(b"late")
        except OSError:
            pass

    ctx.mock.routes["/held"] = held
    ctx.mock.routes["/page"] = (200, "fetched page\n")
    base = f"http://127.0.0.1:{ctx.mock.port}"
    shape = "(e) => [e instanceof DOMException, e instanceof TypeError, e?.name ?? typeof e, e?.message ?? e, e?.code]"
    _run(ctx, [
        "\n".join([
            f"const shape = {shape}",
            f'const timed = await fetch("{base}/held", {{ signal: AbortSignal.timeout(250) }}).then(() => "answered", shape)',
            "const c = new AbortController()",
            f'const pending = fetch("{base}/held", {{ signal: c.signal }}).then(() => "answered", shape)',
            "await new Promise((resolve) => AbortSignal.timeout(300).addEventListener('abort', resolve))",
            "c.abort()",
            "const given = new AbortController()",
            f'const mine = fetch("{base}/held", {{ signal: given.signal }}).then(() => "answered", shape)',
            "await new Promise((resolve) => AbortSignal.timeout(300).addEventListener('abort', resolve))",
            "given.abort('my reason')",
            f'const early = await fetch("{base}/held", {{ signal: AbortSignal.abort() }}).then(() => "answered", shape)',
            f'const page = await (await fetch("{base}/page", {{ signal: new AbortController().signal }})).text()',
            f'const none = await (await fetch("{base}/page", {{ signal: null }})).text()',
            "return [timed, await pending, await mine, early, page, none]",
        ]),
        "\n".join([
            f"const shape = {shape}, out = []",
            f'for (const url of ["{base}/page", "opencode:///api/info", "file:///etc/hosts"]) {{',
            "  for (const signal of [123, {}, 'abort', true]) out.push(await fetch(url, { signal }).then(() => 'answered', shape))",
            "}",
            f'out.push(await fetch("{base}/page", {{ signal: new AbortController() }}).then(() => "answered", shape))',
            "return out",
        ]),
    ], "fetch", config_extra={"permission": {"webfetch": "allow"}})
    ctx.rec("fetched", sorted(r["path"] for r in ctx.mock.requests if r["kind"] == "GET"))


@scenario("language270")
def language270_templates_and_typescript(ctx):
    """A template literal an unescaped backtick closed early, caught and uncaught; and psychoscript 0.22.0's
    TypeScript: instantiation expressions before a call or a member, `asserts` predicates, a directive after an
    erased declaration, and a namespace of types only."""
    _run(ctx, [
        "const out = []\nfor (const f of [() => `a``b`, () => String.raw`a``b`, () => (5)`a`]) { try { f() } catch (e) { out.push(e.message) } }\nreturn out",
        "const x = 1\nreturn `value ${x}`\n`next`",
        "\n".join([
            "type A = 1; 'use strict'",
            "function check(x: unknown): asserts x is string { if (typeof x !== 'string') throw new TypeError('no') }",
            "const f = <T,>(x: T) => x; const g = f<number>",
            "namespace N { export interface I {} declare const enum E { A } }",
            "check('a')",
            "return [g(5), f<number>?.(2), (function () { return this === undefined })()]",
        ]),
        "const f = <T,>(x: T) => x; return f<number>.call(null, 1)",
        "namespace N { declare const x: number } return 1",
    ], "templates")
