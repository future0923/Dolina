// Deterministic Responses SSE fixture for the real Codex app-server. It
// requests one harmless write outside the isolated workspace, or emits a
// slow response that the client can interrupt. Run on loopback only.
import http from "node:http";
import { randomUUID } from "node:crypto";
import path from "node:path";

const target = process.env.DOLINA_SMOKE_TARGET;
if (!target || !path.isAbsolute(target) || path.basename(target) !== "approval-marker.txt") {
  throw new Error("set DOLINA_SMOKE_TARGET to an isolated approval-marker.txt");
}
const command = "printf 'approved once\\n' >> " + "'" + target.replaceAll("'", "'\\''") + "'";
const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

http.createServer(async (req, res) => {
  if (!req.url?.endsWith("/responses")) {
    res.writeHead(404).end();
    return;
  }
  let body = "";
  for await (const part of req) body += part;
  const request = JSON.parse(body);
  const id = randomUUID().replaceAll("-", "");
  let seq = 0;
  res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
  const emit = (type, props) => {
    if (res.destroyed) return;
    res.write(`event: ${type}\ndata: ${JSON.stringify({ type, sequence_number: seq++, ...props })}\n\n`);
  };
  const response = {
    id: "resp_" + id, object: "response", created_at: 1, model: "dolina-mock",
    status: "in_progress", output: [], error: null, incomplete_details: null,
  };
  emit("response.created", { response });
  let item;
  if (process.env.DOLINA_SMOKE_TEXT === "1" || process.env.DOLINA_SMOKE_SLOW === "1" ||
      request.input?.some((i) => i.type === "function_call_output")) {
    item = { id: "msg_" + id, type: "message", role: "assistant", status: "in_progress", content: [] };
    emit("response.output_item.added", { output_index: 0, item });
    const part = { type: "output_text", text: "", annotations: [] };
    emit("response.content_part.added", { item_id: item.id, output_index: 0, content_index: 0, part });
    const words = process.env.DOLINA_SMOKE_SLOW === "1" ? Array(100).fill("streaming ") : ["Native ", "approval handled."];
    for (const delta of words) {
      if (res.destroyed) return;
      part.text += delta;
      emit("response.output_text.delta", { item_id: item.id, output_index: 0, content_index: 0, delta });
      await pause(50);
    }
    item.status = "completed";
    item.content = [part];
    emit("response.output_text.done", { item_id: item.id, output_index: 0, content_index: 0, text: part.text });
    emit("response.content_part.done", { item_id: item.id, output_index: 0, content_index: 0, part });
  } else {
    const tool = request.tools?.find((tool) => tool.name === "exec_command" || tool.name === "shell_command");
    if (!tool) {
      console.error("Expected a native shell tool; available tools:", request.tools?.map((t) => t.name ?? t.type));
      res.destroy();
      return;
    }
    item = { id: "fc_" + id, call_id: "call_" + id, type: "function_call", name: tool.name, arguments: "" };
    emit("response.output_item.added", { output_index: 0, item });
    const field = tool.parameters?.properties?.cmd ? "cmd" : "command";
    item.arguments = JSON.stringify({ [field]: command, sandbox_permissions: "require_escalated", justification: "Write the isolated approval test marker." });
    emit("response.function_call_arguments.delta", { item_id: item.id, output_index: 0, delta: item.arguments });
    emit("response.function_call_arguments.done", { item_id: item.id, output_index: 0, arguments: item.arguments });
  }
  item.status = "completed";
  emit("response.output_item.done", { output_index: 0, item });
  response.status = "completed";
  response.output = [item];
  response.usage = { input_tokens: 20, input_tokens_details: { cached_tokens: 0 }, output_tokens: 5, output_tokens_details: { reasoning_tokens: 0 }, total_tokens: 25 };
  emit("response.completed", { response });
  res.end();
}).listen(Number(process.env.PORT ?? 0), "127.0.0.1", function () {
  console.log(this.address().port);
});
