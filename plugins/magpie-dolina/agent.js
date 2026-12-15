// Magpie owns the selected model and restores all declared keys on disconnect.
export const agent = {
  id: "dolina",
  name: "Dolina",
  icon: "data:image/png;base64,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",
  // All three platforms create this directory on first launch or ZIP install.
  // A standard Mac installation is also detectable before the first launch.
  dir: "~/.dolina",
  bin: "/Applications/Dolina.app/Contents/MacOS/dolina",
  config: "~/.dolina/magpie.json",
  model: "selected",
  // Magpie applies the user's agent-wide override at the gateway.
  effort: true
}

function describe(m) {
  const levels = m.efforts || []
  const efforts = ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
    .filter(level => levels.includes(level) || (level === "off" && levels.includes("none")))
  const result = {
    id: m.id, name: m.name || m.id,
    context_window: m.context || 0, max_tokens: m.output || 0,
    image: !!m.images, reasoning: levels.some(level => level !== "none" && level !== "off"),
    efforts
  }
  // Keep Magpie's decimal USD/token strings, including explicit zeroes.
  if (m.pricing && typeof m.pricing.prompt === "string" && typeof m.pricing.completion === "string") {
    const pricing = {}
    for (const field of ["prompt", "completion", "input_cache_read", "input_cache_write"]) {
      if (typeof m.pricing[field] === "string") pricing[field] = m.pricing[field]
    }
    result.pricing = pricing
  }
  return result
}

export function connect({ gateway, models }) {
  return {
    url: gateway.url,
    v1: gateway.v1,
    key: gateway.key,
    models: (models || []).map(describe)
  }
}
