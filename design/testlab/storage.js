// Review fixture. All state belongs to this page and is discarded on reload.
const tlStorage = (() => {
  const defaults = {debug:7, regression:90, files:14};
  const labels = {debug:"调试记录", regression:"正式回归", files:"截图等附件"};
  const projects = new Map();
  const create = () => {
    const rows = TL_RUNS.map((r,i) => ({
      id:r.id, name:r.title, type:"regression", busy:r.status==="running",
      age:[0,0,1,1,1,1,18][i], size:[3,8,16,7,4,2,14][i], files:[12,108,182,76,24,0,146][i],
      keep:i===2
    }));
    for (let i=1;i<=12;i++) rows.push({
      id:"debug-"+i, name:(i%2?"iOS":"Android")+" · 通勤地址 · 第 "+i+" 次",
      type:"debug", age:0, size:2, files:12+i
    });
    for (const [id,name,age,files] of [["D-83","首单券 · iOS 结算",8,86],["D-82","首单券 · Android 结算",8,68],["D-76","搜索结果页",10,52],["D-65","登录流程",16,62]]) {
      rows.push({id,name,age,files,type:"debug",size:4});
    }
    return {rows, policy:{...defaults}, day:0};
  };
  function data() {
    if (!projects.has(tl.project)) projects.set(tl.project,create());
    return projects.get(tl.project);
  }
  const row = id => data().rows.find(r=>r.id===id);
  const all = () => data().rows.filter(r=>!r.gone);
  const age = r => data().day+r.age;
  const sum = (list,fn) => list.reduce((n,r)=>n+fn(r),0);
  const mb = n => n.toLocaleString("en-US")+" MB";
  function plan(policy) {
    const candidates = all().filter(r=>!r.busy && !r.keep);
    const expired = candidates.filter(r=>age(r)>=policy[r.type]);
    const files = candidates.filter(r=>r.files && (expired.includes(r)||age(r)>=policy.files));
    const counts = ["debug","regression"].map(type=>expired.filter(r=>r.type===type).length);
    return {expired, files, counts, bytes:sum(expired,r=>r.size)+sum(files,r=>r.files)};
  }
  function sweep(p) {
    p.expired.forEach(r=>r.gone=true);
    p.files.forEach(r=>{r.files=0;r.purged=true;});
    return p.bytes ? `清理了 ${p.expired.length} 份报告和 ${p.files.length} 组附件，释放 ${mb(p.bytes)}。` : "没有到期的记录或附件。";
  }
  const status = r => r.gone?"详细记录已清理":r.busy?"运行中":r.keep?"已标记保留":
    age(r)>=data().policy[r.type]?"已到期":`还有 ${data().policy[r.type]-age(r)} 天到期`;
  const pinText = id => row(id)?.keep?"取消保留":"标记保留";
  function toggle(id) {
    const r=row(id);
    if (!r || r.gone || r.busy) return;
    r.keep=!r.keep;
    return r.keep?"已保留报告和现有附件。":"已取消保留，下次清理时按期限处理。";
  }
  function pin(id) {
    const r=row(id);
    if (!r || r.gone || r.busy) return "";
    return `<button class="b sm" data-act="tl-keep" data-id="${id}" aria-pressed="${!!r.keep}">${icon("shield","s")}${pinText(id)}</button>`;
  }
  const entry = () => `<button type="button" data-act="tl-storage" class="ts-entry">${icon("archive","s")}存储与清理</button>`;
  const measure = policy => {
    const rows=all(), p=plan(policy);
    const sizes=[...["debug","regression"].map(k=>sum(rows.filter(r=>r.type===k),r=>r.size)),sum(rows,r=>r.files)];
    const total=sizes.reduce((a,b)=>a+b,0);
    return `<div class="ts-line"><strong class="ts-size">${mb(total)}</strong><span>本机占用</span><span class="grow"></span><b>可清理 ${mb(p.bytes)}</b></div>
      <div class="ts-meter">${sizes.map((n,i)=>`<i style="flex:${n};background:var(--ts${i})"></i>`).join("")}</div>
      <div class="ts-legend">${sizes.map((n,i)=>`<span><i style="background:var(--ts${i})"></i>${Object.values(labels)[i]} ${mb(n)}</span>`).join("")}</div>`;
  };
  function open(start="settings", replay=null) {
    const dialog=document.createElement("dialog");
    dialog.className="ts-dialog";
    dialog.setAttribute("aria-labelledby","ts-title");
    document.body.append(dialog);
    const s=data();
    let draft={...s.policy}, page=start, filter="all", notice="";
    const dirty=()=>Object.keys(defaults).some(k=>draft[k]!==s.policy[k]);
    const valid=()=>Object.values(draft).every(v=>Number.isInteger(v)&&v>0&&v<=3650);
    const summary = p => [...p.counts,p.files.length].map((n,i)=>n && n+[" 份调试记录"," 份正式回归报告"," 组附件"][i]).filter(Boolean).join("、");
    const protectedCount=()=>all().filter(r=>r.keep).length;
    const button=(op,text,cls="b sm",disabled=false)=>`<button type="button" class="${cls}" data-ts="${op}" ${disabled?"disabled":""}>${text}</button>`;
    function sync() {
      if (state.view==="tl") tlRender();
      (replay||document.querySelector("tl-replay"))?.storageChanged();
      const session=findSession("tl-chat");
      for (const it of session?.items||[]) {
        if (it.type==="tl-run" && it.run && row(it.run)) refresh(session,it);
      }
    }
    function settings() {
      const notes=["探索和试跑，单独计算，不计入正式回归。","保留步骤、断言、运行结果和诊断。","附件先到期时，仍可查看报告正文。"];
      return `<div class="ts-meter-wrap">${measure(draft)}</div>
        <div class="ts-line ts-heading"><b>自动清理</b><span class="grow"></span>${button("defaults","恢复默认","ts-link")}</div>
        <div class="ts-rules">${Object.entries(labels).map(([key,label],i)=>`<label class="ts-line"><span class="grow"><b>${label}</b><small>${notes[i]}</small></span><span class="ts-input"><input type="number" aria-label="${label}保留天数" min="1" max="3650" step="1" data-days="${key}" value="${draft[key]}">天</span></label>`).join("")}</div>
        <div class="ts-notes">从运行结束时起算。每天首次打开项目时清理到期数据，报告到期会同时删除其附件。</div>
        <div class="ts-line ts-guard">${icon("shield","s")}<span class="grow">跳过运行中的任务和 ${protectedCount()} 份已保留的报告及其附件</span>${button("manage","管理记录 "+icon("right","xs"),"ts-link")}</div>
        <div class="ts-line ts-actions"><span class="grow" role="status" id="ts-estimate"></span>${button("preview","一键清理","b")}${button("save","保存设置","b primary")}</div>`;
    }
    function estimate() {
      const ok=valid(), p=plan(ok?draft:s.policy);
      dialog.querySelector(".ts-meter-wrap").innerHTML=measure(ok?draft:s.policy);
      dialog.querySelector("#ts-estimate").textContent=!ok?"请输入 1 到 3650 之间的整数。":dirty()?`保存后，下次清理预计释放 ${mb(p.bytes)}。`:p.bytes?summary(p):"暂无到期数据";
      dialog.querySelector('[data-ts="preview"]').disabled=!ok||dirty()||!p.bytes;
      dialog.querySelector('[data-ts="save"]').disabled=!ok||!dirty();
      dialog.querySelectorAll('[data-ts="advance"],[data-ts="later"],[data-ts="fortnight"]').forEach(b=>b.disabled=dirty());
    }
    function manage() {
      const groups={all:"全部",debug:"调试",regression:"正式回归",keep:"已保留",due:"已到期"};
      const p=plan(s.policy);
      const list=all().filter(r=>filter==="all"||r.type===filter||filter==="keep"&&r.keep||filter==="due"&&(p.expired.includes(r)||p.files.includes(r)));
      return `<div class="ts-line ts-heading">${button("back",icon("left","s")+"返回设置","ts-link")}<span class="grow"></span>已保留 ${protectedCount()} 份</div>
      <div class="ts-filters">${Object.entries(groups).map(([key,label])=>button("filter:"+key,label,key===filter?"ts-current":"")).join("")}</div>
      <div class="ts-records">${list.map(r=>`<div class="ts-line ts-record"><div class="grow"><b>${esc(r.name)}</b><small>${labels[r.type]} · ${r.id} · ${r.busy?"运行中":(age(r)?age(r)+" 天前":"今天")+" · "+status(r)}${r.purged?" · 附件已清理":p.files.includes(r)&&!p.expired.includes(r)?" · 附件已到期":""}</small></div><span>${mb(r.size+r.files)}</span>${button("pin:"+r.id,r.busy?"暂不可选":pinText(r.id),"b sm"+(r.keep?" ts-kept":""),r.busy)}</div>`).join("")||'<div class="ts-empty">没有符合条件的记录</div>'}</div>
      <div class="ts-notes">标记保留后，报告和现有附件不再自动清理。取消保留后按原结束时间计算。</div>`;
    }
    function preview() {
      const p=plan(s.policy);
      return `<div class="ts-line ts-heading"><strong>确认清理 ${mb(p.bytes)}？</strong></div>
      <div class="ts-notes">只清理当前项目在本机的到期数据。聊天中的结论会保留，清理后无法恢复详情。</div>
      <div class="ts-rules">${[...p.expired,...p.files.filter(r=>!p.expired.includes(r))].map(r=>`<div class="ts-line ts-record"><div class="grow"><b>${esc(r.name)}</b><small>${r.id} · ${age(r)} 天前 · ${p.expired.includes(r)?labels[r.type]+(r.files?"及附件":""):"仅附件，保留报告"}</small></div><b>${mb((p.expired.includes(r)?r.size:0)+r.files)}</b></div>`).join("")}</div>
      <div class="ts-line ts-actions"><span class="grow">${protectedCount()} 份已保留，跳过运行中任务</span>${button("back","取消","b")}${button("clean","确认清理","b danger-fill")}</div>`;
    }
    function render(focus) {
      const position=dialog.querySelector(".ts-records")?.scrollTop||0;
      dialog.innerHTML=`<section tabindex="-1"><header class="ts-line">${icon("archive")}<b id="ts-title">${page==="manage"?"管理记录":page==="preview"?"清理预览":"存储与清理"}</b><span class="grow">${esc(tl.project)}</span>${button("close",icon("x"),"icon-btn")}</header>
      <main>${notice?`<div class="ts-notice" role="status">${icon("check-circle","s")}${notice}</div>`:""}${page==="manage"?manage():page==="preview"?preview():settings()}</main>
      ${page==="settings"?`<footer class="ts-line"><span class="grow">模拟演示 · ${s.day?"第 "+s.day+" 天":"今天"}</span>${button("advance","+7 天","ts-link")}${button("fortnight","+14 天","ts-link")}${button("later","+90 天","ts-link")}${tlScene()==="storage"?button("chat","查看旧对话","ts-link"):""}${button("reset","重置演示","ts-link")}</footer>`:""}</section>`;
      dialog.querySelector('[data-ts="close"]').setAttribute("aria-label","关闭");
      if (page==="settings") estimate();
      const records=dialog.querySelector(".ts-records");
      if (records&&focus?.startsWith("pin:")) records.scrollTop=position;
      if(!focus) dialog.scrollTop=0;
      (focus&&dialog.querySelector(`[data-ts="${focus}"]`)||dialog.firstElementChild).focus({preventScroll:true});
    }
    dialog.oninput=e=>{
      if (!e.target.dataset.days) return;
      draft[e.target.dataset.days]=e.target.valueAsNumber;
      dialog.querySelector(".ts-notice")?.remove();
      notice="";
      estimate();
    };
    dialog.onclick=e=>{
      const key=e.target.closest("[data-ts]")?.dataset.ts;
      if(!key) return;
      const [op,arg]=key.split(":");
      notice="";
      if(op==="close") return dialog.close();
      if(op==="chat") {
        dialog.close();
        openPage("chat");
        openSession("tl-chat");
        return;
      }
      if(op==="filter") filter=arg;
      if(op==="pin") {notice=toggle(arg);sync();}
      if(op==="manage"||op==="preview") page=op;
      if(op==="back") page="settings";
      if(op==="defaults") draft={...defaults};
      if(op==="save"&&valid()) {s.policy={...draft};notice="已保存。下次自动清理时将使用新设置。";sync();}
      if(["clean","advance","fortnight","later"].includes(op)) {
        s.day+={advance:7,fortnight:14,later:90,clean:0}[op];
        notice=(op==="clean"?"":"已模拟重新打开项目。")+sweep(plan(s.policy));
        page="settings";
        sync();
      }
      if(op==="reset") {Object.assign(s,create());if(replay?.stage===7) tlStorage.addReruns();draft={...defaults};notice="已还原演示数据。";sync();}
      render(op==="pin"||op==="filter"?key:null);
    };
    dialog.onclose=()=>dialog.remove();
    dialog.addEventListener("keydown",e=>e.stopPropagation());
    dialog.oncancel=e=>{if(page!=="settings"){e.preventDefault();page="settings";notice="";render();}};
    render();
    dialog.firstElementChild.autofocus=true;
    dialog.showModal();
    dialog.firstElementChild.focus();
  }
  return {open, row, pin, pinText, toggle, entry, status, data,
    addReruns() {
      for (const i of [13,14]) {
        if (!row("debug-"+i)) data().rows.push({id:"debug-"+i,name:(i===13?"iOS":"Android")+" · 通勤地址 · 第 "+i+" 次",
          type:"debug",age:-data().day,size:2,files:20});
      }
    },
    visible:()=>TL_RUNS.filter(r=>!row(r.id)?.gone)};
})();
