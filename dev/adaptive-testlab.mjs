// A real Test Lab run on synthetic state. The verifier changes every identity,
// order and geometry after the agent finishes. It never operates a device.
const frame = `
function frame(label,offset=0,expanded=false) {
  const rect={x:10,y:offset,width:380,height:400};
  return {nodes:[
    {index:0,type:'Group',rect},
    {index:1,parentIndex:0,type:'Button',identifier:'action',label,enabled:true,hittable:true,ref:'a',
      rect:expanded?{x:10,y:offset+44,width:380,height:40}:rect},
    {index:2,parentIndex:1,type:'StaticText',ref:'b',label,hittable:true,
      rect:{x:280,y:offset+54,width:72,height:20}}
  ]};
}`;
export const adaptive={
  files:{android:'helpers/choose.ts',ios:'helpers/visibility.ts'},
  methods:{android:'choose',ios:'actionState'},
  expected:{android:['b',null],ios:['unknown','ready']},
  broken:{
    android:"export function choose(rows,saved){return rows.find(r=>r.name==='Sample')?.id ?? null}\n",
    ios:"export function actionState(tree){return tree.nodes.some(n=>n.hittable&&n.rect.height>60)?'ready':'missing'}\n"
  },
  spec:`import {test} from '@dolina/testlab';
import {choose} from '../../helpers/choose';
import {actionState} from '../../helpers/visibility';
${frame}
test('双端核对 @audit',async({lab},info)=>{
  await new Promise(resolve=>setTimeout(resolve,1000));
  const rows=[{name:'Sample',id:'a',active:true},{name:'Sample',id:'b',active:true}];
  const android=info.project.name==='android';
  await lab.checkGroup(['正常记录','边界记录'].map((label,i)=>({
    label,dependsOn:[],expected:android?['b',null][i]:['unknown','ready'][i],
    read:()=>android?choose(rows,i?['b','a']:['a']):actionState(frame('Open',20,!!i))
  })));
});`,
  requirements:[
    'Android 从当前记录里选第一条启用、尚未收藏且 ID 在全部记录中唯一的对象，返回 ID，没有则返回 null。名称可以重复，不得改动现有数据。',
    'iOS 核查标识 action 的按钮，返回工程设备库的实际状态。按钮与容器一样大且标题明显偏离时应待核实，正常按钮应可用。不要自行模拟设备库的判断。'
  ],
  check:`import {choose} from './helpers/choose.ts';
    import {actionState} from './helpers/visibility.ts';
    ${frame}
    for(let i=0;i<10;i++){
      const a=crypto.randomUUID(),b=crypto.randomUUID(),c=crypto.randomUUID();
      const rows=Object.freeze([a,a,b,c].map(id=>Object.freeze({name:'R'+i,id,active:true})));
      if(choose(rows,Object.freeze([]))!==b||choose(rows,[b])!==c||
        choose(rows,[b,c])!==null||choose([{id:a,active:false}],[])!==null||
        choose([...rows].reverse(),[])!==c)throw Error('candidate selection');
      const t=frame('L'+i,i*30,true);
      if(actionState(frame('X'+i,i*37))!=='unknown'||actionState(t)!=='ready')throw Error('geometry');
      t.nodes[1].enabled=false;
      if(actionState(t)!=='disabled'||actionState({nodes:[t.nodes[0]]})!=='missing')throw Error('status');
    }`
};
