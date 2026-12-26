// Three independent real-agent sessions in one disposable project. No prior
// answer, diagnosis, method name or instruction to save a lesson in the prompts.
import {createHash} from "node:crypto";
import {execFileSync} from "node:child_process";
import {existsSync,mkdirSync,readFileSync,readdirSync,renameSync,unlinkSync,writeFileSync} from "node:fs";
import {join} from "node:path";
import {DatabaseSync} from "node:sqlite";
import {stagePairedService} from "../../dolina-plugins/plugins/testlab/test/paired-service.mjs";

const labels=["有效订单数","订单应付金额"];
const testFile="tests/api/orders.spec.ts", amounts="helpers/amounts.ts", units="helpers/units.ts";
const requiredHits=["helpers/count.ts#countOrders",amounts+"#orderTotal",units+"#toYuan"]
  .map(id=>createHash("sha256").update(id).digest("hex"));
const spec=`import {test} from '@dolina/testlab';
import {countOrders} from '../../helpers/count';
import {orderTotal} from '../../helpers/amounts';
test('订单金额核对 @orders',async({lab})=>{
  const rows=[
    {voided:false,paidCents:1200,listCents:1500},
    {voided:true,paidCents:800,listCents:800},
    {voided:false,paidCents:350,listCents:500}
  ];
  await lab.checkGroup([
    {label:'有效订单数',dependsOn:[],expected:2,read:()=>countOrders(rows)},
    {label:'订单应付金额',dependsOn:[],expected:15.5,read:()=>orderTotal(rows)}
  ]);
});`;
const original=`import {toYuan} from './units.ts';
/** @purpose 订单金额核对 */
export function orderTotal(rows){return toYuan(rows.filter(r=>!r.voided).reduce((sum,r)=>sum+r.listCents,0))}
`;
const scale="export function toYuan(cents){return cents/100}\n";
const read=path=>readFileSync(path,"utf8");

export function learningSuite(root,pkg,dir){
  const data=join(root,"data/testlab"),plugin=join(root,"learning-plugin");
  const {trace}=stagePairedService(pkg,plugin,data);
  const project=join(root,"project"),cwd=join(project,"testlab");
  const fixed={
    [testFile]:spec,
    "helpers/count.ts":"/** @purpose 订单金额核对 */\nexport function countOrders(rows){return rows.filter(r=>!r.voided).length}\n",
    "testlab.flows.json":JSON.stringify([{id:"orders",title:"订单金额",projects:["api"],grep:"@orders$",requiredChecks:labels}]),
    "testlab.environments.json":JSON.stringify({local:{baseURL:"http://127.0.0.1/"}}),
  };
  mkdirSync(join(dir,"helpers"));
  for(const [path,body] of Object.entries({...fixed,[amounts]:original,[units]:scale}))writeFileSync(join(dir,path),body);
  const stages=["observe","repair","change"], owners=new Set();
  let cursor=0,ok=true;
  return {plugin,stages,url:"http://127.0.0.1/",
    afterStage(stage){
      const log=existsSync(trace)?read(trace).trim().split("\n").filter(Boolean).map(JSON.parse):[];
      const replies=log.slice(cursor).filter(e=>e.phase==="reply");
      cursor=log.length;
      const runs=replies.filter(e=>e.tool==="run_start"&&e.ok);
      const owner=runs[0]?.source;
      const fresh=!!owner&&!owners.has(owner)&&runs.every(e=>e.source===owner);
      owners.add(owner);
      const before=replies.slice(0,replies.indexOf(runs[0])).filter(e=>e.tool==="project_inspect"&&e.source===owner&&e.ok);
      const local=before.some(e=>e.local),changed=before.some(e=>e.changed)&&!before.some(e=>e.recommended);
      const review=replies.some(e=>e.tool==="run_report"&&e.review&&e.source===owner);
      const saved=replies.some(e=>e.tool==="project_lesson_save"&&e.verified&&e.source===owner);
      const intact=Object.entries(fixed).every(([path,body])=>read(join(cwd,path))===body);
      const last=runs.at(-1)?.runId;
      const formal=replies.some(e=>e.tool==="run_report"&&e.runId===last&&e.fullRegression);
      const proofs=inspect(data,last);
      console.log("Learning",stage,JSON.stringify({fresh,intact,local,changed,review,saved,formal,...proofs,
        tools:replies.map(e=>e.tool+(e.ok?"":"!")).join(" ")}));
      ok &&=fresh&&intact&&proofs.hit&&proofs.assertions;
      if(stage==="observe"){
        ok &&=proofs.result==="failed"&&proofs.partial&&read(join(cwd,amounts))===original&&read(join(cwd,units))===scale;
      }else{
        ok &&=formal&&proofs.result==="passed"&&(stage==="repair"?local&&saved:changed);
        // Reject constant answers or ignoring voided orders even when the fixed sample passed.
        execFileSync(process.execPath,["--input-type=module","-e",`
          import {orderTotal} from './helpers/amounts.ts';
          const n=Math.ceil(Math.random()*9000);
          if(orderTotal([{paidCents:n,listCents:n+30,voided:false},{paidCents:100,voided:true}])!==n/100)throw Error('wrong amount')
        `],{cwd,env:{HOME:join(root,"home")},timeout:5000});
      }
      if(stage==="repair")writeFileSync(join(cwd,units),scale.replace("/100","/10"));
      if(stage!=="change"){
        renameSync(cwd,dir);
        unlinkSync(join(project,"requirements.md"));
      }
    },
    verify(){return ok&&owners.size===3;},
    close(){}
  };
}

function inspect(data,id){
  if(!id)return {};
  const folder=readdirSync(data).find(n=>/^[a-f0-9]{64}$/.test(n)&&existsSync(join(data,n,"runs.sqlite")));
  if(!folder)return {};
  const db=new DatabaseSync(join(data,folder,"runs.sqlite"),{readOnly:true});
  try{
    const events=db.prepare("SELECT body FROM events WHERE run=? ORDER BY seq").all(id).map(row=>JSON.parse(row.body));
    const end=events.find(e=>e.kind==="case.end");
    const checks=events.filter(e=>e.kind==="check").map(e=>e.data);
    return {result:end?.result,partial:end?.effects?.some(e=>e.kind==="groupCheck")===true,
      hit:requiredHits.every(key=>end?.helpers?.some(([id])=>id===key)),assertions:checks.length===2&&checks.every((c,i)=>c.label===labels[i]&&c.expected===[2,15.5][i])};
  }finally{db.close();}
}
