// Interactive review fixture for #testlab-replay. No device, service or model calls.
(() => {
  const chapters = ["操作聚合", "截图回看", "双端运行", "定位失败", "多轮调试", "重开历史", "重跑失败", "结果"];
  const durations = [7200, 6200, 7400, 5500, 8000, 6000, 6200, 0];
  const steps = [
    ["打开应用首页", "启动", "首页", 3],
    ["进入新房列表", "点击", "新房", 2],
    ["选择「云栖花园」", "点击", "云栖花园", 1],
    ["定位通勤模块", "滑动", "通勤", 2],
    ["查看通勤地址空状态", "检查", "添加通勤地址", 1],
    ["返回房源详情", "点击", "返回", 2]
  ];
  const title = "房源详情 · 通勤地址全流程";
  const runs = [
    [4,"等待首页加载",29], [6,"打开新房详情",54],
    [7,"返回首页",28], [9,"查找通勤模块",62],
    [11,"打开二手房详情",55], [12,"核对通勤地址空状态",88],
    [12,"核对通勤地址空状态",84], [16,"切换到租房",105],
    [12,"核对通勤地址空状态",87], [20,"检查租房列表",164],
    [12,"核对通勤地址空状态",91], [21,"选择租房房源",193],
    [24,"通过全部检查",112], [24,"通过全部检查",159]
  ].map(([step, label, seconds], i) => ({
    id: i + 1, os: i % 2 ? "Android" : "iOS", step, label, seconds, ok: i >= 12
  }));
  const clock = sec => sec < 60 ? sec + " 秒" : Math.floor(sec / 60) + " 分 " + sec % 60 + " 秒";
  const ic = (key, size = "s") => icon(key, size);
  const btn = (key, text, cls = "", label = "") => `<button type="button" class="${cls}" data-replay="${key}" ${label ? `aria-label="${label}" title="${label}"` : ""}>${text}</button>`;
  const tick = (ok, active) => active ? '<i class="rp-spin"></i>' : ic(ok ? "check-circle" : "warn", ok ? "rp-ok" : "rp-bad");
  const say = text => `<p class="say">${text}</p>`;
  const controls = () => `<div class="rp-buttons">${btn("play", "", "rp-play")}
    ${btn("reset", ic("refresh"), "rp-square", "从头播放")}
    ${btn("speed", "1×", "rp-square", "播放速度")}</div>
    <div class="rp-chapters">${chapters.map((c,i) => btn("jump:"+i,c)).join("")}</div>
    <span class="rp-demo">模拟演示</span><a class="rp-host-link" href="?theme=light&images=demo#image-viewer">通用看图 ${ic("external","xs")}</a><div class="rp-time"><i></i></div>`;

  // The fixture supplies ordinary portrait images and optional source text.
  function frame(i) {
    const rect = (x,y,w,h,fill,r=0)=>`<rect x="${x}" y="${y}" width="${w}" height="${h}" fill="${fill}" rx="${r}"/>`;
    const text = (x,y,s,size=15,color="#24332f",bold=400)=>`<text x="${x}" y="${y}" font-size="${size}" fill="${color}" font-weight="${bold}">${s}</text>`;
    const photo = y => `<g transform="translate(0 ${y})">${rect(0,0,360,225,"url(#sky)")}
       ${[120,180,145].map((h,j)=>`<g transform="translate(${j*127-4} ${203-h})">${rect(0,0,109,h,"url(#windows)")}${rect(84,0,25,h,"#2b41584d")}${rect(0,-4,109,5,"#f5f2e6")}</g>`).join("")}
       ${Array.from({length:14},(_,j)=>`<circle cx="${j*28}" cy="206" r="${14+j%4*2}" fill="${j%2?"#649478":"#50816c"}"/>`).join("")}
       ${rect(0,209,360,16,"#73a680")}${rect(290,184,54,24,"#0007",12)}${text(302,201,"1 / 8",13,"white")}</g>`;
    const house = y => rect(0,y,360,121,"white")+text(20,y+34,"云栖花园",21,"#21322f",600)+text(266,y+34,"328 万",19,"#e4553a",600)+text(20,y+66,"3 室 2 厅　·　96 ㎡　·　南向",14,"#63776f")+rect(20,y+81,114,26,"#edf7f3",6)+text(28,y+99,"近地铁　精装修",13,"#18836d");
    const top = text(20,24,"09:41",13,"#17241f",600)+text(279,24,"5G   ▰",14)+text(17,65,i?"‹":"杭州",16)+text(140,65,i<2?i?"新房列表":"安居找房":"房源详情",18,"#21322f",600)+text(313,65,"•••",12);
    const offset = i===2 ? 225 : 0;
    const view = i<2 ? rect(16,94,328,44,"#f1f5f4",22)+text(39,122,"搜索小区、商圈或地铁",15,"#72827f")+
      (i ? text(17,179,"区域 ⌄　　 价格 ⌄　　 户型 ⌄　　 筛选 ⌄",14) : rect(16,162,328,77,"#e4f4ed",12)+text(40,207,"新房　　　二手房　　　租房",17,"#08755f",600)+text(18,280,"为你推荐",19,"#21322f",600))+
      photo(i?205:306)+house(i?430:531)+rect(20,i?565:665,320,70,"#eff6f2",8)+text(40,i?606:706,"附近好房 · 查看更多房源",15,"#227360") :
      (offset?photo(83):"")+house(83+offset)+rect(0,204+offset,360,10,"#f2f4f3")+
      text(20,252+offset,"通勤",20,"#21322f",600)+text(20,285+offset,"设置通勤地址，查看上班用时",14,"#63776f")+
      rect(20,305+offset,320,42,"#078468",9)+text(111,332+offset,"＋ 添加通勤地址",16,"white")+
      rect(0,367+offset,360,306,"url(#road)")+rect(132,460+offset,96,34,"white",16)+text(149,483+offset,"云栖花园",15)+
      rect(20,702,320,48,"#078468",10)+text(83,732,"预约看房　　　在线咨询",16,"white");
    const sheet = i===4 ? rect(0,0,360,780,"#0c241e66")+rect(0,501,360,301,"white",24)+text(122,553,"我的通勤地址",19,"#21322f",600)+text(130,629,"暂未添加地址",16,"#77857f")+rect(20,697,320,50,"#078468",10)+text(133,728,"添加通勤地址",16,"white") : "";
    const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="1080" height="2340" viewBox="0 0 360 780" font-family="Arial, PingFang SC, sans-serif">
      <defs><linearGradient id="sky" x2="0" y2="1"><stop stop-color="#a6d2f5"/><stop offset="1" stop-color="#e6f8ff"/></linearGradient>
      <pattern id="windows" width="23" height="21" patternUnits="userSpaceOnUse">${rect(0,0,23,21,"#eae4d9")}${rect(3,3,16,14,"#718da1")}</pattern>
      <pattern id="road" width="90" height="110" patternUnits="userSpaceOnUse" patternTransform="rotate(23)">${rect(0,0,90,110,"#deede4")}${rect(0,0,13,110,"#fff")}${rect(0,0,90,16,"#fff")}</pattern></defs>
      ${rect(0,0,360,780,"white")}${top}${view}${sheet}${rect(120,766,120,5,"#17241f",3)}</svg>`;
    return "data:image/svg+xml;utf8,"+encodeURIComponent(svg);
  }
  const gallery = steps.map(([name,,,sec],i) => ({
    kind:"image", name, src:frame(i), source:"Test Lab", detail:`Android · 第 ${i+1} 步 · ${sec} 秒`, dims:"1080 × 2340"
  }));

  class Replay extends HTMLElement {
    connectedCallback() {
      this.pane = this.closest(".pane");
      this.pane.classList.add("rp-pane");
      this.thread = this.closest(".thread");
      this.bar = document.createElement("nav");
      this.bar.className = "rp-bar";
      this.bar.ariaLabel = "原型播放控制";
      this.bar.innerHTML = controls();
      this.thread.before(this.bar);
      this.panel = document.createElement("aside");
      this.panel.className = "rp-panel";
      this.panel.tabIndex = -1;
      this.panel.hidden = true;
      this.pane.append(this.panel);
      this.speed = 1;
      const query = new URLSearchParams(location.search);
      const initial = Number(query.get("stage"));
      this.playing = !query.has("stage") && !matchMedia("(prefers-reduced-motion: reduce)").matches;
      this.onClick = e => {
        const node = e.target.closest("[data-replay]");
        if (!node || !this.pane.contains(node)) return;
        e.stopPropagation();
        this.action(node.dataset.replay, node);
      };
      this.onKey = e => {
        if (e.target.matches("textarea, input, [contenteditable]")) return;
        let op;
        if (this.viewer || document.querySelector(".ts-dialog[open]")) return;
        if (e.key === "Escape" && this.side) op = "close";
        else if (e.key === " " && !e.target.closest("button,a")) op = "play";
        if (op) { e.preventDefault(); e.stopPropagation(); this.action(op); }
      };
      this.pane.addEventListener("click", this.onClick, true);
      window.addEventListener("keydown", this.onKey, true);
      this.seek(chapters[initial] ? initial : 0);
      this.last = performance.now();
      this.timer = setInterval(() => {
        const now = performance.now(), delta = Math.min(250, now - this.last);
        this.last = now;
        if (!this.playing || document.hidden || this.pane.offsetWidth === 0) return;
        this.time += delta * this.speed;
        if (this.time >= durations[this.stage]) this.seek(this.stage + 1);
        else this.paint();
      }, 80);
    }
    disconnectedCallback() {
      clearInterval(this.timer);
      clearTimeout(this.recover);
      this.pane.removeEventListener("click", this.onClick, true);
      window.removeEventListener("keydown", this.onKey, true);
      this.pane.classList.remove("rp-pane", "rp-open");
      this.bar.remove();
      this.viewer?.dismiss();
      this.panel.remove();
    }
    seek(stage) {
      clearTimeout(this.recover);
      this.recover = null;
      this.stage = stage;
      this.time = !this.playing && [0,4].includes(stage) ? durations[stage]*.9 : 0;
      this.trace = stage < 2;
      this.raw = -1;

      this.viewer?.dismiss();
      this.viewer = null;
      this.filter = "全部";
      this.run = 2;
      this.side = ({3:"report", 5:"history"})[stage] || "";
      this.connection = "";
      if (stage === 5) this.refreshHistory(1500/this.speed);
      this.opener = null;
      if (stage === 7) {
        this.playing = false;
        tlStorage.addReruns();
      }
      this.bar.querySelectorAll(".rp-chapters button").forEach((b,i) => {
        b.setAttribute("aria-current", i === stage ? "step" : "false");
        b.classList.toggle("rp-past", i < stage);
        if (i === stage) b.scrollIntoView({block:"nearest",inline:"nearest"});
      });
      this.paint(true);
      if (stage === 1) this.openShots(0);
    }
    openShots(index) {
      this.viewer = mediaGallery(gallery.slice(0,this.count),index,{
        tile: i => this.querySelector(`[data-replay="shots:${i}"]`) || this.querySelector('[data-replay="shots"]'),
        onNavigate: () => { this.playing = false; this.paint(); },
        onClose: () => { this.viewer = null; this.playing = false; this.paint(); }
      });
    }
    refreshHistory(delay) {
      clearTimeout(this.recover);
      this.connection = "checking";
      this.recover = setTimeout(() => { this.connection = "synced"; this.paint(); }, delay);
    }
    storageChanged() {
      this.key = this.panelKey = null;
      this.paint(false,true);
    }
    action(key, source) {
      const [op, arg] = key.split(":");
      if (op === "play") {
        this.playing = !this.playing;
        if (this.stage === 7) return this.seek(0);
      } else if (op === "speed") {
        this.speed = this.speed === 1 ? 2 : this.speed === 2 ? 0.5 : 1;
      } else if (op === "reset" || op === "retry") {
        this.playing = true;
        return this.seek(op === "reset" ? 0 : 6);
      } else {
        this.playing = false;
        if (op === "jump") return this.seek(+arg);
        if (op === "storage") {
          this.paint();
          return tlStorage.open("settings",this);
        }
        if (op === "keep") {
          const note=tlStorage.toggle("debug-"+arg);
          if (note) toast(note);
          this.storageChanged();
        }
        if (op === "trace") this.trace = !this.trace;
        if (op === "raw") this.raw = this.raw === +arg ? -1 : +arg;
        if (["report","history"].includes(op)) {
          if (source && !this.panel.contains(source)) this.opener = key;
          this.side = op;
          if (op === "report") this.run = +arg;
        }
        if (op === "filter") this.filter = arg;
        if (op === "close") this.side = "";
        if (op === "offline") { clearTimeout(this.recover); this.connection = "offline"; }
        if (op === "connect") this.refreshHistory(900);
      }
      this.paint(false, true);
      const focus = op === "close" ? this.opener : key;
      if (op === "shots") this.openShots(arg === undefined ? this.count - 1 : +arg);
      else if (["history","report"].includes(op)) this.panel.focus({preventScroll:true});
      else if (source || op === "close") {
        const target = this.pane.querySelector(`[data-replay="${focus}"]`);
        if (target) target.focus({preventScroll:true});
        else if (this.side) this.panel.focus({preventScroll:true});
      }
    }
    paint(jump = false, manual = false) {
      const n = this.stage, t = this.time / (durations[n] || 1);
      const play = this.bar.querySelector(".rp-play");
      const label = n === 7 ? "重播" : this.playing ? "暂停" : "播放";
      if (play.textContent !== label) play.innerHTML = ic(this.playing ? "pause" : "play") + label;
      this.bar.querySelector('[data-replay="speed"]').textContent = this.speed + "×";
      this.bar.querySelector(".rp-time i").style.width = ((n + t) / 7 * 100) + "%";
      this.count = n === 0 ? Math.min(6, 1 + Math.floor(t * 6.6)) : 6;
      this.total = n < 3 ? 0 : n === 3 ? 2 : n === 4 ? Math.min(12, 3 + Math.floor(t * 11)) : n === 7 ? 14 : 12;
      if (n === 1 && this.playing) this.viewer?.select(Math.min(5, Math.floor(t * 6)));
      const live = n === 2 || n === 6;
      const phase = live ? Math.min(23, Math.floor(t * 24)) : 0;
      const key = [n,this.count,this.total,phase,this.trace,this.raw,this.connection].join("/");
      const nearEnd = this.thread.scrollHeight - this.thread.scrollTop - this.thread.clientHeight < 60;
      if (this.key !== key) {
        this.key = key;
        const oldTracks = Array.from(this.querySelectorAll(".rp-track i"), x => getComputedStyle(x).backgroundColor);
        this.innerHTML = say("我先在 Android 上走一遍新房流程，确认通勤入口和空状态，再跑双端用例。")
          + this.tools()
          + (n >= 2 ? say("已找到通勤入口。两端都用未添加地址的测试账号，检查后直接返回。") : "")
          + (n >= 2 ? this.summary(phase, live) : "")
          + (n === 3 ? say("两端都遇到了问题。我会先核对首页加载时机和新房列表的定位条件。") : "")
          + (n === 4 || n === 5 ? say(this.total === 12 ? "iOS 需要先展开通勤模块，Android 要区分租房列表和详情页。我会调整这两处定位，再分别验证。" : "我在分端检查页面跳转和定位条件，每次调试都保留了对应的步骤记录。") : "")
          + (n === 7 ? say("双端复测通过。新房、二手房和租房的通勤地址均显示为空，未写入地址。") : "");
        this.querySelectorAll(".rp-track i").forEach((bar,i) => {
          if (!oldTracks[i] || jump || !motionEnabled()) return;
          const next = getComputedStyle(bar).backgroundColor;
          if (oldTracks[i] !== next) bar.animate([{backgroundColor:oldTracks[i]}, {backgroundColor:next}], {duration:300,easing:"ease"});
        });
        if (!manual && (jump || nearEnd)) requestAnimationFrame(() => {
          this.thread.scrollTop = this.thread.scrollHeight;
        });
      }
      const panelKey = [this.side,this.filter,this.run,this.total,this.count].join("/");
      if (panelKey !== this.panelKey) {
        this.panelKey = panelKey;
        this.pane.classList.toggle("rp-open", !!this.side);
        this.panel.hidden = !this.side;
        this.panel.innerHTML = this.side ? this.details() : "";
      }
    }
    tools() {
      const items = steps.slice(0,this.count);
      const ongoing = this.stage === 0 && this.count < 6;
      const seconds = items.reduce((sum, s) => sum+s[3],0);
      return `<section class="rp-tools">
        <div class="rp-line">
          ${btn("trace", ic("wrench")+ `Test Lab · ${ongoing ? "已操作" : "操作"} ${items.length} 次 ${ongoing ? '<i class="rp-spin"></i>' : ic("check","rp-ok")}<span>${seconds} 秒</span>`+ic(this.trace ? "down" : "right"), "rp-text")}
          ${btn("shots",ic("image")+items.length+" 张截图","rp-link")}
        </div>
        ${this.trace ? `<div class="rp-steps">${items.map(([name,method,target,sec],i) =>
          `<div class="rp-step"><div class="rp-line">
            ${btn("raw:"+i,ic("check","rp-ok")+name+ic(this.raw === i ? "down":"right","xs"),"rp-text grow")}
            <small>${sec} 秒</small>${btn("shots:"+i,ic("image"),"rp-square","查看截图 · "+name)}</div>
            ${this.raw === i ? `<pre>Test Lab · explore_${i ? "act":"start"}\n请求　${method} · ${target}\n返回　成功 · 截图 ${i+1} · Android</pre>` : ""}</div>`).join("")}</div>` : ""}
      </section>`;
    }
    summary(phase, live) {
      const last = runs.slice(0,this.total).reverse();
      const done = this.stage === 7;
      const actions = ["核对测试账号","进入新房列表","查看新房通勤入口","检查二手房详情","核对通勤地址空状态","打开租房列表","选择租房房源","确认未写入地址"];
      const lanes = ["iOS","Android"].map((os,i) => {
        const r = last.find(run => run.os === os);
        const num = Math.min(24, 1 + phase - (i && phase > 1 ? 2 : 0));
        const step = this.stage === 2 ? Math.ceil(num * (i ? 6 : 4) / 24) : num;
        const action = this.stage === 2 ? (i && step > 4 ? "打开新房详情" : "等待首页加载") : actions[Math.floor((num-1)/3)];
        const current = live ? step : r.step;
        const strip = '<span class="rp-track" aria-hidden="true">' + Array.from({length:24}, (_,index) => {
          const n = index + 1;
          const state = n < current || (!live && r.ok) ? "通过" :
            n > current ? "未执行" : live ? "执行中" : "失败";
          return `<i data-state="${state}" title="第 ${n} 步 · ${state}"></i>`;
        }).join("") + '</span>';
        return live ? `<div class="rp-lane"><div class="rp-line">${tick(false,true)}<b>${os}</b><span>${action}</span><small>第 ${step} / 24 步</small></div>${strip}</div>`
        : btn("report:"+r.id,`${tick(r.ok)}<b>${os}</b><span class="grow">${r.ok ? "24 步全部通过" : "第 "+r.step+" 步 · "+r.label}</span><small>${clock(r.seconds)}</small>${ic("right")}${strip}`,"rp-result");
      }).join("");
      const status = live ? (this.stage === 6 ? "复测中" : "运行中") : done ? "双端通过" : "2 项失败";
      const total = this.total + (live ? 2 : 0);
      const left = last.filter(r=>!tlStorage.row("debug-"+r.id)?.gone).length;
      const historyLabel = left===this.total ? "调试记录 · "+this.total+" 次" :
        "调试 "+this.total+" 次 · "+(left?"可查 "+left+" 份":"详情已清理");
      const connection = this.connection === "checking" ? '<span><i class="rp-spin"></i> 已显示本地摘要，正在同步</span>' :
        this.connection === "offline" ? `<span>服务不可用 · 保留上次结果</span>${btn("connect","重新读取","rp-link")}` :
        this.connection === "synced" ? `<span>${ic("check")} 已同步</span>${btn("offline","模拟断线","rp-link")}` : "";
      return `<section class="rp-card ${live?"rp-live":""}">
        <header>${ic("flask","rp-amber")}<small>Test Lab</small><strong>${title}</strong><span class="${live ? "rp-amber" : done ? "rp-ok" : "rp-bad"}">${status}</span></header>
        ${lanes}
        <footer>${this.total ? btn("history",ic("clock")+historyLabel+ic("right","xs"),"rp-link") : '<span>双端并行 · '+total+' 次运行</span>'}
          <span class="grow"></span>${live ? "已用 "+clock(Math.ceil(this.time/1000*(this.stage===2 ? 7:24))) :
          done ? btn("report:14","查看报告"+ic("external"),"rp-link") :
          this.total === 12 && this.connection !== "offline" ? btn("retry",ic("refresh")+"重跑失败","rp-retry") : ""}</footer>
        ${connection ? '<div class="rp-sync">'+connection+'</div>' : ""}</section>`;
    }
    details() {
      const history = this.side === "history";
      const heading = history ? "调试记录" : "运行报告";
      this.panel.ariaLabel = heading;
      const header = `<header>${history ? ic("clock") : btn("history",ic("left"),"rp-square","返回调试记录")}
        <strong>${heading}</strong><span class="grow"></span>
        ${btn("close",ic("x"),"rp-square","关闭面板")}</header>`;
      const list = runs.slice(0,this.total).reverse().filter(r=>!tlStorage.row("debug-"+r.id)?.gone);
      const storage=btn("storage",ic("archive")+"存储与清理","ts-entry");
      const topline = `<div class="rp-caption"><strong>${title}</strong><small>Test Lab · @house-commute</small></div>`;
      if (history) {
        const gone=this.total-list.length;
        return header + topline + `<div class="ts-line ts-guard"><small class="grow">调试记录保留 ${tlStorage.data().policy.debug} 天${gone?" · 已清理 "+gone+" 份":""}</small>${storage}</div>
          <div class="rp-tabs">${["全部","iOS","Android"].map(os => btn("filter:"+os,os+" "+list.filter(r=>os==="全部"||r.os===os).length, this.filter===os?"rp-current":"")).join("")}</div>
          <div class="rp-scroll">${list.filter(r=>this.filter==="全部"||this.filter===r.os).map(r=>
            btn("report:"+r.id, `${tick(r.ok)}<span class="grow"><b>${r.os} · 第 ${r.id} 次调试${tlStorage.row("debug-"+r.id)?.keep?" · 已保留":""}</b><small>${r.ok?"24 步通过":"第 "+r.step+" 步 · "+r.label}</small></span>
             <small>${clock(r.seconds)}</small>${ic("right")}`,"rp-record")).join("")||'<div class="ts-empty">暂无详细记录，原对话保留测试结论。</div>'}</div>`;
      }
      const r = runs[this.run-1];
      const record=tlStorage.row("debug-"+r.id);
      if (record?.gone) return header + topline + `<div class="rp-detail rp-scroll"><div class="rp-meta">${tick(r.ok)}<b>${r.os} · 第 ${r.id} 次调试</b></div>
        <p>${r.ok?"24 步全部通过":'第 '+r.step+' 步失败 · '+r.label}</p>
        <div class="ts-gone">${ic("archive")}详细记录已清理，保留当时的结论。</div>${storage}</div>`;
      const why = {
        4:"首页在等待时间内没有加载完成。", 6:"列表中的状态标签被当成了楼盘名称。", 7:"返回操作后仍停留在个人信息页。",
        9:"通勤模块还没有滚动到屏幕内。", 11:"二手房入口被弹窗遮挡。", 12:"通勤模块尚未展开，未找到「添加通勤地址」。",
        16:"首页切换后，未找到租房入口。", 20:"租房列表在等待时间内没有加载完成。", 21:"列表中的「元/月」被当作详情页标识，页面实际仍在列表。"
      };
      const route = [[1,"确认账号和初始状态"],[4,"首页加载完成"],[6,"打开新房详情"],[9,"定位新房通勤模块"],[11,"打开二手房详情"],[12,"检查二手房通勤模块"],[16,"切换至租房"],[20,"检查租房列表"],[21,"打开租房详情"],[24,"核实通勤地址为空"]];
      return header + `<div class="rp-scroll rp-detail">${topline}
        <div class="rp-meta">${tick(r.ok)}<b>${r.os} · 第 ${r.id} 次调试</b><span class="grow"></span>${clock(r.seconds)}</div>
        <div class="ts-line ts-guard"><small class="grow">${tlStorage.status(record)}</small>${btn("keep:"+r.id,ic("shield")+tlStorage.pinText(record.id),"rp-link")}${storage}</div>
        <section class="rp-reason ${r.ok?"rp-pass":""}"><strong>${r.ok?"全部通过":"第 "+r.step+" 步 · "+r.label}</strong>
          <p>${r.ok?"三类房源均已核对，未写入通勤地址。":why[r.step]}</p></section>
        <h4>关键步骤</h4>
        ${route.filter(([n])=>n<=r.step).map(([n,label])=>`<div class="rp-line">${tick(n!==r.step || r.ok)}<small>第 ${n} 步</small>${n===r.step?r.label:label}</div>`).join("")}
        ${!r.ok ? '<p class="rp-skip">后续步骤未执行</p>' : ""}
        ${btn("history",ic("clock")+"查看全部调试记录","rp-link")}</div>`;
    }
  }
  customElements.define("tl-replay", Replay);
})();
