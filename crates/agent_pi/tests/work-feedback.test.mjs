import assert from "node:assert/strict";
import {test} from "node:test";
import extension from "../assets/dolina-extension.ts";

test("native failures give one hint per task without replaying an error or a refusal", t => {
  const env = {...process.env};
  t.after(() => {process.env = env;});
  process.env.DOLINA_APPROVED_MCP = '["dolina_work"]';
  process.env.DOLINA_APPROVAL = "ask";
  const handlers = {};
  extension({registerCommand(){}, on(name, handler){handlers[name] = handler;}});
  const result = (text, toolName = "read") => handlers.tool_result({
    toolName, isError:true, content:[{type:"text",text}]
  }, {mode:"rpc"});
  for (let i = 0; i < 3; ++i) {
    assert.equal(result("permission denied"), undefined);
    assert.equal(result("error","mcp__plugin__read"), undefined);
  }
  for (let i = 0; i < 2; ++i) {
    handlers.agent_start();
    assert.equal(result("missing"), undefined);
    const output = result("missing");
    assert.equal(output.content[0].text, "missing");
    assert.match(output.content[1].text, /重复/);
    assert.equal(result("missing"), undefined);
  }
});
