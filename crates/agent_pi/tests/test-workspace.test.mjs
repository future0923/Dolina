import assert from "node:assert/strict";
import {test} from "node:test";
import {mkdtempSync, mkdirSync, symlinkSync, writeFileSync, linkSync, rmSync} from "node:fs";
import {join} from "node:path";
import {tmpdir} from "node:os";
import extension from "../assets/dolina-extension.ts";

function setup(t, mode = "ask", server = "testlab") {
  const cwd = mkdtempSync(join(tmpdir(), "dolina-workspace-"));
  const env = {...process.env};
  t.after(() => { process.env = env; rmSync(cwd,{recursive:true,force:true}); });
  process.env.DOLINA_TEST_SERVICE = server;
  process.env.DOLINA_APPROVAL = mode;
  const handlers = {};
  extension({registerCommand(){}, on(key, fn){handlers[key] = fn;}});
  const ctx = {cwd, mode:"rpc", ui:{confirm:async () => false}};
  const write = (path, toolName = "write") => handlers.tool_call({toolName,input:{path}},ctx);
  const inspect = (tests=join(cwd,"testlab"), project=cwd, toolName="mcp__testlab__project_inspect", input={}) =>
    handlers.tool_result({toolName,input,content:[{type:"text",text:JSON.stringify({tests,project})}]},ctx);
  return {write,inspect,ctx,cwd};
}

for (const mode of ["edits","full"]) test("test scope fences native tests and preserves single explicit exceptions in "+mode, async t => {
  const {write,inspect,ctx,cwd} = setup(t,mode);
  assert.equal((await write("testlab/tests/a.spec.ts")).block,true);
  inspect();
  assert.equal(await write("testlab/tests/a.spec.ts"),undefined);
  const file="Auth/Auth-Main/src/test/java/CommuteAddressTest.java";
  for (const target of [file,"testlab/../"+file,"testlab2/tests/a.ts",join(cwd,"src","main.java")])
    assert.equal((await write(target,"edit")).block,true);
  ctx.ui.confirm = async () => true;
  assert.equal(await write(file),undefined);
  ctx.ui.confirm = async () => false;
  assert.equal((await write(file)).block,true);
  inspect(cwd);
  assert.equal((await write(file)).block,true);
  assert.equal(await write("tests/ios/a.spec.ts"),undefined);
  inspect(cwd,join(cwd,"bad"));
  assert.equal((await write("tests/ios/a.spec.ts")).block,true);
});

test("reject sibling, symlink and hard link escapes and respect merged MCP identity", async t => {
  const {write,inspect,cwd} = setup(t,"full","dolina__testlab");
  const root=join(cwd,"testlab");
  mkdirSync(root);
  symlinkSync(cwd,join(root,"link"),"junction");
  writeFileSync(join(cwd,"business"),"old");
  linkSync(join(cwd,"business"),join(root,"copy"));
  inspect();
  assert.equal((await write("testlab/test.ts")).block,true);
  inspect(root,cwd,"mcp__dolina__tool_call",{name:"testlab.project_inspect"});
  assert.equal(await write("testlab/test.ts"),undefined);
  for (const target of ["testlab/link/new","testlab/copy","testlab/.git/config"])
    assert.equal((await write(target)).block,true);
});

test("read-only still wins and normal development is unchanged", async t => {
  const {write,inspect}=setup(t,"read");
  inspect();
  assert.equal((await write("testlab/foo.ts")).block,true);
  const normal=setup(t,"edits","");
  assert.equal(await normal.write("src/main.java"),undefined);
});

test("ask requires an edit decision and edits checks the workspace boundary", async t => {
  for (const mode of ["ask","edits"]) {
    const {write,ctx,cwd}=setup(t,mode,"");
    ctx.ui.select=async () => "deny";
    assert.equal(!!(await write("src/a"))?.block,mode==="ask");
    symlinkSync(tmpdir(),join(cwd,"outside"),"junction");
    for (const path of ["../other","outside/other",".git/config"])
      assert.equal((await write(path)).block,true);
  }
});
