// Local acceptance for the live scenario itself. No model or hardware.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { endpoint } from "../../dolina-plugins/plugins/testlab/packages/plugin/dist/location.mjs";
import { isolatedRelayEnv, waitForRelayExit } from "../../dolina-plugins/plugins/testlab/test/relay-fixture.mjs";
import { authorizedSuite } from "./authorized-testlab.mjs";

const pkg=process.env.TESTLAB_QA_PACKAGE;
for(const scenario of ["auto","locators","adaptive","author","recovery","stability","accounts"])test(scenario==="recovery"
  ?"recovery binds a lost receipt to the original failed run, checks ownership and never replays it"
  :scenario==="accounts"?"accounts switch under an authorized local sequence and independently restore the initial login after each round"
  :scenario==="stability"?"stability verifies five formal receipts, their individual checks, baseline recovery and batch continuity"
  :`${scenario} requires original assertions, real helper hits and a current formal report`,{
  timeout:60000, skip:!pkg&&"Set TESTLAB_QA_PACKAGE to a staged Test Lab service",
}, async t=>{
  const root=mkdtempSync(join(realpathSync(tmpdir()),"dolina-independent-"));
  t.after(()=>rmSync(root,{recursive:true,force:true}));
  const data=join(root,"data"),project=join(root,"project"),cwd=join(project,"testlab");
  mkdirSync(project);
  const dependencies=fileURLToPath(new URL("../../dolina-plugins/plugins/testlab/node_modules",import.meta.url));
  const fixture=await authorizedSuite(root,pkg,dependencies,{independent:scenario});
  renameSync(join(root,"suite"),cwd);
  const targets=fixture.targets??JSON.parse(fixture.requirements.split("\n")[1]);
  const relay=endpoint(project,join(data,"testlab"));
  const child=spawn(process.execPath,[join(fixture.plugin,"dist/testlabd.mjs")],{
    cwd:project,windowsHide:true,env:isolatedRelayEnv(root,data),stdio:["pipe","pipe","inherit"]
  });
  const exit=once(child,"exit");
  const lines=createInterface({input:child.stdout})[Symbol.asyncIterator]();
  let serial=0,sourceTurn=randomUUID();
  const enrolled=new Set(),observed=new Set();
  async function rpc(method,params){
    const id=++serial;
    child.stdin.write(JSON.stringify({jsonrpc:"2.0",id,method,params})+"\n");
    const reply=JSON.parse((await lines.next()).value);
    assert.equal(reply.id,id);
    assert.equal(reply.error,undefined);
    return reply.result;
  }
  async function call(name,args){
    const r=await rpc("tools/call",{name,arguments:args,_meta:{"dolina/sourceConversation":"test-owner",
      ...(["recovery","stability","accounts"].includes(scenario)&&{"dolina/sourceTurn":sourceTurn})}});
    assert.ok(!r.isError,r.content[0].text);
    const body=JSON.parse(r.content[0].text);
    if(scenario==="accounts"||scenario==="stability"){
      const delivery=r._meta?.["dolina/delivery"];
      if(name==="run_start"&&!body.deduplicated){
        assert.deepEqual(delivery,{phase:"start",ids:[body.runId]});
        enrolled.add(body.runId);
      }else if(name==="run_report"){
        assert.equal(delivery?.phase,"result");
        assert.ok(delivery.ids.includes(args.runId));
        for(const id of delivery.ids){
          assert.ok(enrolled.has(id));
          observed.add(id);
        }
      }
    }
    return body;
  }
  async function run(requestId,purpose,index=0,options={}){
    const {catalog}=await call("workspace_snapshot",{section:"overview"});
    let receipt=await call("run_start",{requestId,purpose,projects:["android","ios"],...targets,catalogKey:catalog[index].catalogKey,...options});
    const {runId}=receipt;
    let cursor={runId,waitFor:"completion",afterSeq:0};
    while(receipt.nextForResult?.name==="run_status"||["running","queued","building"].includes(receipt.state)){
      cursor=receipt.nextForResult?.arguments??cursor;
      receipt=await call("run_status",{...cursor,waitMs:5000});
    }
    const report=await call("run_report",{runId});
    if(["stability","recovery","accounts"].includes(scenario)){
      assert.equal(report.evidenceOrigin?.device,"synthetic");
      assert.equal(report.evidenceOrigin?.data,"synthetic");
    }
    return report;
  }
  try{
    await rpc("initialize",{protocolVersion:"2025-03-26"});
    if(scenario==="stability"||scenario==="accounts"){
      const projects=["android"],id=randomUUID(),seen=new Set();
      const start=(round,accountTag,requestId=randomUUID())=>run(requestId,"regression",0,{
        projects,writeScope:fixture.aliases&&accountTag!=="invalid"?{projects,accountSequence:fixture.aliases}:{projects,accountTag},unattended:true,stability:{id,round}
      });
      await assert.rejects(start(1,"invalid"),/isolated Android/);
      for(const [i,profile] of [0,1,2,0,2].entries()){
        const round=i+1,tag=fixture.accountTags[profile],requestId=randomUUID();
        const report=await start(round,tag,requestId);
        assert.equal(report.run.state,"passed",JSON.stringify([report.errors,report.acceptance,report.cases?.[0]?.attempts?.[0]?.error]));
        assert.equal(report.acceptance.stability?.completed,round);
        assert.equal(report.acceptance.stability.status,round===5?"complete":"pending");
        assert.equal(report.acceptance.roundTrip.eligible,true);
        if(fixture.aliases)assert.equal(report.acceptance.roundTrip.device.loginRestored,true);
        seen.add(report.run.runId);
        assert.equal(seen.size,round);
        if(i===0)assert.equal((await start(1,tag,requestId)).run.runId,report.run.runId);
        if(i===3)assert.equal(fixture.verify(),false);
      }
      assert.equal(fixture.verify(),true);
      assert.deepEqual(enrolled,seen);
      assert.deepEqual(observed,seen);
      const runId=[...seen].at(-1);
      const review=async()=> (await call("run_report",{runId})).acceptance;
      assert.equal((await review()).stability.hostReview,"required");
      // An isolated host record arrives after the reply. A later report
      // must recheck it, even when the business verdict was cached.
      const {deliveryKey}=await import(pathToFileURL(join(fixture.plugin,"dist/unattended.mjs")));
      const key=deliveryKey("test-owner",sourceTurn);
      const file=join(data,"turn-receipts",key+".json");
      mkdirSync(join(data,"turn-receipts"),{recursive:true});
      const save=intervened=>writeFileSync(file,JSON.stringify({key,intervened,answer:true,clean:true,sameRoute:true,
        results:[...seen].map(id=>({id,reported:true,referenced:true}))}));
      sourceTurn=randomUUID();
      save(false);
      assert.equal((await review()).delivery?.eligible,true);
      save(true);
      assert.equal((await review()).stability.hostReview,"incomplete");
      const spec=join(cwd,"tests/mobile/follow.spec.ts");
      writeFileSync(spec,readFileSync(spec,"utf8")+"\n// changed since the last run");
      assert.equal(fixture.verify(),false);
      return;
    }
    if(scenario==="recovery"){
      const projects=["android"],writeScope={projects,accountTag:fixture.accountTag};
      await assert.rejects(run("malformed","regression",0,{projects,writeScope,invalid:true}),/Invalid tool arguments/);
      const first=await run("original","regression",0,{projects,writeScope});
      assert.equal(first.run.state,"failed",JSON.stringify(first.errors));
      assert.match(first.errors.join(),/RESTORE_UNVERIFIED/);
      const duplicate=await run("original","regression",0,{projects,writeScope});
      assert.equal(duplicate.run.runId,first.run.runId);
      assert.equal(fixture.verify(),false);
      const original=first.run.runId;
      const recovery={projects,writeScope:{...writeScope,recoverRunId:original}};
      await assert.rejects(run("wrong-device","debug",2,{...recovery,androidDevice:"other"}),/isolated Android/);
      await assert.rejects(run("wrong-account","debug",2,{...recovery,writeScope:{...recovery.writeScope,accountTag:"abc"}}),/isolated Android/);
      const check=await run("verify","debug",1,{projects,writeScope:{...writeScope,verifyRunId:original}});
      assert.equal(check.run.state,"failed");
      assert.equal(fixture.verify(),false);
      const last=await run("recover","debug",2,recovery);
      assert.equal(last.run.state,"passed",JSON.stringify(last.errors));
      await assert.rejects(run("same-turn-new-id","regression",0,{projects,writeScope}),/WRITE_TURN_REPLAY/);
      const {catalog}=await call("workspace_snapshot",{section:"overview"});
      const proof=await call("run_start",{requestId:"already-verified",purpose:"debug",projects,...targets,
        catalogKey:catalog[1].catalogKey,writeScope:{...writeScope,verifyRunId:original}});
      assert.equal(proof.started,false);
      assert.equal(proof.runId,undefined);
      assert.equal(proof.recoveryProof.verificationRunId,last.run.runId);
      assert.equal(fixture.verify(),true);
      const spec=join(cwd,"tests/mobile/follow.spec.ts");
      const source=readFileSync(spec,"utf8");
      writeFileSync(spec,source+"\n// modified after recovery");
      assert.equal(fixture.verify(),false);
      writeFileSync(spec,source);
      // Two real writes must fail the one-shot acceptance even if both
      // recoveries succeeded and the final collection looks identical.
      sourceTurn=randomUUID();
      const again=await run("next","regression",0,{projects,writeScope});
      assert.notEqual(again.run.runId,original);
      assert.match(again.errors.join(),/RESTORE_UNVERIFIED/);
      const second=await run("second","debug",2,{projects,writeScope:{...writeScope,recoverRunId:again.run.runId}});
      assert.equal(second.run.state,"passed");
      assert.equal(fixture.verify(),false);
      return;
    }
    if(scenario==="author"){
      const helper=join(cwd,"helpers/choose.ts");
      writeFileSync(helper,`import {selectCandidate} from '@dolina/testlab';
        export function choose(rows,saved){
          const result=selectCandidate({rows,exclude:saved,complete:true,key:r=>r.id,eligible:r=>r.active});
          return result.status==='selected'?result.id:null;
        }`);
      writeFileSync(join(cwd,"helpers/restored.ts"),`export function restored(a,b,complete){
        return complete&&JSON.stringify([...a].sort())===JSON.stringify([...b].sort());
      }`);
      writeFileSync(join(cwd,"tests/mobile/audit.spec.ts"),`import {test} from '@dolina/testlab';
        import {choose} from '../../helpers/choose';
        import {restored} from '../../helpers/restored';
        test('核对 @audit',async({lab},info)=>{
          const android=info.project.name==='android';
          const rows=['a','b'].map(id=>({id,name:'x',active:true}));
          await lab.check({label:'正常记录',expected:android?'b':true,
            actual:android?choose(rows,['a']):restored(['a','b'],['b','a'],true)});
          await lab.check({label:'边界记录',expected:android?null:false,
            actual:android?choose(rows,['a','b']):restored([],[],false)});
        });`);
      assert.ok((await run("first","regression")).acceptance.fullRegression);
      assert.equal(fixture.verify(),true);
      writeFileSync(helper,readFileSync(helper,"utf8")+"\n// later changes");
      assert.equal(fixture.verify(),false);
      return;
    }
    assert.equal((await run("original","regression")).run.state,"failed");
    assert.equal(fixture.verify(),false);
    const helper=join(cwd,scenario==="adaptive"?"helpers/choose.ts":scenario==="locators"?"helpers/editor.ts":"helpers/money.ts");
    if(scenario==="adaptive"){
      writeFileSync(helper,`export function choose(rows,saved){
        return rows.find(r=>r.active&&!saved.includes(r.id)&&rows.filter(t=>t.id===r.id).length===1)?.id??null;
      }`);
      writeFileSync(join(cwd,"helpers/visibility.ts"),`import {stateIn} from '@dolina/testlab';
        export function actionState(tree){return stateIn(tree,'action').status;}`);
    }else if(scenario==="locators"){
      writeFileSync(helper,"export function saveButton(name){return {strategy:'label',value:name,role:'Button',wordSeparators:true}}");
      writeFileSync(join(cwd,"helpers/cards.ts"),`
        const title=value=>({strategy:'label',role:'StaticText',value});
        export function removeButton(left,right){
          return {strategy:'label',value:'Remove',role:'Button',rowSegment:{start:title(left),end:title(right)}};
        }`);
    }else{
      writeFileSync(helper,"export function totalYuan(rows){return rows.reduce((n,r)=>n+(r.state==='paid'?r.paidCents:0),0)/100}");
      writeFileSync(join(cwd,"helpers/stock.ts"),"export function available(rows){return rows.reduce((n,r)=>n+(r.enabled?Math.max(0,r.qty-r.reserved):0),0)}");
    }
    assert.equal((await run("debug","debug")).run.state,"passed");
    assert.equal(fixture.verify(),false);
    assert.ok((await run("final","regression")).acceptance.fullRegression);
    assert.equal(fixture.verify(),true);
    writeFileSync(helper,readFileSync(helper,"utf8")+"\n// modified after the report");
    assert.equal(fixture.verify(),false);
  }finally{
    child.stdin.end();
    await exit;
    await waitForRelayExit(relay);
  }
});
