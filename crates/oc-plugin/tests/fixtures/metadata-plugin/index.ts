// Tool metadata that is not plain JSON (core/test/tool-execute.test.ts, 2.7.0, #70267): undefined fields are dropped,
// anything else fails a result and is left out of progress and failures.
import { Plugin } from "@opencode/plugin"
import { Error as ToolError } from "@opencode/plugin/promise/tool"

const cycle: Record<string, unknown> = {}
cycle.self = cycle

const METADATA: Record<string, () => any> = {
  sparse: () => ({ advisor: { model: "x/y", question: undefined }, list: [1, undefined] }),
  bigint: () => ({ count: 1n }),
  cyclic: () => cycle,
  getter: () => ({
    get note() {
      throw new Error("unreadable")
    },
  }),
  date: () => ({ at: new Date(0) }),
}

export default Plugin.define({
  id: "fixture.metadata",
  setup: async (ctx) => {
    await ctx.tool.transform((tools: any) => {
      tools.add({
        name: "report",
        options: { codemode: false },
        description: "Report",
        execute: async (input: any, context: any) => {
          const metadata = METADATA[input.kind]()
          if (input.where === "progress") {
            await context.progress(metadata)
            return { content: "ok" }
          }
          if (input.where === "error") throw new ToolError({ message: "failed", metadata })
          return { content: "ok", metadata }
        },
      })
    })
    await ctx.tool.hook("execute.after", (event: any) => {
      const metadata = METADATA[event.input.kind]()
      if (event.status === "error") event.error = { message: event.error.message, metadata }
      else event.result = { ...event.result, metadata }
    })
  },
})
