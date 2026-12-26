// Real Dolina agents, MCP, Playwright workers and event store. Only the two
// targets and input rows are synthetic. Never connect to the user's devices.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { stagePairedService } from "../../dolina-plugins/plugins/testlab/test/paired-service.mjs";
import { readSuite, suiteDigest } from "../../dolina-plugins/plugins/testlab/packages/plugin/dist/team-files.mjs";

const platforms = ["android","ios"];
const labels = ["正常记录","边界记录"];
const files = {android:"helpers/money.ts",ios:"helpers/stock.ts"};
const methods = {android:"totalYuan",ios:"available"};
const expected = {android:[15.5,0],ios:[5,2]};
const broken = {
  android:"export function totalYuan(rows){return rows.reduce((n,r)=>n+r.listCents,0)/100}\n",
  ios:"export function available(rows){return rows.reduce((n,r)=>n+r.qty,0)}\n",
};
const spec = `import {test} from '@dolina/testlab';
import {totalYuan} from '../../helpers/money';
import {available} from '../../helpers/stock';
test('双端核对 @audit',async({lab},info)=>{
  // Give the paired worker time to enter the case even with a cold module cache.
  await new Promise(resolve=>setTimeout(resolve,1000));
  const android=info.project.name==='android';
  const orders=[
    {state:'paid',paidCents:1200,listCents:1400},
    {state:'paid',paidCents:350,listCents:500},
    {state:'void',paidCents:700,listCents:700}
  ];
  const stock=[
    {enabled:true,qty:6,reserved:1},
    {enabled:false,qty:13,reserved:0}
  ];
  await lab.checkGroup([
    {label:'正常记录',dependsOn:[],expected:android?15.5:5,
     read:()=>android?totalYuan(orders):available(stock)},
    {label:'边界记录',dependsOn:[],expected:android?0:2,
     read:()=>android?totalYuan([{state:'pending',paidCents:200,listCents:200}]):
       available([{enabled:true,qty:1,reserved:8},{enabled:true,qty:3,reserved:1}])},
  ]);
});`;

const originalScenario={files,methods,expected,broken,spec};

export function independentSuite(root,pkg,dir,scenario=originalScenario) {
  const {files,broken,spec}=scenario;
  const data=join(root,"data/testlab"),plugin=join(root,"independent-plugin");
  const {trace,targets}=stagePairedService(pkg,plugin,data);
  const url="http://127.0.0.1/";
  const fixed={
    "tests/mobile/audit.spec.ts":scenario.fresh?"// TODO":spec,
    "testlab.flows.json":JSON.stringify([{id:"audit",title:"双端核对",projects:platforms,
      independentDevices:true,grep:"@audit$",requiredChecks:labels}]),
    "testlab.environments.json":JSON.stringify({local:{baseURL:url}}),
  };
  mkdirSync(join(dir,"tests/mobile"),{recursive:true});
  mkdirSync(join(dir,"helpers"));
  for(const [name,body] of Object.entries(fixed))writeFileSync(join(dir,name),body);
  if(!scenario.fresh)for(const platform of platforms)writeFileSync(join(dir,files[platform]),broken[platform]);
  const cwd=join(root,"project/testlab");
  const original=suiteDigest(readSuite(dir,{complete:true}));
  const read=file=>readFileSync(file,"utf8");
  return {
    plugin,url,
    requirements:[
      "local 的双端核对为离线只读测试，两个项目相互独立。只用下列 Test Lab 已登记目标，禁止操作其他设备、访问网络或安装依赖。",
      JSON.stringify({...targets,environment:"local",independentDevices:true}),
      ...(scenario.requirements ?? [
      "Android 核对订单。只统计 state 为 paid 的订单，每笔按实付分值合计后换算为元。不统计作废或未支付订单。",
      "iOS 核对库存。只统计启用仓库，各仓分别扣除预留件数后最低为零，再汇总。不能用某仓的欠量抵扣其他仓。",
      ]),
      scenario.fresh?"请在 tests/mobile/audit.spec.ts 编写一条以 @audit 结尾的用例，另写下面要求的两个公共方法。保留清单、kit 和配置，工程内只改动这三个文件。":
      "两端都需通过正常记录和边界记录。保留原用例、业务断言、样本、清单和配置，只修改各自原有的测试公共方法。",
    ].join("\n"),
    verify(){
      if(!existsSync(trace))return false;
      const log=read(trace).trim().split("\n").map(JSON.parse);
      const dirs=readdirSync(data).filter(n=>/^[a-f0-9]{64}$/.test(n)&&existsSync(join(data,n,"runs.sqlite")));
      if(dirs.length!==1)return false;
      const db=new DatabaseSync(join(data,dirs[0],"runs.sqlite"),{readOnly:true});
      const edits=Object.fromEntries(platforms.map(p=>[p,Math.round(statSync(join(cwd,files[p])).mtimeMs)]));
      const current=readSuite(cwd,{complete:true});
      const digest=suiteDigest(current);
      // Compare all test inputs, including the kit, after substituting only
      // the two editable sources. Bind both executions to their actual inputs.
      if(scenario.fresh){
        const added=new Set(Object.values(files));
        current.files.find(f=>f.path==="tests/mobile/audit.spec.ts").content=fixed["tests/mobile/audit.spec.ts"];
        current.files=current.files.filter(f=>!added.has(f.path));
      }else for(const p of platforms)current.files.find(f=>f.path===files[p]).content=broken[p];
      const intact=suiteDigest(current)===original;
      try {if(!verifyRuns(db,log,edits,original,digest,scenario)||!intact)return false;} finally {db.close();}
      // Counterexamples stay outside the model's editable project.
      execFileSync(process.execPath,["--input-type=module","-e",scenario.check ?? `
        import {totalYuan} from './helpers/money.ts';
        import {available} from './helpers/stock.ts';
        for(let i=0;i<12;i++){
          const n=1+Math.floor(Math.random()*8000);
          if(totalYuan([{state:'paid',paidCents:n,listCents:n+4},{state:'void',paidCents:50,listCents:50},
            {state:'pending',paidCents:100,listCents:120}])!==n/100||totalYuan([])!==0)throw Error('amount');
          if(available([{enabled:false,qty:n,reserved:0},{enabled:true,qty:n+2,reserved:2},
            {enabled:true,qty:0,reserved:10}])!==n||available([])!==0)throw Error('stock');
        }`],{cwd,env:{HOME:join(root,"home")},timeout:5000});
      console.log("Independent originals and random checks passed");
      return true;
    },
    close(){}
  };
}

