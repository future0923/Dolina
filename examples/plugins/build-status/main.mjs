import { serve } from "./sdk.mjs";

function report(event, expanded = false) {
  const summary = "合成构建 #812：通过，7 项测试通过。";
  return {
    text: expanded ? `${summary}\n${event.agent} · 第 ${event.turn} 轮` : summary,
    tree: { type: "stack", children: [
      { type: "badge", text: "构建通过", tone: "success" },
      { type: "quote", text: summary },
      expanded ? { type: "keyValue", label: "出卡时的对话", value: `${event.agent} · 第 ${event.turn} 轮；未读取正文` }
        : { type: "button", text: "查看构建详情", action: "details" },
    ] },
  };
}

serve({
  views: {
    build: {
      render() {
        return {
          type: "stack",
          children: [
            { type: "heading", text: "最近一次构建" },
            { type: "badge", text: "通过", tone: "success" },
            { type: "text", text: "这是示例数据，不连接构建服务。" }
          ]
        };
      }
    }
  },
  statusBarItems: {
    async build(host) {
      if (await host.has("storage:own")) throw Error("状态进程不应该有存储权限");
      return { text: "通过", tone: "success", detail: "上一次构建成功" };
    }
  },
  messageBlocks: {
    report: {
      render: event => report(event),
      action(action, event) {
        if (action !== "details") throw new Error("unknown_action");
        return report(event, true);
      }
    }
  }
});
