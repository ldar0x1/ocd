// Re-runs the programs of a 2.7.0 recording (psychoscript 0.22.0: `DOMException`, `AbortController`, `AbortSignal`)
// through an upstream Code Mode package and rewrites their results (each `gap` note is kept):
//
//   TZ=UTC bun run cases-2.7.0.ts <opencode>/packages/codemode crates/oc-codemode/tests/fixtures/psychoscript-0.22.0.json
//
// Every program runs in one runtime, which tests/common/language.rs rebuilds (`runtime_2_7_0`): that of
// cases-2.4.6.ts (the tools `echo`, `shop.show` and `fail`, and the extension `host` with `echo`, `echoAsync`,
// `reject`, `bytes` and `open` as globals), which also has the globals
//
//   signalState(value)   what the host got for a program AbortSignal: [aborted, reason], the reason as `seen` gives it
//   untilAbort(signal)   resolves with the reason once the signal aborts
//   failOnAbort(signal)  rejects with the signal's reason once it aborts, as a host fetch does
//   sleep(ms)            resolves with its argument after that many milliseconds
//   seen(value)          what the host got: for an error [constructor name, name, message, code, own keys] (without
//                        the keys JavaScriptCore gives the errors it makes itself), else the value
//   dom(message, name)   throws a host DOMException
//   domAsync(message, name)  rejects with one
//   domValue(message, name)  returns one
//
// Programs whose result depends on how long something took are written so that only the outcome is returned.
const [pkg, file] = process.argv.slice(2)
const { CodeMode, Extension, Tool, toolError } = await import(`${pkg}/src/index.ts`)
const { Effect } = await import(Bun.resolveSync("effect", `${pkg}/src`))
const echo = Tool.make({ description: "Echo the input", input: {}, output: {}, execute: (input: unknown) => Effect.succeed(input) })
const show = Tool.make({ description: "Show raw input", input: { type: "object" }, execute: () => Effect.succeed("ok") })
const fail = Tool.make({ description: "Fail", input: {}, execute: () => Effect.fail(toolError("refused")) })
const seen = (value: unknown): unknown => {
  if (value instanceof Error) {
    const error = value as Error & { code?: unknown }
    // An error the host made itself has JavaScriptCore's own `line`, `column` and `sourceURL`.
    const keys = Object.keys(error).filter((key) => !["line", "column", "sourceURL"].includes(key))
    return [error.constructor.name, error.name, error.message, error.code ?? null, keys]
  }
  return value
}
const aborted = (signal: AbortSignal) =>
  new Promise<unknown>((resolve) => {
    if (signal.aborted) return resolve(signal.reason)
    signal.addEventListener("abort", () => resolve(signal.reason), { once: true })
  })
const host = Extension.make({
  name: "host",
  globals: {
    echo: (...args: Array<unknown>) => args,
    echoAsync: async (...args: Array<unknown>) => args,
    reject: async () => {
      throw new TypeError("nope")
    },
    bytes: () => Buffer.from("host"),
    open: () => {
      const cause = Object.assign(new Error("ENOENT: no such file or directory, open 'x'"), {
        code: "ENOENT",
        errno: -2,
        path: "x",
        detail: { retried: true },
      })
      throw new Error("open failed", { cause })
    },
    signalState: (value: unknown) =>
      value instanceof AbortSignal ? [value.aborted, seen(value.reason)] : ["not a signal", typeof value],
    untilAbort: async (signal: AbortSignal) => seen(await aborted(signal)),
    failOnAbort: async (signal: AbortSignal) => {
      throw await aborted(signal)
    },
    sleep: (ms: number) => new Promise((resolve) => setTimeout(() => resolve(ms), ms)),
    seen: (value: unknown) => seen(value),
    dom: (message?: string, name?: string) => {
      throw new DOMException(message, name)
    },
    domAsync: async (message?: string, name?: string) => {
      throw new DOMException(message, name)
    },
    domValue: (message?: string, name?: string) => new DOMException(message, name),
  },
})
const runtime = CodeMode.make({ tools: { echo, shop: { show }, fail }, extensions: [host], limits: { timeoutMs: 5000 } })
const text = await Bun.file(file).text()
const cases: Array<{ code: string; result: unknown; gap?: string }> = JSON.parse(text)
let changed = 0
for (const item of cases) {
  // Normalize the way the Rust side compares: a round trip through JSON text.
  const result = JSON.parse(JSON.stringify(await Effect.runPromise(runtime.execute(item.code))))
  if (JSON.stringify(result) !== JSON.stringify(item.result)) changed++
  item.result = result
}
await Bun.write(file, "[\n" + cases.map((item) => JSON.stringify(item)).join(",\n") + "\n]\n")
console.log(`${cases.length} programs, ${changed} changed`)
