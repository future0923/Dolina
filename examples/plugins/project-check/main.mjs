import { randomUUID } from 'node:crypto';
import { readFileSync, readdirSync, renameSync, writeFileSync } from 'node:fs';
import { basename, join } from 'node:path';
import { createInterface } from 'node:readline';

const methods = [
  ['check_folders', '检查当前项目的目录，把最近一次结果保存为 .project-check.json'],
  ['check_states', '读取目录检查的运行状态'],
  ['recent_checks', '返回最近一次目录检查'],
  ['check_details', '按运行编号读取目录检查报告'],
];
const tools = methods.map(([name, description]) => ({
  name, description,
  inputSchema: name === 'check_details'
    ? {type: 'object', properties: {runId: {type: 'string'}}, required: ['runId']}
    : {type: 'object', properties: {}},
  annotations: {readOnlyHint: name !== 'check_folders'},
}));

function check(directory) {
  const started = Date.now();
  let error;
  try {
    readdirSync(directory);
  } catch (failure) {
    error = failure.code;
  }
  const result = error ? 'failed' : 'passed';
  const attempt = {durationMs: Date.now() - started, steps: [], checks: [], observations: [], error};
  return {caseId: directory, project: 'filesystem', title: basename(directory), file: 'main.mjs',
    line: 1, result, attempts: [attempt]};
}

function call({name, arguments: args, _meta: meta}) {
  const project = meta?.['peregrine/project'];
  if (!project?.dirs?.length) throw Error('请在项目对话中运行');
  const file = join(project.root, '.project-check.json');
  if (name === 'check_folders') {
    const startedAt = new Date();
    const cases = project.dirs.map(check);
    const passed = cases.filter(item => item.result === 'passed').length;
    const summary = {total: cases.length, passed, failed: cases.length - passed};
    const run = {runId: randomUUID(), title: project.name, startedAt, endedAt: new Date(),
      projects: ['filesystem'], state: summary.failed ? 'failed' : 'passed',
      platforms: [{name: 'filesystem', ...summary, results: cases.map(item => item.result)}]};
    const report = {run, summary, cases, planned: cases.length, sourceConversation: meta['peregrine/sourceConversation']};
    const temp = file + '.' + run.runId;
    writeFileSync(temp, JSON.stringify(report), {flag: 'wx', mode: 0o600});
    renameSync(temp, file);
    return run;
  }
  let report;
  try {
    report = JSON.parse(readFileSync(file, 'utf8'));
  } catch (error) {
    if (error.code !== 'ENOENT') throw error;
  }
  if (name === 'check_states') return report ? [report.run] : [];
  if (name === 'recent_checks') return {runs: report ? [report.run] : []};
  if (name === 'check_details' && report && report.run.runId === args.runId) return report;
  throw Error('只保留最近一次检查结果');
}

for await (const line of createInterface({input: process.stdin})) {
  const {id, method, params} = JSON.parse(line);
  if (id === undefined) continue;
  const response = {jsonrpc: '2.0', id};
  if (method === 'initialize') {
    response.result = {protocolVersion: params.protocolVersion, capabilities: {tools: {}},
      serverInfo: {name: 'project-check', version: '0.1.0'}};
  } else if (method === 'tools/list') response.result = {tools};
  else if (method === 'ping') response.result = {};
  else if (method === 'tools/call') {
    try {
      response.result = {content: [{type: 'text', text: JSON.stringify(call(params))}]};
    } catch (error) {
      response.result = {isError: true, content: [{type: 'text', text: error.message}]};
    }
  } else response.error = {code: -32601, message: 'Unknown method'};
  console.log(JSON.stringify(response));
}
