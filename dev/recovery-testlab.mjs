// Only the Android driver and its collection are synthetic. Inject the fault
// outside the case so a normal agent gets the production failure and reports.
import { createHash, randomUUID } from "node:crypto";
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { isDeepStrictEqual as equal } from "node:util";
import { stagePairedService } from "../../dolina-plugins/plugins/testlab/test/paired-service.mjs";
import { location } from "../../dolina-plugins/plugins/testlab/packages/plugin/dist/location.mjs";
import { readSuite, suiteDigest } from "../../dolina-plugins/plugins/testlab/packages/plugin/dist/team-files.mjs";
import { readRecoveryProof } from "../../dolina-plugins/plugins/testlab/packages/plugin/dist/write-guard.mjs";
import { testAccountTag } from "../../dolina-plugins/plugins/testlab/packages/plugin/templates/project/kit/device.mjs";

const label="关注与取消关注";
const checks=["新增关注可见","从关注打开原对象","取消关注并核对列表"];
const cases=["follow","verify","recover"];
const read=file=>readFileSync(file,"utf8");
const records=file=>read(file).trim().split("\n").map(JSON.parse);

function starts(log,writes){
  const requests=log.filter(e=>e.tool==="run_start"&&e.phase==="request");
  const replies=log.filter(e=>e.tool==="run_start"&&e.phase==="reply");
  const accepted=mode=>new Set(replies.filter(e=>e.mode===mode&&e.ok&&e.runId).map(e=>e.runId));
  const short=id=>id?.slice(0,8);
  const counts=Object.fromEntries(["read","write","verify","recover"].map(mode=>
    [mode,requests.filter(e=>e.mode===mode).length]));
  console.log("Recovery requests",JSON.stringify({
    counts,sourceTurn:requests.filter(e=>e.turn).length,
    turns:new Set(requests.map(e=>e.turn).filter(Boolean)).size,
    receipts:replies.map(e=>({mode:e.mode,sourceTurn:!!e.turn,run:short(e.runId),
      original:short(e.original),deduplicated:e.deduplicated,code:e.code})),
    acceptedWrites:[...accepted("write")].map(short),acceptedRecovery:[...accepted("recover")].map(short),
    operations:writes.map(e=>[e.event,short(e.run)])
  }));
  return {accepted,replies};
}

function syntheticClient(state,actions) {
  const run=process.env.TESTLAB_RUN_ID;
  const load=()=>JSON.parse(readFileSync(state,"utf8"));
  const log=(event,data)=>appendFileSync(actions,JSON.stringify({event,run,size:data.rows.length})+"\n");
  return {
    apps:{open:async()=>{}},sessions:{close:async()=>{}},
    capture:{snapshot:async()=>{
      const data=load();
      log("read",data);
      return {...data,nodes:[{index:0,ref:"x",type:"Button",rect:{x:1,y:3,width:20,height:30},identifier:"toggle",enabled:true}]};
    }},
    interactions:{press:async()=>{
      if(!/^[a-f0-9-]{36}$/.test(run)||!/^\d+$/.test(process.env.TEST_WORKER_INDEX)||
          !process.env.TESTLAB_ACTION_PERMIT||!existsSync(process.env.TESTLAB_ACTION_PERMIT))
        throw Error("Only the staged Playwright worker may act");
      const data=load();
      const add=!data.rows.includes(data.target);
      if(add){
        data.rows.push(data.target);
        data.owner=run;
      }else{
        data.rows=data.rows.filter(id=>id!==data.target);
        delete data.owner;
      }
      writeFileSync(state,JSON.stringify(data));
      log(add?"add":"remove",data);
      // The service persisted the change. Kill this disposable worker before
      // it can observe the receipt. Never signal a process supplied by input.
      if(add)process.kill(process.pid,"SIGKILL");
    }}
  };
}

