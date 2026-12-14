import { randomUUID } from "node:crypto";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export const endpoints = {
  pi: "/v1/chat/completions", opencode: "/v1/chat/completions",
  codex: "/v1/responses", claude: "/v1/messages",
};

// A minimal profile per process. Never copy a real profile or its credentials.
export function configure(engine, env, model, token, port) {
  const root = "http://127.0.0.1:" + port;
  const dir = name => {
    const path = join(env.HOME, name);
    mkdirSync(path, { recursive: true });
    return path;
  };
  const json = (path, value) => writeFileSync(path, JSON.stringify(value));
  if (engine === "pi") {
    env.PI_CODING_AGENT_DIR = dir("pi");
    env.PI_CODING_AGENT_SESSION_DIR = dir("sessions");
    env.PI_SKIP_VERSION_CHECK = "1";
    json(join(env.PI_CODING_AGENT_DIR, "settings.json"), { defaultModel: model, defaultProvider: "magpie" });
    json(join(env.PI_CODING_AGENT_DIR, "models.json"), { providers: { magpie: {
      name: "magpie", api: "openai-completions", baseUrl: root + "/v1", apiKey: token,
      compat: { sendSessionAffinityHeaders: true }, models: [{ id: model, name: "Peregrine Probe", input: ["text"] }],
    } } });
  } else if (engine === "codex") {
    env.CODEX_HOME = dir("codex");
    writeFileSync(join(env.CODEX_HOME, "config.toml"), [
      'model_provider = "magpie"', "model = " + JSON.stringify(model),
      "[model_providers.magpie]", 'name = "magpie"', 'base_url = "' + root + '/v1"',
      'wire_api = "responses"', 'experimental_bearer_token = "' + token + '"',
      "requires_openai_auth = false",
    ].join("\n") + "\n");
  } else if (engine === "claude") {
    env.CLAUDE_CONFIG_DIR = dir(".claude");
    env.CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC = "1";
    const settings = {
      ANTHROPIC_MODEL: model, ANTHROPIC_BASE_URL: root, ANTHROPIC_AUTH_TOKEN: token,
      ANTHROPIC_DEFAULT_HAIKU_MODEL: model, ANTHROPIC_SMALL_FAST_MODEL: model,
    };
    Object.assign(env, settings);
    json(join(env.CLAUDE_CONFIG_DIR, "settings.json"), { model, env: settings });
  } else {
    env.OPENCODE_DISABLE_AUTOUPDATE = "1";
    const provider = {
      name: "magpie", package: "aisdk:@ai-sdk/openai-compatible",
      compatibility: { supportsPromptCacheKey: true },
      settings: { apiKey: token, baseURL: root + "/v1" },
      models: { [model]: { name: "Peregrine Probe" } },
    };
    env.OPENCODE_CONFIG_CONTENT = JSON.stringify({ model: "magpie/" + model, providers: { magpie: provider } });
    writeFileSync(join(dir(".config/opencode"), "opencode.json"), env.OPENCODE_CONFIG_CONTENT);
  }
}

// Deliberately fixed. Never derive a mock answer from an injected snapshot.
export function fixedReply(res, engine, model) {
  const id = randomUUID().replaceAll("-", "");
  res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
  const emit = (type, data) => res.write("event: " + type + "\ndata: " + JSON.stringify({ type, ...data }) + "\n\n");
  if (engine === "claude") {
    emit("message_start", { message: { id: "msg_" + id, type: "message", role: "assistant", model,
      content: [], stop_reason: null, stop_sequence: null, usage: { input_tokens: 20, output_tokens: 0 } } });
    emit("content_block_start", { index: 0, content_block: { type: "text", text: "" } });
    emit("content_block_delta", { index: 0, delta: { type: "text_delta", text: "OK" } });
    emit("content_block_stop", { index: 0 });
    emit("message_delta", { delta: { stop_reason: "end_turn", stop_sequence: null }, usage: { output_tokens: 1 } });
    emit("message_stop", {});
  } else if (engine === "codex") {
    let seq = 0;
    const event = (type, data) => emit("response." + type, { sequence_number: seq++, ...data });
    const response = { id: "resp_" + id, model, object: "response", created_at: Math.floor(Date.now() / 1000) };
    const item = { id: "msg_" + id, type: "message", role: "assistant", content: [], status: "in_progress" };
    const part = { type: "output_text", text: "OK", annotations: [] };
    event("created", { response: { ...response, status: "in_progress", output: [] } });
    event("output_item.added", { output_index: 0, item });
    event("output_text.delta", { output_index: 0, item_id: item.id, content_index: 0, delta: part.text });
    item.content = [part];
    item.status = "completed";
    event("output_item.done", { output_index: 0, item });
    event("completed", { response: { ...response, output: [item], status: "completed",
      usage: { input_tokens: 20, output_tokens: 1, total_tokens: 21 } } });
  } else {
    const chunk = (delta, finish_reason = null) => "data: " + JSON.stringify({
      id, object: "chat.completion.chunk", model, created: Math.floor(Date.now() / 1000),
      choices: [{ index: 0, delta, finish_reason }],
    }) + "\n\n";
    res.write(chunk({ role: "assistant", content: "OK" }) + chunk({}, "stop") + "data: [DONE]\n\n");
  }
  res.end();
}
