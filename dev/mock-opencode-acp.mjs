#!/usr/bin/env node

import { readFileSync } from "node:fs";
import { createInterface } from "node:readline";

const state = () => readFileSync(process.env.PEREGRINE_MOCK_OPENCODE_STATE, "utf8").trim();
if (process.argv.includes("--version")) {
    console.log(state() === "outdated" ? "1.14.0" : "2.4.4");
    process.exit(0);
}
if (!process.argv.includes("acp")) process.exit(2);

const sessionId = state() === "overview" ? `ses_peregrine_ui_${process.pid}` : "ses_peregrine_ui";
let mode = "peregrine-auto";
let prompt;
let timers = [];
const output = frame => console.log(JSON.stringify({ jsonrpc: "2.0", ...frame }));
const result = (id, value = {}) => output({ id, result: value });
const update = value => output({ method: "session/update", params: { sessionId, update: value } });
const config = () => [
    { id: "mode", category: "mode", currentValue: mode, options: [
        { value: "peregrine-readonly", name: "Read-only" },
        { value: "peregrine-auto", name: "Automatic" },
        { value: "peregrine-bypass", name: "Bypass" },
    ] },
    { id: "model", category: "model", currentValue: "mock/mock", options: [{ value: "mock/mock", name: "ACP UI Fixture" }] },
];
const commands = () => update({ sessionUpdate: "available_commands_update", availableCommands: [
    { name: "init", description: "为项目生成说明" },
    { name: "review", description: "检查当前改动", input: { hint: "[path]" } },
    { name: "test", description: "运行项目测试" },
] });
const plan = index => update({ sessionUpdate: "plan", entries: ["读代码", "修改 config.rs", "运行测试"].map((content, item) => ({
    content, status: item < index ? "completed" : item === index ? "in_progress" : "pending", priority: "medium",
})) });
const reply = text => update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text } });
const finish = stopReason => {
    for (const timer of timers) clearTimeout(timer);
    timers = [];
    if (prompt !== undefined) result(prompt, { stopReason });
    prompt = undefined;
};
for await (const line of createInterface({ input: process.stdin })) {
    const { id, method, params, result: response } = JSON.parse(line);
    if (id === "overview-approval" && !method && prompt !== undefined) {
        const allowed = response?.outcome?.optionId === "once";
        reply(allowed ? "已收到允许；夹具未执行任何命令。" : "已收到拒绝；夹具未执行任何命令。");
        timers.push(setTimeout(() => finish(allowed ? "end_turn" : "cancelled"), 2500));
        continue;
    }
    switch (method) {
        case "initialize":
            result(id, { protocolVersion: 1, agentCapabilities: { promptCapabilities: { image: state() !== "attachments-text" }, sessionCapabilities: { resume: {} } },
                authMethods: [{ id: "opencode-login", name: "OpenCode" }] });
            break;
        case "authenticate":
            if (state() === "login") output({ id, error: { code: -32000, message: "Authentication required" } });
            else result(id);
            break;
        case "session/new":
        case "session/resume":
            result(id, { sessionId, configOptions: config() });
            commands();
            break;
        case "session/set_config_option":
            if (params.configId === "mode") mode = params.value;
            result(id, { configOptions: config() });
            break;
        case "session/prompt":
            prompt = id;
            if (params.prompt[0]?.text?.startsWith("Write a Git commit message")) {
                if (state() === "commit-failure") {
                    output({ id, error: { code: -32000, message: "Fixture generation failed" } });
                    prompt = undefined;
                    break;
                }
                timers.push(setTimeout(() => reply("Update the isolated review fixture"), 600));
                timers.push(setTimeout(() => { reply("\n\n- Preserve the approved commit scope"); finish("end_turn"); }, 2000));
                break;
            }
            if (state() === "overview") {
                const message = params.prompt[0]?.text || "";
                if (message.includes("approval")) {
                    output({ id: "overview-approval", method: "session/request_permission", params: {
                        sessionId,
                        toolCall: { toolCallId: "overview-tool", title: "echo overview-fixture", name: "shell", kind: "execute",
                            status: "pending", rawInput: { command: "echo overview-fixture" } },
                        options: [{ kind: "allow_once", name: "Allow once", optionId: "once" },
                            { kind: "reject_once", name: "Reject", optionId: "reject" }],
                    }});
                } else if (message.includes("terminal-check")) {
                    update({ sessionUpdate: "tool_call", toolCallId: "terminal-fixture", title: "fixture log", name: "shell",
                        kind: "execute", status: "in_progress", rawInput: { command: "fixture log (not executed)" } });
                    const logs = count => update({ sessionUpdate: "tool_call_update", toolCallId: "terminal-fixture", status: "in_progress",
                        content: [{ type: "content", content: { type: "text", text: Array.from({ length: count }, (_, line) => `fixture line ${line + 1}`).join("\n") } }] });
                    for (const [index, count] of [70, 120, 180, 240].entries()) {
                        timers.push(setTimeout(() => logs(count), 300 + index * 5000));
                    }
                    timers.push(setTimeout(() => finish("end_turn"), 20000));
                } else {
                    reply("正在检查总览的会话状态；这是隔离的模拟回复。");
                    timers.push(setTimeout(() => { reply("\n\n已完成检查。"); finish("end_turn"); }, message.includes("slow") ? 120000 : 3500));
                }
                break;
            }
            plan(0);
            timers.push(setTimeout(() => { plan(1); reply("已读完加载逻辑。"); }, 1500));
            timers.push(setTimeout(() => { plan(2); reply("\n\n正在运行测试。"); }, 3500));
            timers.push(setTimeout(() => { plan(3); reply("\n\n测试通过。"); finish("end_turn"); }, state() === "slow" ? 28000 : 8000));
            break;
        case "session/cancel":
            finish("cancelled");
            break;
    }
}
