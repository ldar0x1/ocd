// Renders JSON Schemas through an upstream Code Mode package's signature renderer, for tests/signatures.rs: each
// schema's `jsonSchemaToTypeScript(schema)` and `(schema, true)`, and the descriptions `inputProperties` gives a tool
// taking it. Written for 2.7.0's two fixes: a nullable field documented on its one non-null `anyOf`/`oneOf` member
// (#76186) and an `anyOf`/`oneOf` whose members only carry `required` (#76487).
//
//   bun run signature-cases.ts <opencode>/packages/codemode crates/oc-codemode/tests/fixtures/signatures-2.7.0.json
//
// The file holds `[{ schema, compact, pretty, properties }]`; add a schema with the other fields left out and run
// this again.
const [pkg, file] = process.argv.slice(2)
const { jsonSchemaToTypeScript, inputProperties } = await import(`${pkg}/src/codemode/tool-schema.ts`)
const { Tool } = await import(`${pkg}/src/index.ts`)
const { Effect } = await import(Bun.resolveSync("effect", `${pkg}/src`))
const cases: Array<Record<string, unknown>> = await Bun.file(file).json()
const attempt = (run: () => unknown) => {
  try {
    return run()
  } catch (error) {
    return { threw: String(error) }
  }
}
let changed = 0
for (const item of cases) {
  const before = JSON.stringify(item)
  item.compact = attempt(() => jsonSchemaToTypeScript(item.schema))
  item.pretty = attempt(() => jsonSchemaToTypeScript(item.schema, true))
  item.properties = attempt(() =>
    inputProperties(
      Tool.make({ description: "t", input: item.schema, output: {}, execute: () => Effect.succeed("") }),
    ).map((property: { name: string; description?: string; required: boolean }) => [
      property.name,
      property.description ?? null,
      property.required,
    ]),
  )
  if (JSON.stringify(item) !== before) changed++
}
await Bun.write(file, "[\n" + cases.map((item) => JSON.stringify(item)).join(",\n") + "\n]\n")
console.log(`${cases.length} schemas, ${changed} changed`)
