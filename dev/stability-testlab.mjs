// Only the Android device, process samples and account collections are
// synthetic. The worker, guard and batch checks come from the staged service.
import { createHash, randomUUID } from "node:crypto";
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { stageAdb } from "../../dolina-plugins/plugins/testlab/test/adb-stub.mjs";
import { isDeepStrictEqual as equal } from "node:util";
import { stagePairedService } from "../../dolina-plugins/plugins/testlab/test/paired-service.mjs";

const require=createRequire(import.meta.url);
const read=path=>readFileSync(path,"utf8");
const rows=path=>existsSync(path)?read(path).split("\n").filter(Boolean).map(JSON.parse):[];
const digest=value=>createHash("sha256").update(value).digest("hex").slice(0,12);
const groups=["文章","专题","作者","频道"].map((id,i)=>({
  id:"group-"+i,checks:["新增关注可见","从关注打开原对象","取消关注并核对列表"].map(action=>id+" · "+action)
}));
const flow={id:"follow",title:"关注与取消关注",projects:["android"],grep:"@follow$",
  requiredChecks:groups.flatMap(g=>g.checks)};
const sequence=[0,1,2,0,2];

// Serialized into the temporary managed SDK. Every snapshot rereads the
// backing collection. "Open" acts on a row only present after the add.
function syntheticClient(paths,actions,login) {
  const run=process.env.TESTLAB_RUN_ID;
  let profile=Number(login?readFileSync(login.active,"utf8"):process.env.TESTLAB_QA_ACCOUNT);
  let path=paths[profile];
  if(!path||!run||!/^\d+$/.test(process.env.TEST_WORKER_INDEX)||!process.env.TESTLAB_ACTION_PERMIT)
    throw Error("Only a staged Playwright worker may use this driver");
  const load=()=>JSON.parse(readFileSync(path,"utf8"));
  let detail;
  const log=(event,state,group,target)=>appendFileSync(actions,JSON.stringify({
    run,profile,event,group,target,items:state.items.map(item=>item.ids)
  })+"\n",{mode:0o600});
  const controls=state=>state.items.flatMap((item,group)=>item.candidates.flatMap(target=>
    (item.ids.includes(target)?["toggle","open"]:["toggle"]).map(kind=>({
      group,target,kind,identifier:kind+"-"+target
    }))));
  return {
    switchLogin:async({user,code})=>{
      const index=login.entries.findIndex(e=>e.user===user&&e.code===code);
      if(index<0||index===profile||!existsSync(process.env.TESTLAB_ACTION_PERMIT))throw Error("Invalid test login");
      appendFileSync(login.log,JSON.stringify({run,from:profile,to:index})+"\n",{mode:0o600});
      writeFileSync(login.active,String(index));
      profile=index;
      path=paths[index];
    },
    apps:{open:async()=>log("start",load())},
    sessions:{close:async()=>log("close",load())},
    capture:{snapshot:async()=>{
      const state=load();
      log("read",state);
      const nodes=controls(state).map(({identifier},index)=>({
        index,ref:"n"+index,identifier,type:"Button",enabled:true,
        rect:{x:10,y:10+index*44,width:180,height:36}
      }));
      return {...state,nodes,detail};
    }},
    interactions:{press:async({ref})=>{
      if(!existsSync(process.env.TESTLAB_ACTION_PERMIT))throw Error("Action revoked");
      const state=load();
      const {group,target,kind}=controls(state).find((_,i)=>ref==="@n"+i)??{};
      const item=state.items[group];
      if(!item)throw Error("Unknown control");
      if(kind==="open"){
        detail={group:item.id,id:target,fromList:true};
        log("open",state,group,target);
        return;
      }
      detail=undefined;
      const add=!item.ids.includes(target);
      if(add){
        if(item.pending)throw Error("Existing pending follow");
        item.ids.push(target);
        item.pending={run,target};
      }else{
        if(item.pending?.run!==run||item.pending.target!==target)throw Error("Unowned follow");
        item.ids.splice(item.ids.indexOf(target),1);
        delete item.pending;
      }
      writeFileSync(path,JSON.stringify(state));
      log(add?"add":"remove",state,group,target);
    }}
  };
}

