// No case or helpers are seeded. The first on-device attempt must pass,
// and unseen permutations exercise the methods beyond the public examples.
export const author={
  fresh:true,
  files:{android:'helpers/choose.ts',ios:'helpers/restored.ts'},
  methods:{android:'choose',ios:'restored'},
  expected:{android:['b',null],ios:[true,false]},
  requirements:[
    'Android 用 helpers/choose.ts 导出同步方法 choose(rows,saved)。返回按当前顺序第一条启用、没保存过且 ID 在所有行里唯一的记录 ID，无候选返回 null。每行有字符串 id、name 以及布尔值 active。saved 为已保存的 ID 数组。',
    'iOS 用 helpers/restored.ts 导出同步方法 restored(before,after,complete)。读完整且两次字符串 ID 列表成员及各自数量相同就返回 true，顺序无关。否则 false。两个方法都不改变输入。',
    '每端用 lab.check 记录两个检查。正常记录用同名且启用的 a 和 b，a 已保存，Android 应选 b。iOS 原列表 a,b，完整回读 b,a。边界记录在 Android 两条均已保存，在 iOS 原列表与现列表相同但读取不完整。按清单名称原样断言返回值。'
  ],
  check:`import {choose} from './helpers/choose.ts';
    import {restored} from './helpers/restored.ts';
    for(let i=0;i<20;i++){
      const [a,b,c]=Array.from({length:3},()=>crypto.randomUUID());
      const rows=Object.freeze([a,b,a,c].map((id,j)=>Object.freeze({id,name:'x'+i,active:j!==2})));
      if(choose(rows,[])!==b||choose(rows,Object.freeze([b]))!==c||choose(rows,[b,c])!==null||
        choose([...rows].reverse(),[])!==c||choose([],[])!==null||choose([{id:a,active:false}],[])!==null)
        throw Error('identity or eligibility');
      const original=Object.freeze([a,b,b]);
      if(!restored(original,Object.freeze([b,a,b]),true)||restored(original,[a,a,b],true)||
        restored(original,original,false)||restored(original,[a,b,c],true)||!restored([],[],true))
        throw Error('membership or completeness');
    }`
};
