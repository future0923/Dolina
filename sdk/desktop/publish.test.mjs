import {test} from 'node:test';
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {mkdtempSync, writeFileSync, readFileSync, rmSync, existsSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';

const run = (name, ...args) => execFileSync(process.execPath, [join(import.meta.dirname, name), ...args], {stdio:'pipe'});
const fixture = t => {
  const dir = mkdtempSync(join(tmpdir(),'sdk publisher '));
  t.after(()=>rmSync(dir,{recursive:true,force:true}));
  return dir;
};

test('standalone scaffold refuses collisions and registers a callable MCP tool', t => {
  const folder=join(fixture(t),'notes');
  for (const id of ['peregrine.test','../bad','foo','a.b";']) assert.throws(()=>run('new.mjs',id,folder));
  run('new.mjs','acme.notes',folder);
  assert.throws(()=>run('new.mjs','acme.notes',folder));
  const manifest=JSON.parse(readFileSync(join(folder,'service/peregrine-plugin.json')));
  const view=readFileSync(join(folder,'view.rs'),'utf8');
  assert.match(view, /plugin: "acme.notes"/);
  assert.match(view, /server: "acme_notes"/);
  assert.equal(manifest.contributes.tools.acme_notes.ping.category,'read');
  const input = [
    {id:1,method:'initialize',params:{protocolVersion:'2025-03-26'}},
    {method:'notifications/initialized'},
    {id:2,method:'tools/list'},
    {id:3,method:'tools/call',params:{name:'ping'}},
  ].map(r=>JSON.stringify({jsonrpc:'2.0',...r})).join('\n');
  const rows=execFileSync(process.execPath,[join(folder,'service/main.mjs')],{input,encoding:'utf8'})
    .trim().split('\n').map(JSON.parse);
  assert.equal(rows[1].result.tools[0].name, 'ping');
  assert.deepEqual(rows[1].result.tools[0].annotations, {readOnlyHint:true,destructiveHint:false});
  assert.equal(JSON.parse(rows[2].result.content[0].text).reply,'pong');
});

test('market staging never overwrites an existing index or publishes partial files', t => {
  const dir=fixture(t), output=join(dir,'market'), file=join(dir,'receipt.json'), archive=join(dir,'input');
  const put = id => writeFileSync(file,JSON.stringify({id,version:'1.0.0',desktop:'12'.repeat(32),
    archive,sha256:createHash('sha256').update('demo').digest('hex')}));
  put('acme.notes');
  writeFileSync(archive,'damaged');
  assert.throws(()=>run('market.mjs', output, file),/digest mismatch/);
  writeFileSync(archive,'demo');
  assert.throws(()=>run('market.mjs',output,file,file),/duplicate/);
  put('../escape');
  assert.throws(()=>run('market.mjs',output,file));
  assert.equal(existsSync(output),false);
  put('acme.notes');
  run('market.mjs',output,file);
  const [item]=JSON.parse(readFileSync(join(output,'.peregrine-plugin/marketplace.json'))).plugins;
  assert.equal(item.source.source,'desktop');
  assert.equal(readFileSync(join(output,item.source.path),'utf8'),'demo');
  assert.throws(()=>run('market.mjs',output,file));
});
