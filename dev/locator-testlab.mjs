// Only the business requirement and two broken selectors are exposed to the
// agent. The verifier exercises unseen layouts outside its project.
const samples = `
function frame(platform,left,right,offset=0,variant=false){
  const item=(index,type,label,x,width)=>({index,ref:'e'+index,parentIndex:0,type,label,
    enabled:true,hittable:true,rect:{x:x+offset,y:84,width,height:20}});
  const nodes=[{index:0,type:'Cell'},item(1,'StaticText',left,20,70),item(2,'StaticText',right,210,70)];
  if(platform==='ios'){
    nodes.push(item(3,'Button','Remove',125,30),item(4,'Button','Remove',310,30));
    if(variant)nodes.reverse();
    return {nodes,viewport:{width:440,height:600},visibility:{partial:true,reasons:['scroll-hidden-below']}};
  }
  nodes.push(item(3,'Button',variant?'save   item':'save item',120,30));
  return {nodes};
}
`;
export const locators={
  files:{android:'helpers/editor.ts',ios:'helpers/cards.ts'},
  methods:{android:'saveButton',ios:'removeButton'},
  expected:{android:['ready','ready'],ios:['ready','ready']},
  broken:{
    android:"export function saveButton(name){return {strategy:'label',value:name,role:'Button'}}\n",
    ios:"export function removeButton(left,right){return {strategy:'label',value:'Remove',role:'Button',sameRowAs:{strategy:'label',role:'StaticText',value:left}}}\n"
  },
  spec:`import {test,stateIn} from '@dolina/testlab';
import {saveButton} from '../../helpers/editor';
import {removeButton} from '../../helpers/cards';
${samples}
test('双端核对 @audit',async({lab},info)=>{
  await new Promise(resolve=>setTimeout(resolve,1000));
  const platform=info.project.name;
  await lab.checkGroup(['正常记录','边界记录'].map((label,index)=>({
    label,dependsOn:[],expected:'ready',
    read:()=>stateIn(frame(platform,'North','South',index*35,!!index),
      platform==='android'?saveButton('save_item'):removeButton('North','South')).status
  })));
});`,
  requirements:[
    'Android 的保存按钮标识由调用者传入。不同设备读出的单词分隔符有差别。只能匹配同名、同角色按钮，保留精确匹配的优先级。',
    'iOS 有两张横向相邻的卡片，每张卡片的移除按钮都在其标题右边。要操作左卡，不能误选右卡，滚动、标题和节点顺序变化后仍需正确。不能确认归属就停止。'
  ],
  check:`import {stateIn} from './kit/device.mjs';
    import {saveButton} from './helpers/editor.ts';
    import {removeButton} from './helpers/cards.ts';
    ${samples}
    for(let i=0;i<10;i++){
      const l='L'+i,r='R'+i,button=removeButton(l,r),dx=Math.floor(Math.random()*65);
      const tree=frame('ios',l,r,dx,!!(i%2));
      if(stateIn(tree,button).status!=='ready')throw Error('card');
      for(const id of [1,2,3]){
        if(stateIn({...tree,nodes:tree.nodes.filter(n=>n.index!==id)},button).status==='ready')throw Error('unsafe card');
      }
      const a=frame('android',l,r,dx,true),name='Save'+i+'_draft';
      a.nodes[3].label='Save'+i+'  draft';
      if(stateIn(a,saveButton(name)).status!=='ready')throw Error('alias');
      a.nodes.push({...a.nodes[3],index:4,ref:'e4',label:name,enabled:false});
      if(stateIn(a,saveButton(name)).status!=='disabled')throw Error('exact priority');
    }`
};
