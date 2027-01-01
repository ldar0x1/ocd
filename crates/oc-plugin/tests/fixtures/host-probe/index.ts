// Calls any method of the plugin's context by its path, for tests of what the host's methods answer.
import { Plugin } from "@opencode/plugin"

export default Plugin.define({
  id: "fixture.probe",
  setup: async (ctx) => {
    const controller = new AbortController()
    void (async () => {
      for await (const event of ctx.event.subscribe({ signal: controller.signal })) {
        if (event.type === "form.created") await ctx.storage.set("form.created", (event.location ?? null) as never)
      }
    })()
    await ctx.rpc.register(
      {
        id: "fixture.probe",
        methods: {
          call: {
            input: { type: "object", properties: { path: { type: "string" }, input: {} }, required: ["path"] },
            output: {},
            errors: {},
          },
        },
        events: {},
      } as never,
      {
        call: async ({ path, input }: any) => {
          const parts = path.split(".")
          const owner = parts.slice(0, -1).reduce((at: any, part: string) => at[part], ctx)
          return await owner[parts.at(-1)](input).then(
            (value: unknown) => ({ value: value ?? null }),
            (error: any) => ({ error: error.message }),
          )
        },
      } as never,
    )
    return () => controller.abort()
  },
})
