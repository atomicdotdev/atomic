import { expect, test } from "bun:test"
import { createDeferredActivation } from "../handlers/activation"

test("negative readiness is retried without starting a session", async () => {
  let initialized = false
  const calls: Array<[string, Record<string, unknown>]> = []
  const activation = createDeferredActivation({
    ready: () => initialized,
    begin: async (session, prompt) => { calls.push([session, prompt]) },
  })
  activation.remember("first", { prompt: "first request" })
  activation.remember("second", { prompt: "second request" })
  expect(await activation.activate("first")).toBe(false)
  expect(calls).toEqual([])
  initialized = true
  expect(await activation.activate("second")).toBe(true)
  expect(await activation.activate("first")).toBe(true)
  expect(calls).toEqual([
    ["second", { prompt: "second request" }],
    ["first", { prompt: "first request" }],
  ])
})

test("failed lifecycle activation preserves the prompt for retry", async () => {
  let fail = true
  const prompts: Record<string, unknown>[] = []
  const activation = createDeferredActivation({
    ready: () => true,
    begin: async (_session, prompt) => {
      prompts.push(prompt)
      if (fail) throw new Error("retry lifecycle publication")
    },
  })
  activation.remember("session", { prompt: "original input" })
  await expect(activation.activate("session")).rejects.toThrow("retry lifecycle publication")
  fail = false
  expect(await activation.activate("session")).toBe(true)
  expect(prompts).toEqual([{ prompt: "original input" }, { prompt: "original input" }])
})

test("activation clears consumed or deleted session context and caches readiness", async () => {
  let probes = 0
  const prompts: Record<string, unknown>[] = []
  const activation = createDeferredActivation({
    ready: () => { probes++; return true },
    begin: async (_session, prompt) => { prompts.push(prompt) },
  })
  activation.remember("first", { prompt: "first request" })
  await activation.activate("first")
  await activation.activate("first")
  activation.remember("second", { prompt: "deleted request" })
  activation.forget("second")
  await activation.activate("second")
  expect(prompts).toEqual([{ prompt: "first request" }, {}, {}])
  expect(probes).toBe(1)
})
