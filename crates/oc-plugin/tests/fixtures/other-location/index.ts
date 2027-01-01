// Registers one of everything a plugin can read back through its context (host-location.test.ts).
import { Plugin } from "@opencode/plugin"

export default Plugin.define({
  id: "fixture.other",
  setup: async (ctx) => {
    const directory = ctx.location.directory
    await ctx.agent.transform((editor) => editor.update("other-agent", () => {}))
    await ctx.provider.transform((editor) => editor.models.update("other-provider", "other-model", () => {}))
    await ctx.model.transform((editor) => editor.default.set("other-provider", "other-model"))
    await ctx.command.transform((editor) => editor.add({ name: "other-command", execute: async () => {} }))
    await ctx.reference.transform((editor) => editor.add("other-reference", { type: "local", path: directory } as never))
    await ctx.skill.transform((editor) =>
      editor.add({ id: "other-skill", name: "other-skill", path: `${directory}/other.md`, content: "" } as never),
    )
    await ctx.vcs.transform((editor) => {
      editor.add({
        id: "other-vcs",
        name: "Other",
        info: async () => ({ branch: { current: "other-branch" } }),
        base: async () => ({ name: "other-base", ref: "other-base", source: "default" }),
        branches: async () => ["other-branch"],
        status: async () => [{ file: "other-file", additions: 1, deletions: 0, status: "added" }],
        diff: async () => [{ file: "other-file", patch: "", additions: 1, deletions: 0, status: "added" }],
      } as never)
      editor.default.set("other-vcs")
    })
    await ctx.websearch.transform((editor) =>
      editor.add({
        id: "other-search",
        name: "Other",
        execute: async () => [{ title: "other-result", url: "https://example.com", time: {} }],
      } as never),
    )
    await ctx.integration.transform((editor) => {
      editor.update("other-integration", () => {})
      editor.method.update({ integrationID: "other-integration", method: { type: "key" } } as never)
      editor.method.update({
        integrationID: "other-integration",
        method: { id: "other-method", type: "oauth", label: "OAuth" },
        authorize: async () => ({
          mode: "code",
          url: "https://example.com/authorize",
          instructions: "",
          callback: async (code: string) => {
            if (code === "bad") throw new Error("Invalid code")
            return { type: "oauth", methodID: "other-method", access: "access", refresh: "refresh", expires: 0 }
          },
        }),
      } as never)
    })
  },
})
