// Code Mode llm() (2.6.7, #73209): a stateless call runs the provider hooks (model.request, http.*) but not the
// session prompt hooks. The generate hook adds system text that must not reach llm(); model.request routes generate
// requests and reports the headers and scope it saw; http.request marks the wire request.
import { Plugin } from "@opencode/plugin"

export default Plugin.define({
  id: "fixture.llm267",
  setup: async (ctx) => {
    await ctx.session.hook("generate", async (event) => {
      event.system.push({ type: "text", text: "Session instructions" } as never)
    })
    await ctx.session.hook("model.request", async (event: any) => {
      if (event.kind !== "generate") return
      event.headers["x-test-seen"] = `${event.sessionID}|${event.agent}|${Object.keys(event.headers).join(",")}`
      event.headers["x-test-provider"] = "routed"
    })
    await ctx.session.hook("http.request", async (event) => {
      if (event.kind !== "generate") return
      const request = event.request
      const headers = new Headers(request.headers)
      headers.set("x-test-http", "wrapped")
      event.request = new Request(request.url, { method: request.method, headers, body: await request.clone().text() })
    })
  },
})