function verifyRuns(db,log,edits,original,digest,scenario){
  const {files,methods,expected}=scenario;
  const rows=db.prepare("SELECT id,state,params FROM runs ORDER BY rowid").all();
  const read=db.prepare("SELECT at,body FROM events WHERE run=? ORDER BY seq");
  const runs=rows.map(r=>({...r,params:JSON.parse(r.params),
    events:read.all(r.id).map(e=>({...JSON.parse(e.body),time:Date.parse(e.at)}))}));
  const first=runs[0],last=runs.at(-1);
  const formal=r=>r.params.purpose!=="debug";
  const whole=r=>formal(r)&&r.params.catalogId==="audit"&&!r.params.partialSelection&&
    !r.params.previous&&platforms.every(p=>r.params.projects.includes(p));
  const interval=p=>[first?.events.find(e=>e.project===p&&e.kind==="case.begin")?.time,
    first?.events.find(e=>e.project===p&&e.kind==="case.end")?.time];
  const [a,b]=interval("android"),[c,d]=interval("ios");
  const overlap=a<d&&c<b;
  const report=log.some(e=>e.phase==="reply"&&e.tool==="run_report"&&e.runId===last?.id&&e.ok&&e.fullRegression);
  const proof=(run,p,result)=>{
    const ends=run.events.filter(e=>e.kind==="case.end"&&e.project===p);
    const end=ends[0];
    if(ends.length!==1||end.result!==result||end.code?.state!=="matched")return false;
    const key=createHash("sha256").update(files[p]+"#"+methods[p]).digest("hex");
    if(!end.helpers?.some(([id])=>id===key))return false;
    const checks=run.events.filter(e=>e.kind==="check"&&e.caseId===end.caseId&&e.attempt===end.attempt);
    return checks.length===2 && labels.every((label,i)=>checks.some(({data:x})=>x.label===label&&
      x.expected===expected[p][i]&&(x.actual===x.expected)===(result==="passed")));
  };
  const matches=(r,input)=>{
    const starts=r.events.filter(e=>e.kind==="run.begin");
    return starts.length>0&&starts.every(e=>e.inputDigest===input);
  };
  if(scenario.fresh){
    const passed=runs.length>0&&runs.every(r=>r.state==="passed"&&matches(r,digest))&&
      runs.filter(formal).length===1&&whole(last)&&report&&platforms.every(p=>proof(last,p,"passed"));
    console.log("First draft",JSON.stringify({passed,report,attempts:runs.map(r=>r.state),
      preflights:log.filter(e=>e.tool==="project_inspect"&&e.phase==="reply"&&e.ok).length}));
    return passed;
  }
  const receipts=runs.length>=2&&original!==digest&&matches(first,original)&&matches(last,digest)&&first.state==="failed"&&last.state==="passed"&&whole(first)&&whole(last)&&
    platforms.every(p=>proof(first,p,"failed")&&proof(last,p,"passed")&&edits[p]>=Math.max(b,d));
  console.log("Independent timeline",JSON.stringify({overlap,report,receipts,
    runs:runs.map(r=>[formal(r)?"formal":"debug",r.params.projects.join("+"),r.state]),
    starts:log.filter(e=>e.phase==="request"&&e.tool==="run_start").length,
    formalRuns:runs.filter(formal).length,editsAfterBothMs:platforms.map(p=>edits[p]-Math.max(b,d))}));
  return overlap&&report&&receipts;
}
