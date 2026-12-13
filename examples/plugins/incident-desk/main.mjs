import { serve } from "./sdk.mjs";

// Standalone fixture. No network, storage, system account or external side effect.
const issue = connection => ({
  kind: "incident", id: "42", title: "队列处理超时", status: "待处理",
  fields: [["团队", connection.fields.team]], updated: "2026-12-12"
});
serve({ taskSources: { incidents: {
  list: async connection => [issue(connection)],
  get: async (connection, {kind, id}) => kind === "incident" && id === "42" ? issue(connection) : {issue:"missing"},
  lookup: async (connection, {kinds,id}) => kinds.map(kind => kind === "incident" && id === "42" ? issue(connection) : {issue:"missing"}),
  async write(connection, task) {
    if (!connection.allowWrite || connection.writeId !== task.id || task.id !== "42" || task.kind !== "incident"
      || task.operation !== "handoff" || !/^\d+$/.test(task.fields.ownerId ?? "") || !task.note?.trim()
      || task.status !== "待处理" || issue(connection).updated !== task.updated) return {rejected:"请核对工单及接手人工号"};
    return {applied:true};
  }
}}});
