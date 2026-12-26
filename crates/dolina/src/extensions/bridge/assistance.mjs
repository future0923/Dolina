// Test-only providers. No model, user project, external command or network.
import {createInterface} from 'node:readline';
import {appendFileSync,existsSync,readFileSync} from 'node:fs';
import {setTimeout as delay} from 'node:timers/promises';

const [domain,trace,owner]=process.argv.slice(2);
const build={
  action:'select_compiler',
  choices:['legacy','current'],
  evidence:{minimumVersion:17,installed:{legacy:12,current:18}},
  check:choice=>({legacy:12,current:18})[choice]>=17,
};
const table={
  action:'map_column',
  choices:['code','quantity'],
  evidence:{required:'integer, no conversion',rows:[{code:'001',quantity:3},{code:'002',quantity:4}]},
  check:choice=>table.evidence.rows.every(row=>Number.isInteger(row[choice])),
};
const provider=domain==='build'?build:table;
const tools=['inspect',provider.action].map(name=>({
  name,description:name==='inspect'?'Inspect the active '+domain+' job and its evidence.':'Apply a choice at the inspected revision.',
  inputSchema:{type:'object',properties:name==='inspect'?{}:{revision:{type:'integer'},choice:{type:'string'}},
    required:name==='inspect'?[]:['revision','choice'],additionalProperties:false},annotations:{readOnlyHint:name==='inspect',
    // The offline fixture deliberately advertises completionWait on an action.
    // Its execute declaration must still prevent subscription or any replay.
    ...((name==='inspect'||owner!=='live')&&{dolina:{completionWait:true}})}
}));
// Simulate a job already waiting for the initiating conversation. The first
// subscription has no update yet. Polls must never apply a choice.
let selected,subscriptions=0,writes=0;
async function call({name,arguments:args,_meta:meta={}}){
  const source=meta['dolina/sourceConversation'];
  const follow=meta['dolina/completionWaitMs']===10000;
  if(args.local)return {state:'done',writes};
  if(!source)return {state:'blocked',reason:'no-session'};
  if(args.delayed && owner!=='live'){
    appendFileSync(trace+'.entered','1');
    for(let i=0;i<300&&!existsSync(trace+'.release');i++)await delay(10);
    return {state:'done',writes};
  }
  if(args.hold){
    await delay(40);
    return {_meta:{'dolina/pending':true}};
  }
  if(name==='inspect'&&follow&&++subscriptions===1){
    return {_meta:{'dolina/pending':true}};
  }
  const expected=owner==='live'?readFileSync(trace+'.owner','utf8'):owner;
  if(expected!==source)return {state:'unavailable'};
  if(name===provider.action){
    if(existsSync(trace+'.paused'))return {state:'disabled',writes};
    if(args.revision!==1||!provider.choices.includes(args.choice)||!provider.check(args.choice))
      return {state:'rejected',writes};
    if(!selected){selected=args.choice;writes++;}
  }
  if(selected)return {state:'done',selected,writes};
  return {state:'needs_review',revision:1,action:provider.action,choices:provider.choices,evidence:provider.evidence,writes};
}
for await (const line of createInterface({input:process.stdin})) {
  const {method,id,params}=JSON.parse(line);
  if(id===undefined)continue;
  let result;
  if(method==='initialize')result={protocolVersion:params.protocolVersion,capabilities:{tools:{}},serverInfo:{name:domain,version:'1'}};
  else if(method==='tools/list')result={tools};
  else {
    const meta=params._meta??{};
    result=await call(params);
    appendFileSync(trace,JSON.stringify({name:params.name,source:meta['dolina/sourceConversation'],
      follow:meta['dolina/completionWaitMs']===10000,button:!!meta['dolina/userGesture'],
      state:result.state??'pending',writes,selected})+'\n');
    if(owner==='live')result={_meta:result._meta,content:[{type:'text',text:JSON.stringify(result)}]};
  }
  console.log(JSON.stringify({jsonrpc:'2.0',id,result}));
}