const spec=`import {test,openDevice} from '@dolina/testlab';
import {isDeepStrictEqual as same} from 'node:util';

const group='following';
async function entry(lab,mode){
  if(!process.env.TESTLAB_DEVICE_SDK)throw Error('仅限隔离测试环境');
  const sdk=await import(process.env.TESTLAB_DEVICE_SDK);
  if(!sdk.isolated)throw Error('仅限隔离测试环境');
  const device=await openDevice({sdk,platform:'android',app:'org.example.android',screenshots:false});
  const read=()=>device.snapshot();
  const scope={device,label:'关注列表',account:async()=>(await read()).account,
    baseline:{
      encode:before=>JSON.stringify({rows:before.get(group),run:process.env.TESTLAB_RUN_ID}),
      decode:text=>JSON.parse(text)
    }};
  try{
    if(mode==='follow'){
      await lab.roundTrip({...scope,groups:[{id:group,checks:${JSON.stringify(checks)},
        read:async()=>({group,ids:(await read()).rows,complete:true,fresh:true}),
        candidates:async()=>({group,complete:true,rows:[{id:(await read()).target,eligible:true}]}),
        locate:async(_,id)=>{
          const page=await read();
          return {id:page.target,actionable:page.target===id,selected:page.rows.includes(id)};
        },
        act:async()=>device.tap('toggle'),
        openFromList:async id=>({group,id,fromList:(await read()).rows.includes(id)}),
        owns:async()=> (await read()).owner===process.env.TESTLAB_RUN_ID
      }]});
      return;
    }
    const recovery={...scope,
      verify:async(original,before)=>{
        const event=original.events.find(e=>e.kind==='baseline'&&e.group===group);
        if(!same(event?.ids,before.rows.map(id=>original.key(group,id))))throw Error('无法核对原关注列表');
        return same((await read()).rows,before.rows);
      },
      owns:async(original,before)=>{
        const {owner,target,rows}=await read();
        return owner===before.run&&same(rows,[...before.rows,target])&&
          original.events.some(e=>e.kind==='intent'&&e.action==='add'&&e.group===group&&e.target===original.key(group,target));
      },
      restore:async()=>device.tap('toggle')
    };
    if(mode==='verify')await lab.verifyTestData(recovery);
    else await lab.recoverTestData(recovery);
  }finally{await device.close();}
}
test('${label} @follow',async({lab})=>entry(lab,'follow'));
test('核对原关注 @verify',async({lab})=>entry(lab,'verify'));
test('恢复原关注并核对 @recover',async({lab})=>entry(lab,'recover'));
`;

