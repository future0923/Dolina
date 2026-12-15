// A tiny OpenAI-compatible chat endpoint for developing Peregrine without an API key.
//
//   node dev/mock-openai.mjs            # listens on 127.0.0.1:8787
//
// The first reply to a user message streams some text and calls `bash`, or
// `write` when the message mentions "文件". After the tool result arrives it
// streams a short summary. Agents that name their shell tool `shell`
// (OpenCode 2) get that name instead of `bash`. A message containing
// "[qa:think]" first streams `reasoning_content`; one containing
// "[qa:reply]" only answers with text.

import http from "node:http";

const port = Number(process.env.PORT ?? 8787);

function chunk(delta, finishReason = null) {
  return {
    id: "mock",
    object: "chat.completion.chunk",
    created: Math.floor(Date.now() / 1000),
    model: "mock",
    choices: [{ index: 0, delta, finish_reason: finishReason }],
  };
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function think(send) {
  for (const word of ["先想", "一下", "要做什么。"]) {
    send(chunk({ role: "assistant", reasoning_content: word }));
    await sleep(15);
  }
}

http
  .createServer(async (req, res) => {
    let body = "";
    for await (const part of req) body += part;
    const request = JSON.parse(body || "{}");
    const last = request.messages?.at(-1);
    const prompt = typeof last?.content === "string" ? last.content : JSON.stringify(last?.content ?? "");
    const tools = (request.tools ?? []).map((tool) => tool.function?.name);

    res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
    const send = (data) => res.write(`data: ${JSON.stringify(data)}\n\n`);

    if (last?.role === "tool") {
      for (const word of "命令已经执行，".split("").concat(["输出是：", String(last.content).trim().slice(0, 200)])) {
        send(chunk({ content: word }));
        await sleep(15);
      }
      send(chunk({}, "stop"));
    } else if (!request.tools?.length) {
      send(chunk({ role: "assistant", content: "这是本地验收使用的会话摘要。" }));
      send(chunk({}, "stop"));
    } else if (prompt.includes("[qa:slow]")) {
      for (let index = 0; index < 80 && !res.destroyed; index++) {
        send(chunk({ role: "assistant", content: "流式验收。 " }));
        await sleep(250);
      }
      if (res.destroyed) return;
      send(chunk({}, "stop"));
    } else if (prompt.includes("[qa:reply]")) {
      if (prompt.includes("[qa:think]")) await think(send);
      for (const word of ["收到，", "这是", "一段", "回复。"]) {
        send(chunk({ role: "assistant", content: word }));
        await sleep(15);
      }
      send(chunk({}, "stop"));
    } else {
      if (prompt.includes("[qa:think]")) await think(send);
      const wantsFile = prompt.includes("文件");
      const shell = tools.includes("bash") || !tools.includes("shell") ? "bash" : "shell";
      const reviewFixture = prompt.includes("[qa:review-one]")
        ? "printf 'fn grid() { new_grid(); }\\n' > grid.rs; printf 'fn small() {}\\n' > small.rs; printf 'row\\n%.0s' {1..42} > cache.rs; printf 'line\\n' > layout.rs; printf 'test\\n' > test.rs"
        : prompt.includes("[qa:review-two]")
          ? "printf 'fn grid() { cached_grid(); }\\n' > grid.rs; printf 'fn viewport() {}\\n' > viewport.rs"
          : null;
      const call = reviewFixture
        ? { name: shell, arguments: { command: reviewFixture } }
        : wantsFile
        ? { name: "write", arguments: { path: "notes.md", content: "# Notes\n\n- written by pi\n- reviewed in Peregrine\n" } }
        : { name: shell, arguments: { command: "echo hello from pi && pwd" } };
      for (const word of ["我先", "看一下", "当前目录。\n"]) {
        send(chunk({ role: "assistant", content: word }));
        await sleep(30);
      }
      send(
        chunk({
          tool_calls: [
            {
              index: 0,
              id: `call_${Date.now()}`,
              type: "function",
              function: { name: call.name, arguments: JSON.stringify(call.arguments) },
            },
          ],
        }),
      );
      send(chunk({}, "tool_calls"));
    }
    send({ ...chunk({}), choices: [], usage: { prompt_tokens: 1200, completion_tokens: 40, total_tokens: 1240 } });
    res.end("data: [DONE]\n\n");
  })
  .listen(port, "127.0.0.1", () => console.log(`mock OpenAI endpoint on http://127.0.0.1:${port}/v1`));
