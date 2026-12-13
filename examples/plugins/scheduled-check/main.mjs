import { serve } from "./sdk.mjs";

async function status({ handle }, host) {
  const record = await host.storage.get(handle);
  if (!record) throw Error("运行不存在");
  const state = record.cancelled ? "cancelled" : Date.now() < record.until ? "running" : record.limit >= 3 ? "passed" : "failed";
  return { handle, state, summary: "待处理 3 项，限额 " + record.limit, cursor: 1 };
}
const text = text => ({type: "text", text});
const button = (text, action) => ({type: "button", text, action});
function queue(selected) {
  const inbox = selected === "inbox";
  return {type: "stack", children: [
    {type: "tabs", selected, items: [button("待处理", "inbox"), button("检查规则", "rules")]},
    {type: "columns", basis: 260, children: [
      {type: "panel", children: [
        {type: "heading", text: inbox ? "待处理 · 3" : "检查规则"},
        {type: "table", headers: inbox ? ["来源", "数量"] : ["预设", "上限"],
          rows: (inbox ? [["构建","2"],["文档","1"]] : [["日常检查","5"],["严格检查","2"]]).map(row => row.map(text))}
      ]},
      {type: "panel", children: [
        {type: "heading", text: inbox ? "日常检查" : "严格检查"},
        {type: "progress", id: "load", value: inbox ? 3 : 2, max: inbox ? 5 : 2},
        text(inbox ? "当前 3 项，未超过上限 5 项。" : "当前 3 项，已超出上限 1 项。")
      ]}
    ]},
    text("离线示例数据")
  ]};
}

serve({ views: {queue: {
  render: () => queue("inbox"),
  action(id) {
    if (!["inbox","rules"].includes(id)) throw Error("unknown_action");
    return queue(id);
  }
}}, jobs: { check: {
  describe: () => ({scope:"离线模拟队列", presets:[{title:"日常检查",input:{limit:5}}, {title:"严格检查",input:{limit:2}}]}),
  async start({ requestId, input }, host) {
    const previous = await host.storage.get(requestId);
    if (previous && previous.limit !== input.limit) throw Error("请求参数冲突");
    if (!previous) await host.storage.set(requestId, { limit: input.limit, until: Date.now()+3000 });
    return status({handle:requestId}, host);
  },
  async lookup({ requestId }, host) {
    return await host.storage.get(requestId) ? status({handle:requestId},host) : {state:"missing"};
  },
  async cancel({ handle }, host) {
    if ((await status({handle},host)).state === "running")
      await host.storage.set(handle, {...await host.storage.get(handle), cancelled:true});
    return status({handle}, host);
  },
  status, result: status
}}});