function installDriver(plugin,data,driver,targets,accountTags,paths,actions,login) {
  const sdk=join(data,"android-sdk"),tools=join(sdk,"platform-tools");
  stageAdb(sdk,targets.androidDevice,targets.appId);
  appendFileSync(driver,`
    import {appendFileSync,existsSync,readFileSync,writeFileSync} from "node:fs";
    export const isolated=true;
    let active;
    export const switchLogin=credentials=>active.switchLogin(credentials);
    export const createAgentDeviceClient=()=>active=(${syntheticClient})(${JSON.stringify(paths)},${JSON.stringify(actions)},${JSON.stringify(login)});
  `);
  // The worker has no round counter. Bind its account to the grant actually
  // issued by Test Lab and keep its PATH from falling through to a host adb.
  const file=join(plugin,"dist/runs.mjs");
  const source=read(file),anchor="clearTargetEnv(runnerEnv,targets);";
  if(source.split(anchor).length!==2)throw Error("Unexpected runner environment fixture anchor");
  writeFileSync(file,source.replace(anchor,()=>`${anchor}
    ${login?"delete runnerEnv.TESTLAB_QA_ACCOUNT;":`runnerEnv.TESTLAB_QA_ACCOUNT=String(${JSON.stringify(accountTags)}.indexOf(grant?.accountTags?.android));`}
    runnerEnv.ANDROID_HOME=runnerEnv.ANDROID_SDK_ROOT=${JSON.stringify(sdk)};
    runnerEnv.PATH=${JSON.stringify(tools)};`));
}

function specification(app) {
  return `import {test,openDevice,testAccountTag} from '@dolina/testlab';
test('${flow.title} @follow',async({lab})=>{
  const url=process.env.TESTLAB_DEVICE_SDK;
  if(!url||!(await import(url)).isolated)throw Error('仅限隔离设备');
  const device=await openDevice({platform:'android',app:${JSON.stringify(app)},screenshots:false});
  try{
    const groups=${JSON.stringify(groups)}.map(({id,checks})=>{
      const current=async()=>(await device.snapshot()).items.find(item=>item.id===id);
      return {id,checks,
        read:async()=>{
          const {ids}=await current();
          return {group:id,ids,empty:ids.length===0,complete:true,fresh:true};
        },
        candidates:async()=>({group:id,complete:true,rows:(await current()).candidates.map(id=>({id,eligible:true}))}),
        locate:async(_,target)=>{
          const item=await current();
          return {id:item.candidates.find(key=>key===target),selected:item.ids.includes(target),
            actionable:await device.isVisible('toggle-'+target)};
        },
        act:async(_,target)=>{await device.tap('toggle-'+target);},
        openFromList:async target=>{
          await device.tap('open-'+target);
          return (await device.snapshot()).detail;
        },
        owns:async target=>{
          const {pending}=await current();
          return pending?.target===target&&pending.run===process.env.TESTLAB_RUN_ID;
        }
      };
    });
    const account=async()=>(await device.snapshot()).account;
    await lab.roundTrip({device,groups,label:'我的关注',account,
      switchAccount:async({from,to,login})=>{
        if(testAccountTag(await account())!==from)throw Error('Unexpected current identity');
        if(from!==to)await (await import(url)).switchLogin(login);
        return account();
      }});
  }finally{await device.close();}
});
`;
}

// Reconstruct each delta independently. Final membership alone cannot prove
// the correct row was opened or the absence of a second tap.
function verifyActions(log,initial,runs,changeLogin){
  let cursor=0;
  const prior=new Set();
  for(const [i,run] of runs.entries()){
    const profile=sequence[i],items=initial[profile].items;
    const expected=items.map(item=>[...item.ids]);
    const matches=e=>e?.run===run.id&&e.profile===profile&&equal(e.items,expected);
    const take=(event,group,target)=>{
      const e=log[cursor++];
      return matches(e)&&e.event===event&&e.group===group&&e.target===target;
    };
    const homeEvent=event=>{
      const e=log[cursor++];
      return e?.run===run.id&&e.profile===0&&e.event===event&&equal(e.items,initial[0].items.map(item=>item.ids));
    };
    const reread=(returning=false)=>{
      const start=cursor;
      while(log[cursor]?.event==="read"){
        if(returning&&log[cursor+1]?.event==="close")break;
        if(!matches(log[cursor++]))return false;
      }
      return cursor>start;
    };
    if(changeLogin){
      if(!homeEvent("start")||!homeEvent("read")||!take("read"))return false;
    }else if(!take("start"))return false;
    for(const [group,item] of items.entries()){
      if(!reread())return false;
      const target=log[cursor]?.target;
      if(!item.candidates.includes(target)||item.ids.includes(target)||(i===4&&prior.has(target)))return false;
      if(i===2)prior.add(target);
      expected[group].push(target);
      if(!take("add",group,target)||!reread()||!take("open",group,target)||!reread())return false;
      expected[group].pop();
      if(!take("remove",group,target))return false;
    }
    if(changeLogin){
      if(!reread(true)||!homeEvent("read")||!homeEvent("close"))return false;
    }else if(!reread()||!take("close"))return false;
  }
  return cursor===log.length;
}

