import { serve } from "./sdk.mjs";

const KIND = [
  [/^docs\/|\.md$/, "docs"],
  [/(^|\/)tests?\/|_test\.|\.test\.|_tests\.rs$/, "test"],
  [/(^|\/)(Cargo\.(toml|lock)|package(-lock)?\.json|\.github\/)/, "chore"],
];
const LEFTOVERS = [
  [/\bdbg!\(/, "warning", "留下了 dbg!"],
  [/\bconsole\.log\(/, "warning", "留下了 console.log"],
  [/\b(TODO|FIXME)\b/, "info", "新增了待办标记"],
  [/\.only\(|#\[ignore\]/, "error", "测试被跳过或只跑了一部分"],
];

function kind(path) {
  return KIND.find(([pattern]) => pattern.test(path))?.[1] ?? "feat";
}

function scope(files) {
  const tops = new Set(files.map(file => file.path.split("/").slice(0, file.path.startsWith("crates/") ? 2 : 1).join("/")));
  return tops.size === 1 ? [...tops][0].replace(/^crates\//, "") : "";
}

function added(diff) {
  const lines = [];
  let path = "";
  let line = 0;
  for (const text of diff.split("\n")) {
    if (text.startsWith("+++ ")) { path = text.slice(4).replace(/^b\//, ""); continue; }
    const hunk = /^@@ -\d+(?:,\d+)? \+(\d+)/.exec(text);
    if (hunk) { line = Number(hunk[1]); continue; }
    if (!path || text.startsWith("---")) continue;
    if (text.startsWith("+")) { lines.push({ path, line, text: text.slice(1) }); line += 1; }
    else if (!text.startsWith("-")) line += 1;
  }
  return lines;
}

async function queue(host) {
  return (await host.storage.get("handoffs")) ?? [];
}

serve({
  async commitMessage(changes) {
    const files = changes.files ?? [];
    if (!files.length) return { message: "chore: 没有改动" };
    const kinds = new Set(files.map(file => kind(file.path)));
    const type = kinds.size === 1 ? [...kinds][0] : kinds.has("feat") ? "feat" : [...kinds][0];
    const where = scope(files);
    const names = files.slice(0, 3).map(file => file.path.split("/").pop()).join("、");
    const more = files.length > 3 ? ` 等 ${files.length} 个文件` : "";
    const body = files.map(file => `- ${file.status} ${file.path}`).join("\n");
    return { message: `${type}${where ? `(${where})` : ""}: 更新 ${names}${more}\n\n${body}${changes.truncated ? "\n- 改动过长，只看了前 64 KB" : ""}` };
  },
  reviewProviders: {
    async leftovers(changes) {
      const comments = [];
      for (const { path, line, text } of added(changes.diff ?? "")) {
        for (const [pattern, severity, note] of LEFTOVERS) {
          if (pattern.test(text) && comments.length < 100) comments.push({ path, line, severity, text: `${note}：${text.trim().slice(0, 120)}` });
        }
      }
      return { comments };
    },
  },
  handoffTargets: {
    async queue(handoff, host) {
      const items = await queue(host);
      items.push({ title: handoff.title, summary: handoff.summary, project: handoff.project, at: new Date().toISOString(), done: false });
      await host.storage.set("handoffs", items.slice(-50));
      const open = items.filter(item => !item.done).length;
      return { message: `已记进交接清单，待处理 ${open} 条` };
    },
  },
  automationTriggers: {
    async "new-handoff"(check, host) {
      const items = await queue(host);
      const next = items.find(item => !item.done && item.project === check.project);
      if (!next) return { fire: false };
      next.done = true;
      await host.storage.set("handoffs", items);
      return { fire: true, note: `接着处理这条交接「${next.title}」：\n${next.summary}` };
    },
  },
  automationActions: {
    async log(run, host) {
      const log = (await host.storage.get("log")) ?? [];
      log.push({ plan: run.plan, status: run.status, at: new Date().toISOString(), reply: run.reply.slice(0, 500) });
      await host.storage.set("log", log.slice(-100));
      return { message: `已记进团队日志（共 ${Math.min(log.length, 100)} 条）` };
    },
  },
});
