import { serve } from "./sdk.mjs";

const pages = {
  board: ["条任务", [
    ["M4-101 · 搜索面板焦点回归", "交互 · 样例项目", "进行中"],
    ["M4-102 · 检查窄窗样式", "验收 · 样例项目", "待处理"],
    ["M4-103 · 插件权限提示文案", "文案 · 样例项目", "已完成"],
  ]],
  zentao: ["条待办", [
    ["Bug 4812 · 导出 200 万行超时", "严重 · 样例项目", "待处理"],
    ["Bug 4790 · 窄窗下按钮被遮挡", "一般 · 样例项目", "进行中"],
  ]],
  build: ["次构建", [
    ["main #812", "3 分钟前 · 4 分 12 秒", "通过"],
    ["feature/export #77", "12 分钟前 · 单测 2 项失败", "失败"],
  ]],
  release: ["个版本", [
    ["样例应用 0.9.0", "12 月 12 日 · 公证待办", "待处理"],
    ["样例服务 2.4.1", "12 月 9 日", "已完成"],
  ]],
  deps: ["项更新", [
    ["ui-kit 0.3 → 0.4", "有破坏性变更", "待处理"],
    ["runtime 1.48 → 1.49", "补丁版本", "已完成"],
  ]],
};

function view([unit, rows]) {
  let onlyOpen = false;
  let refreshed = false;
  function render() {
    const items = onlyOpen ? rows.filter(([, , badge]) => !["已完成", "通过"].includes(badge)) : rows;
    return { type: "stack", children: [
      { type: "callout", tone: "neutral", text: "这里是插件提供的样例数据，不会读取或修改你的项目。" },
      { type: "row", children: [
        { type: "badge", tone: "neutral", text: `${items.length} ${unit}` },
        { type: "button", text: onlyOpen ? "显示全部" : "只看未完成", action: "toggle-open" },
        { type: "button", text: "刷新", action: "refresh" },
      ] },
      { type: "list", items: items.map(([title, detail, badge]) => ({ type: "listItem", title, detail, badge })) },
      { type: "keyValue", label: "数据来源", value: refreshed ? "合成样例 · 刚刚刷新" : "合成样例 · 未连接外部任务系统" },
    ] };
  }
  return {
    render,
    action(id) {
      if (id === "toggle-open") onlyOpen = !onlyOpen;
      else if (id === "refresh") refreshed = true;
      else throw Error("unknown action");
      return render();
    },
  };
}

serve({ views: Object.fromEntries(Object.entries(pages).map(([id, data]) => [id, view(data)])) });