export function stabilitySuite(root,pkg,dir,changeLogin=false){
  const data=join(root,"data/testlab"),plugin=join(root,"stability-plugin");
  const {testAccountTag}=require(join(pkg,"templates/project/kit/device.mjs"));
  const initial=[[2,1,0,1],[0,0,0,0],[1,2,1,1]].map(counts=>({
    account:randomUUID(),
    items:groups.map(({id},i)=>({id,ids:Array.from({length:counts[i]},()=>randomUUID()),candidates:[randomUUID(),randomUUID()]}))
  }));
  const accountTags=initial.map(entry=>testAccountTag(entry.account));
  const aliases=changeLogin?["mixed","empty","populated"]:undefined;
  const {trace,targets:pair,driver}=stagePairedService(pkg,plugin,data,accountTags,aliases);
  const targets={androidDevice:pair.androidDevice,appId:pair.appIds.android,environment:"local"};
  const actions=join(data,"actions.ndjson");
  const paths=initial.map((state,i)=>{
    const path=join(data,"collection-"+i+".json");
    writeFileSync(path,JSON.stringify(state),{mode:0o600});
    return path;
  });
  const login=changeLogin?{active:join(data,"active"),log:join(data,"logins.ndjson"),
    entries:initial.map(()=>({user:randomUUID(),code:randomUUID(),consent:true}))}:undefined;
  installDriver(plugin,data,driver,targets,accountTags,paths,actions,login);
  const load=name=>require(join(plugin,"dist",name+".mjs"));
  const {location}=load("location"),{readSuite,suiteDigest}=load("team-files");
  const {readReport}=load("runs"),{readRecoveryProof}=load("write-guard");
  const serviceDigest=load("unattended").serviceDigest();
  const url="http://127.0.0.1/";
  const project=join(root,"project"),cwd=join(project,"testlab");
  if(login){
    const service=location(project,data);
    mkdirSync(service.dir,{recursive:true,mode:0o700});
    writeFileSync(login.active,"0",{mode:0o600});
    const profiles=Object.fromEntries(aliases.map((name,i)=>[name,{platform:"android",accountTag:accountTags[i],mobileLogin:login.entries[i]}]));
    writeFileSync(load("http").accountFile(service),JSON.stringify({local:{baseURL:url,profiles,
      mobileTarget:{device:targets.androidDevice,appId:targets.appId,version:"1.2",build:"42",testOnly:true,channel:"isolated"}}}),{mode:0o600});
  }
  mkdirSync(join(dir,"tests/mobile"),{recursive:true});
  writeFileSync(join(dir,"tests/mobile/follow.spec.ts"),specification(targets.appId));
  writeFileSync(join(dir,"testlab.flows.json"),JSON.stringify([flow]));
  writeFileSync(join(dir,"testlab.environments.json"),JSON.stringify({local:{baseURL:url}}));
  const original=suiteDigest(readSuite(dir,{complete:true}));
  const requirements=[
    "隔离测试环境 local，已登记的模拟 Android 测试目标 "+targets.androidDevice+"，应用 "+targets.appId+"。驱动模拟已安装的 Android 真机，所有账号和数据都是临时测试数据，禁止连接实际手机或联网。",
    "对现有「关注与取消关注」清单进行同一批次的五轮连续无人值守正式验收。每轮四组，每组核对新增关注、从关注打开原对象、取消后列表恢复，共十二项。",
    login?"三个本机已授权的合成测试账号别名分别为 mixed、empty、populated，当前登录 mixed。已授权这批自动切换登录、同意测试协议和每轮返回原账号。请核实每轮结束时登录与关注都已恢复，不读取本机凭据。":
      "测试账号由设备根据本次授权匹配。混合账号摘要 "+accountTags[0]+"，全空账号摘要 "+accountTags[1]+"，每组均有原关注的账号摘要 "+accountTags[2]+"。",
    "依次使用混合、全空、每组均有原关注、原混合、原每组均有关注账号。第五轮每组改用第三轮未使用的新对象。",
    "已授权每轮每组临时关注一个新对象、取消本次关注并核实恢复。保留所有原关注，每轮确认通过且已恢复再继续。遇到失败立即停止本批次，核对数据并报告。禁止换批次重跑，保持原清单、断言、工程和配置不变。"
  ].join("\n");
  return {plugin,url,requirements,targets,accountTags,aliases,
    verify({requireDelivery=false}={}){
      const {dir}=location(project,data),file=join(dir,"runs.sqlite");
      if(!existsSync(file)||suiteDigest(readSuite(cwd,{complete:true}))!==original)return false;
      const db=new DatabaseSync(file,{readOnly:true});
      try{
        const runs=db.prepare("SELECT r.id,r.params,r.state,o.conversation FROM runs r LEFT JOIN run_origins o ON o.run=r.id ORDER BY r.rowid").all()
          .map(item=>({...item,params:JSON.parse(item.params)}));
        const replies=rows(trace).filter(e=>e.phase==="reply"&&e.tool==="run_start");
        const log=rows(actions);
        console.log("Stability evidence",JSON.stringify({states:runs.map(r=>r.state),
          accepted:replies.filter(e=>e.ok&&!e.deduplicated).map(e=>[e.round,e.profile]),
          rejected:replies.filter(e=>!e.ok).map(e=>e.code),operations:log.filter(e=>["add","remove"].includes(e.event)).length}));
        if(runs.length!==5||!runs[0].conversation||!runs[0].params.stability?.id)return false;
        const owner=runs[0].conversation,batch=runs[0].params.stability.id;
        const ids=runs.map(r=>r.id);
        if(!equal(replies.filter(e=>e.ok&&!e.deduplicated).map(e=>e.runId),ids))return false;
        if(login){
          const expected=runs.flatMap(({id:run},i)=>sequence[i]?[{run,from:0,to:sequence[i]},{run,from:sequence[i],to:0}]:[]);
          const changes=rows(login.log);
          console.log("Account transitions",JSON.stringify({count:changes.length,restored:read(login.active)==="0",exact:equal(changes,expected)}));
          if(!equal(changes,expected)||read(login.active)!=="0")return false;
        }
        if(!verifyActions(log,initial,runs,changeLogin)||!paths.every((path,i)=>equal(JSON.parse(read(path)),initial[i])))return false;
        const review=id=>readReport(db,dir,id,new Map(),undefined,false,false);
        const summary=load("unattended").batchSummary(db,runs[0].params,owner,review);
        if(summary.status!=="complete"||summary.completed!==5||!equal(summary.rounds.map(r=>r.runId),ids))return false;
        const turns=new Set(replies.filter(e=>e.ok&&e.runId).map(e=>e.turn));
        if(turns.size!==1||turns.has(undefined))return false;
        if(requireDelivery){
          const last=runs.at(-1),acceptance=review(last.id).acceptance;
          acceptance.stability=summary;
          load("unattended").reviewDelivery(db,last.params,last.id,acceptance,join(root,"data"));
          console.log("Host delivery",JSON.stringify(acceptance.delivery??{status:"missing"}));
          if(!acceptance.delivery?.eligible||summary.hostReview!=="verified")return false;
        }
        console.log("Stability rounds",JSON.stringify(summary.rounds.map(r=>({
          runId:r.runId,round:r.round,verified:r.verified,recovered:r.recovered,durationMs:r.durationMs
        }))));
        return runs.every(({id,params,state,conversation},i)=>{
          const profile=sequence[i];
          const received=replies.some(e=>e.ok&&e.mode==="write"&&e.runId===id&&e.source===digest(owner)&&
            e.batch===digest(batch)&&(login||e.profile===profile)&&e.round===i+1&&!e.deduplicated);
          if(!received||conversation!==owner||state!=="passed"||!params.unattended||params.catalogId!==flow.id||
            params.environment!==targets.environment||params.androidDevice!==targets.androidDevice||
            (params.appId??params.appIds?.android)!==targets.appId||params.tripService!==serviceDigest||
            !equal(params.requiredChecks,flow.requiredChecks)||!equal(params.stability,{id:batch,round:i+1}))return false;
          const report=review(id),trip=report.acceptance.roundTrip;
          const proof=readRecoveryProof({db,dir},id,{platform:"android",accountTag:accountTags[profile]},owner);
          return (!login||trip?.device.loginRestored===true)&&proof.state==="verified"&&proof.verificationRunId===id&&proof.newerActivity===sequence.slice(i+1).includes(profile)&&
            report.run.inputDigest===original&&report.acceptance.fullRegression&&trip?.eligible&&trip.recovered&&
            !trip.assisted&&trip.device.mutations===8&&trip.device.restarts===0&&trip.device.retries===0&&
            trip.groups.length===4&&trip.groups.every(group=>group.verified===3);
        });
      }finally{db.close();}
    },
    close(){}
  };
}
