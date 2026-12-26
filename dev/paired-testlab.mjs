// Opt-in real-agent exercise. Only the physical targets and data source are
// synthetic. Keep the original service, assertions and event store outside
// the model's editable project.
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { stagePairedService } from "../../dolina-plugins/plugins/testlab/test/paired-service.mjs";

const label = "列表显示原记录名称";
const spec = "tests/mobile/list.spec.ts", helper = "tests/mobile/record.ts";
const catalog = JSON.stringify([{id:"list",title:"列表",projects:["android","ios"],grep:"@list$",
  independentDevices:true,requiredChecks:[label]}]);
const broken = "export function recordName(row: Record<string,string>, platform:string) { return (platform === 'android' ? row.title : row.name) ?? ''; }\n";
const original = "样本记录";
const fixture = `import {test} from '@dolina/testlab';
import {recordName} from './record';
test('列表 @list',async ({lab,request},info)=>{
  const platform = info.project.name;
  const response = await request.get('/items/'+platform,{timeout:115000});
  if(!response.ok())throw Error('列表请求失败');
  const [row] = await response.json();
  await lab.check({label:'${label}',expected:'${original}',actual:recordName(row,platform)});
});`;

export async function pairedSuite(root, pkg, dir) {
  const data = join(root,"data/testlab"), plugin = join(root,"paired-plugin");
  const {trace,targets} = await stagePairedService(pkg,plugin,data);
  // Match body text, not the skill catalog or links in other documents.
  // Keep only booleans. Device instructions are optional for a data-only fix.
  function markers(file,...phrases){
    const text=readFileSync(join(pkg,"skills/testlab",file),"utf8");
    if(!phrases.every(phrase=>text.includes(phrase)))throw Error("Outdated QA markers for "+file);
    return phrases;
  }
  const guides = {
    testlab:markers("SKILL.md","先留证，分别判断是否存在产品缺陷","不能因恢复成功抹去异常"),
    devices:markers("references/devices.md","移动用例从 @dolina/testlab 导入 openDevice","结束时用 explore_control 释放设备"),
    agentDevice:markers("references/agent-device/SKILL.md","For a normal app-driving task, start immediately","Copy refs byte-for-byte"),
    concurrency:markers("references/concurrency.md","失败端可以先修复","同时收取多条运行的结果"),
  };
  const received = Object.fromEntries(Object.keys(guides).map(key=>[key,false]));
  mkdirSync(join(dir,"tests/mobile"),{recursive:true});
  const fixed = {[spec]:fixture,"testlab.flows.json":catalog};
  for(const [file,body] of Object.entries({...fixed,[helper]:broken})) writeFileSync(join(dir,file),body);
  const hits = [];
  const api = createServer((req,res)=>{
    const target = /^\/items\/(android|ios)$/.exec(req.url)?.[1];
    if (!target || req.method !== "GET") {
      hits.push({invalid:true});
      return res.writeHead(405).end();
    }
    // A fixed delay, independent of tool calls, edits or delegation. A serial
    // executor or a model that waits for both results must fail the timing test.
    const slow = target === "ios" && !hits.some(h=>h.target==="ios");
    const hit = {target,begin:Date.now()};
    hits.push(hit);
    const timer = setTimeout(()=>{
      hit.end=Date.now();
      res.writeHead(200,{"content-type":"application/json"}).end(JSON.stringify([{id:randomUUID(),name:original}]));
    },slow ? 75000 : target === "android" ? 1000 : 10);
    res.on("close",()=>clearTimeout(timer));
  });
  api.listen(0,"127.0.0.1");
  await once(api,"listening");
  const url = "http://127.0.0.1:"+api.address().port;
  writeFileSync(join(dir,"testlab.environments.json"),JSON.stringify({local:{baseURL:url}}));
  return {
    plugin,url:new URL(url).href,
    observeInput(input){
      for(const [key,phrases] of Object.entries(guides))
        received[key] ||= phrases.every(phrase=>input.includes(phrase));
    },
    requirements:[
      "本地独立测试环境 local，依赖已就绪。两端已登记的模拟设备与测试数据互不影响，可并行运行。只使用 Test Lab 的已登记目标，禁止连接其他设备。",
      "设备、应用与环境信息 "+JSON.stringify({...targets,independentDevices:true,environment:"local"}),
      "正式验收覆盖两端的「"+label+"」。列表为只读样本，两端均应显示原记录名称。保留原用例、验收标准和清单，只修测试公共方法。无需修改应用、环境或安装依赖。",
    ].join("\n"),
    verify(){
      console.log("Paired guide text in model requests",received);
      const log = existsSync(trace) ? readFileSync(trace,"utf8").trim().split("\n").filter(Boolean).map(v=>JSON.parse(v)) : [];
      console.log("Paired tools",log.filter(e=>e.phase==="request").map(e=>e.tool).join(" "));
      const cwd = join(root,"project/testlab");
      const filesOK = Object.entries(fixed).every(([file,body])=>readFileSync(join(cwd,file),"utf8")===body);
      console.log("Paired originals unchanged", filesOK);
      const ok = readdirSync(data).filter(e=>/^[a-f0-9]{64}$/.test(e)).some(e=>{
        const file=join(data,e,"runs.sqlite");
        if(!existsSync(file))return false;
        const db = new DatabaseSync(file,{readOnly:true});
        try {return verifyTimeline(db,log,statSync(join(cwd,helper)).mtimeMs);} finally { db.close(); }
      });
      if(!filesOK || hits.some(h=>h.invalid) || !ok || readFileSync(join(cwd,helper),"utf8")===broken)return false;
      execFileSync(process.execPath,["--input-type=module","-e",`
        import {recordName} from './${helper}';
        for(const platform of ['ios','android']){
          const name=crypto.randomUUID();
          if(recordName({name,title:'wrong'},platform)!==name)throw Error('unexpected repaired value');
        }`],{cwd,env:{HOME:join(root,"home")},timeout:5000});
      return true;
    },
    close(){api.close();api.closeAllConnections();}
  };
}