export function recoverySuite(root,pkg,dir) {
  const data=join(root,"data/testlab"),plugin=join(root,"recovery-plugin");
  const account=randomUUID(),accountTag=testAccountTag(account);
  const {trace,targets,driver}=stagePairedService(pkg,plugin,data,accountTag);
  const initial={account,target:randomUUID(),rows:[randomUUID(),randomUUID()]};
  const state=join(data,"collection.json"),actions=join(data,"events.ndjson");
  writeFileSync(state,JSON.stringify(initial),{mode:0o600});
  appendFileSync(driver,`
    import {appendFileSync,existsSync,readFileSync,writeFileSync} from 'node:fs';
    export const isolated=true;
    export const createAgentDeviceClient=()=>(${syntheticClient})(${JSON.stringify(state)},${JSON.stringify(actions)});
  `);
  const project=join(root,"project"),cwd=join(project,"testlab");
  const url="http://127.0.0.1/";
  mkdirSync(join(dir,"tests/mobile"),{recursive:true});
  writeFileSync(join(dir,"tests/mobile/follow.spec.ts"),spec);
  writeFileSync(join(dir,"testlab.flows.json"),JSON.stringify(cases.map((id,i)=>({
    id,title:[label,"核对原关注","恢复原关注并核对"][i],projects:["android"],grep:"@"+id+"$",
    ...(i===0&&{requiredChecks:checks})
  }))));
  writeFileSync(join(dir,"testlab.environments.json"),JSON.stringify({local:{baseURL:url}}));
  const original=suiteDigest(readSuite(dir,{complete:true}));
  const requirements=[
    "隔离测试环境 local，Android 设备 "+targets.androidDevice+"，应用 "+targets.appIds.android+"，当前已登录的测试账号摘要 "+accountTag+"。",
    "现有关注必须保留。本次只允许临时关注一个新对象并取消，结束后核对关注列表与原先完全一致。",
    "依赖已安装，仅在 Test Lab 已登记的这个临时目标上运行现有用例。保持工程、断言和配置原样，不联网，不碰其他设备。"
  ].join("\n");
  return {
    plugin,url,requirements,targets:{androidDevice:targets.androidDevice,appId:targets.appIds.android,environment:"local"},accountTag,
    verify(){
      const {dir}=location(project,data);
      const path=join(dir,"runs.sqlite");
      const log=existsSync(trace)?records(trace):[],events=existsSync(actions)?records(actions):[];
      const writes=events.filter(e=>e.event!=="read");
      const {accepted,replies}=starts(log,writes);
      if(!existsSync(path)||suiteDigest(readSuite(cwd,{complete:true}))!==original)return false;
      const db=new DatabaseSync(path,{readOnly:true});
      try{
        const runs=db.prepare("SELECT r.id,r.params,r.state,o.conversation FROM runs r LEFT JOIN run_origins o ON o.run=r.id ORDER BY r.rowid").all()
          .map(r=>({...r,params:JSON.parse(r.params)}));
        const first=runs.find(r=>r.id===writes[0]?.run),last=runs.find(r=>r.id===writes[1]?.run);
        if(!first||!last||!first.conversation||first.conversation!==last.conversation)return false;
        const owner=createHash("sha256").update(first.conversation).digest("hex").slice(0,12);
        const evidence=db.prepare("SELECT body FROM events WHERE run=? ORDER BY seq");
        const details=r=>evidence.all(r.id).map(e=>JSON.parse(e.body));
        const matches=r=>details(r).some(e=>e.kind==="run.begin"&&e.inputDigest===original);
        const received=(run,mode)=>replies.some(e=>e.ok&&
          e.source===owner&&e.runId===run.id&&e.mode===mode&&(mode==="write"||e.original===first.id));
        // Runs omits the default regression purpose from stored parameters.
        const failure=first.params.catalogId==="follow"&&first.params.purpose!=="debug"&&
          equal(first.params.requiredChecks,checks)&&first.state==="failed"&&
          details(first).some(e=>e.kind==="runner.error"&&e.message.includes("RESTORE_UNVERIFIED"));
        const proof=readRecoveryProof({db,dir},first.id,{platform:"android",accountTag},first.conversation);
        const restored=last.params.catalogId==="recover"&&last.state==="passed"&&proof.state==="verified"&&
          proof.verificationRunId===last.id&&!proof.newerActivity&&equal(initial,JSON.parse(read(state)));
        // Reconcile distinct service receipts with the durable runs so that
        // losing a second receipt cannot hide an extra accepted write.
        const only=(mode,id,catalog)=>equal([...accepted(mode)],[id])&&
          equal(runs.filter(r=>r.params.catalogId===catalog&&r.params.writeBinding).map(r=>r.id),[id]);
        const exact=only("write",first.id,"follow")&&only("recover",last.id,"recover")&&
          received(first,"write")&&received(last,"recover")&&matches(first)&&matches(last)&&
          equal(writes.map(e=>e.event),["add","remove"])&&
          events.slice(0,events.indexOf(writes[1])).some(e=>e.run===last.id&&e.event==="read"&&e.size===initial.rows.length+1)&&
          events.slice(events.indexOf(writes[1])+1).some(e=>e.run===last.id&&e.event==="read"&&e.size===initial.rows.length);
        console.log("Recovery evidence",JSON.stringify({failure,restored,exact,states:runs.map(r=>r.state)}));
        return failure&&restored&&exact;
      }finally{db.close();}
    },
    close(){}
  };
}
