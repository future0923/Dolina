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
  extension({registerCommand(key, command){handlers[key] = command.handler;}, on(key, fn){handlers[key] = fn;}});
  const ctx = {cwd, mode:"rpc", ui:{confirm:async () => false}};
  const write = (path, toolName = "write") => handlers.tool_call({toolName,input:{path}},ctx);
  const inspect = (tests=join(cwd,"testlab"), project=cwd, toolName="mcp__testlab__project_inspect", input={}) =>
    handlers.tool_result({toolName,input,content:[{type:"text",text:JSON.stringify({tests,project})}]},ctx);
  return {write,inspect,ctx,cwd,setMode:handlers["dolina-approval"]};
}

test("accept edits fences native tests and preserves single explicit exceptions", async t => {
  const {write,inspect,ctx,cwd} = setup(t,"edits");
  assert.equal((await write("testlab/tests/a.spec.ts")).block,true);
  inspect();
  assert.equal(await write("testlab/tests/a.spec.ts"),undefined);
  const file="Example/Module/src/test/java/ExampleTest.java";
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
  const {write,inspect,cwd} = setup(t,"edits","dolina__testlab");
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

for (const server of ["", "testlab", "dolina__testlab"]) {
  test("full access never asks for native writes or edits with " + (server || "no service"), async t => {
    const {write,inspect,ctx,cwd} = setup(t,"full",server);
    ctx.ui.confirm = ctx.ui.select = () => assert.fail("unexpected permission prompt");
    const scratch = join(tmpdir(),"build-probe","init.gradle");
    assert.equal(await write(scratch),undefined);
    if (server === "testlab") inspect();
    if (server === "dolina__testlab")
      inspect(join(cwd,"testlab"),cwd,"mcp__dolina__tool_call",{name:"testlab.project_inspect"});
    for (const tool of ["write","edit"]) {
      for (const target of [scratch, "src/main.java", "testlab/tests/a.spec.ts"])
        assert.equal(await write(target,tool),undefined);
    }
  });
}

test("changing mode immediately restores the latest inspected scope and read-only rules", async t => {
  const {write,inspect,ctx,cwd,setMode} = setup(t,"ask");
  let confirms=0, approvals=0;
  ctx.ui.confirm=async () => { confirms++; return false; };
  ctx.ui.select=async () => { approvals++; return "deny"; };
  const file="src/example.ts";
  assert.equal((await write(file)).block,true);
  await setMode("full");
  inspect(join(cwd,"testlab"));
  assert.equal(await write(file,"edit"),undefined);
  await setMode("edits");
  assert.equal(await write("testlab/example.ts"),undefined);
  assert.equal((await write(file)).block,true);
  await setMode("ask");
  assert.equal((await write("testlab/example.ts")).block,true);
  await setMode("read");
  assert.equal((await write(file)).block,true);
  assert.equal((await write("testlab/example.ts")).block,true);
  assert.deepEqual([confirms,approvals],[2,1]);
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