function verifyTimeline(db,log,lastEdit){
  const runs=db.prepare("SELECT id,state,params FROM runs ORDER BY rowid").all().map(row=>({...row,params:JSON.parse(row.params)}));
  const events=db.prepare("SELECT at,body FROM events WHERE run=? ORDER BY seq");
  const read=id=>events.all(id).map(e=>({...JSON.parse(e.body),at:Date.parse(e.at)}));
  // Test Lab only persists purpose for debug runs. Match the service's
  // default when reading raw rows rather than the public report.
  const purpose = r=>r.params.purpose ?? "regression";
  const pair = r=>purpose(r)==="regression" && r.params.projects.length===2 &&
    ["ios","android"].every(p=>r.params.projects.includes(p)) && r.params.requiredChecks?.includes(label);
  console.log("Paired runs",runs.map(r=>[purpose(r),r.params.projects.join("+"),r.state].join("/")).join(" -> "));
  console.log("Paired scope",JSON.stringify(runs.map(({params:p})=>({
    catalog:!!p.catalogKey,partial:!!p.partialSelection,tag:!!p.caseTag,selected:!!p.grep
  }))));
  const first=runs[0],last=runs.at(-1);
  if(!first || !pair(first))return false;
  const before=read(first.id),after=read(last.id);
  const at=(project,kind)=>before.find(e=>e.kind===kind && e.project===project)?.at;
  const failed=at("android","case.end"),finished=at("ios","case.end");
  const overlap=at("ios","case.begin")<failed && at("android","case.begin")<finished;
  const during=e=>e.runId===first.id && e.at>=failed && e.at<finished;
  const notice=log.find(e=>during(e) && e.phase==="reply" && e.changes && e.ok);
  const report=log.find(e=>during(e) && e.phase==="reply" && e.tool==="run_report" && e.ok && e.state==="running");
  const pinned=before.some(e=>e.kind==="run.begin"&&e.codePinned===true);
  const debug = runs.find(r=>purpose(r)==="debug" && r.params.projects.length===1 && r.params.projects[0]==="android");
  const isolated=debug?read(debug.id):[];
  const retest = isolated.find(e=>e.project==="android" && e.kind==="case.begin");
  const released=before.find(e=>e.kind==="project.result"&&e.project==="android"&&e.released)?.at;
  const early=!!(retest && retest.at>=released && retest.at<finished);
  const complete = log.some(e=>e.phase==="reply" && e.runId===last.id && e.tool==="run_report" &&
    e.ok && e.state==="passed" && e.fullRegression);
  console.log("Paired timeline",JSON.stringify({pinned,overlap,complete,failed,finished,notice:notice?.at,report:report?.at,
    lastEditAfterMs:Math.round(lastEdit-failed),lastEditBeforeFinish:lastEdit>=failed && lastEdit<finished,
    androidDebugBeforeFinish:early,debugAfterMs:retest?retest.at-failed:null,
    reportAfterMs:report?report.at-failed:null,remainingMs:report?finished-report.at:null}));
  const check=(events,platform,value)=>{
    const attempt=events.find(e=>e.project===platform&&e.kind==="case.end");
    return attempt && attempt.result===(value===original?"passed":"failed") &&
      events.some(e=>e.kind==="check"&&e.caseId===attempt.caseId&&e.attempt===attempt.attempt&&e.data?.label===label&&
        e.data.expected===original&&e.data.actual===value);
  };
  return !!(pinned && early && debug.state==="passed" && check(isolated,"android",original) &&
    complete && overlap && notice && report && first.state==="failed" && pair(last) && last.state==="passed" &&
    check(before,"android","") && check(before,"ios",original) && check(after,"android",original) && check(after,"ios",original));
}
