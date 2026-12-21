#!/usr/bin/env node
// Developer-only scaffolding. A new directory is mandatory.
import {mkdirSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {join, resolve} from 'node:path';

const [id, output, extra] = process.argv.slice(2);
if (!output || extra || id.length > 48 || id.startsWith('dolina.') ||
    !/^[a-z][a-z0-9]*(?:\.[a-z][a-z0-9]*)+$/.test(id)) {
  throw new Error('usage: node new.mjs acme.notes <new-directory>');
}
const root = resolve(output);
const server = id.replaceAll('.', '_');
const write = (name, value) => writeFileSync(join(root, name),
  typeof value === 'string' ? value : JSON.stringify(value, null, 2) + '\n', {flag:'wx'});
mkdirSync(root);
try {
  mkdirSync(join(root, 'service'));
  write('desktop-module.json', {
    name: server + '_desktop',
    crates: {view: {path:'view.rs', deps:['gpui_kit','dolina_gpui','serde_json']}},
    surfaces: ['view::PAGE'],
  });
  write('view.rs', readFileSync(new URL('./view.rs.in', import.meta.url), 'utf8')
    .replace('sample.build', id).replace('"sample"', JSON.stringify(server)).replace('Revision one', id));
  write('service/dolina-plugin.json', {
    manifestVersion:1, id, name:id, description:'Rust / GPUI desktop extension',
    version:'0.1.0', api:'^1.6', execution:'declarative', runtime:{node:'>=24 <27'},
    files:['main.mjs'],
    contributes:{
      mcpServers:{[server]:{command:'node', args:['${PLUGIN_ROOT}/main.mjs']}},
      tools:{[server]:{ping:{category:'read'}}},
    },
  });
  write('service/main.mjs', `import {createInterface} from 'node:readline';
const info = {name:'${server}', version:'0.1.0'};
for await (const line of createInterface({input:process.stdin})) {
  let request;
  try { request = JSON.parse(line); } catch { continue; }
  const {id, method, params} = request;
  if (id === undefined) continue;
  let result;
  if (method === 'initialize') {
    result = {protocolVersion:params.protocolVersion, capabilities:{tools:{}}, serverInfo:info};
  } else if (method === 'tools/list') {
    result = {tools:[{name:'ping',description:'Check availability',annotations:{readOnlyHint:true,destructiveHint:false},inputSchema:{type:'object',properties:{}}}]};
  } else if (method === 'tools/call' && params?.name === 'ping') {
    result = {content:[{type:'text',text:JSON.stringify({reply:'pong'})}]};
  } else if (method === 'ping') result = {};
  console.log(JSON.stringify({jsonrpc:'2.0',id,...(result ? {result} :
    {error:{code:-32601,message:'Unknown method'}})}));
}
`);
  write('.gitignore', '/build/\n*.pem\n*.dolina\n');
  write('README.md', '# ' + id + '\n\n编辑 view.rs 开发 GPUI 页面，service/ 提供查询用的 ping。\n\n' +
    '在本目录构建，SDK 指向与客户端匹配的开发包。\n\n' +
    '    mkdir -p build\n    node "$SDK/module.mjs" --source . --out "$PWD/build/page.dylib" > build/module.json\n\n' +
    '把 service/、页面和构建回执交给发行方审核签发。用户只安装签名的 .dolina 包。\n');
} catch (error) {
  rmSync(root, {recursive:true, force:true});
  throw error;
}
