import { test } from "node:test"
import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { agent, connect } from "./agent.js"

const gateway = { url: "http://localhost:3425", v1: "http://localhost:3425/v1", key: "fixture" }

test("uses one local icon and portable paths for Magpie", () => {
  const pkg = JSON.parse(readFileSync(new URL("./package.json", import.meta.url)))
  assert.equal(agent.id, "dolina")
  assert.equal(agent.name, "Dolina")
  assert.equal(agent.bin, "/Applications/Dolina.app/Contents/MacOS/dolina")
  assert.equal(agent.icon, pkg.magpie.icon)
  assert.match(agent.icon, /^data:image\//)
  assert.equal(agent.config, "~/.dolina/magpie.json")
  assert.equal(agent.dir, "~/.dolina")
  assert.equal(agent.model, "selected")
  assert.equal(agent.effort, true)
})

test("sends only declared fields and preserves decimal prices, including zero", () => {
  const pricing = { prompt: "0", completion: "0.0000001", input_cache_read: "0.00000003", input_cache_write: "0.0000002" }
  const result = connect({ gateway, models: [{
    id: "one", context: 512, output: 64, images: true, efforts: ["high", "unknown", "none", "low", "low"],
    pricing: { ...pricing, unknown: "private" }, credentials: "private"
  }, { id: "two" }] })
  assert.deepEqual(result, { ...gateway, models: [
    { id: "one", name: "one", image: true, reasoning: true, context_window: 512, max_tokens: 64,
      efforts: ["off", "low", "high"], pricing },
    { id: "two", name: "two", image: false, reasoning: false, context_window: 0, max_tokens: 0, efforts: [] }
  ] })
  assert.deepEqual(connect({ gateway, models: null }).models, [])
})
