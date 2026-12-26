// The unified prototype uses recorded Demo Shop images with a simulated live run.
function tlOperationDemo(state = "running") {
  const run = structuredClone(TL_COUPON_REPORTS["24eb18c0"]);
  run.title = "新用户首单满 50 减 10";
  run.status = state;
  run.res = { ios:"f", android:state === "cancelled" ? "c" : "r" };
  run.dur = "进行中";
  const devices = { ios:"iPhone 18 Pro · 模拟器", android:"Pixel 7 · 真机" };
  const logs = Object.entries(run.cases).map(([plat,c]) => {
    const os = TL_PLATS[plat].name;
    const device = devices[plat];
    const plan = [...c.steps.map(s=>s.title.replace(/^(iOS|Android) /,"")), "恢复测试订单", "核对恢复结果"];
    c.steps = c.steps.slice(0, plat === "ios" ? 9 : 10);
    const last = c.steps.at(-1);
    last.state = plat === "ios" ? "failed" : state;
    if (last.state === "failed") {
      last.error = "等待订单实付金额超时";
      last.dur = "15.0s";
      delete last.check;
    }
    else last.dur = "";
    const rows = c.steps.map((s,i) => ({
      ...s, os, device, number:i + 1, title:s.title.replace(/^(iOS|Android) /,""),
      // Child assertions can reuse a parent's image in reports. Count direct captures only.
      shots: s.image && !s.parentId ? [s.image] : []
    }));
    return { plat, os, device, rows, plan };
  });
  return { run, logs };
}

class TestLabOperations extends HTMLElement {
  connectedCallback() {
    if (this.childElementCount) return;
    const phase = this.dataset.state;
    const { logs } = tlOperationDemo(phase);
    const all = logs.flatMap(l => l.rows);
    const frames = [];
    for (const row of all) {
      row.start = frames.length;
      row.shots.forEach((src, i) => frames.push({
        kind:"image", src:"./testlab/first-order/" + src,
        name:row.os + " · 第 " + row.number + " 步 · " + row.title,
        source:row.device, detail:row.shots.length > 1 ? "本步 " + (i+1) + " / " + row.shots.length : ""
      }));
    }
    const shots = (index, count, label) => count ? `<button type="button" class="op-shots" data-shot="${index}" aria-label="${esc(label)}，${count} 张截图">${icon("image","s")}${count} 张${label === "本次运行" ? "截图" : ""}</button>` : "";
    const rowHtml = r => `<div class="op-row ${r.state}" data-row="${r.os}-${r.number}">
      <details><summary>${tlGlyph(r.state)}<span class="op-number">第 ${r.number} 步</span><span class="op-title" title="${esc(r.title)}">${esc(r.title)}</span>${icon("right","xs")}</summary>
        <div class="op-explain">${esc(r.error || (r.state === "cancelled" ? "已取消" : "") || (r.state === "running" ? "正在读取订单，等待接口返回" : r.title + " · 已通过"))}</div>
      </details>
      ${shots(r.start,r.shots.length,r.os+" 第 "+r.number+" 步")}<span class="op-time">${r.dur || (r.state === "running" ? "执行中" : "已取消")}</span></div>`;
    const group = ({os,device,rows},full) => {
      const visible = full ? rows : rows.filter((r,i) => r.state !== "passed" || i >= rows.length - 2);
      const head = full ? `<div class="op-device"><b>${os}</b><span>${device}</span><span>${rows.length} 步</span></div>` : "";
      return `<section class="op-group">${head}${visible.map(rowHtml).join("")}</section>`;
    };
    const lane = ({os,device,rows,plan},i) => {
      const latest = rows.at(-1);
      const statuses = {passed:"通过",running:"执行中",failed:"失败",pending:"未开始",cancelled:"已取消"};
      const total = rows.reduce((n,r)=>n+r.shots.length,0);
      const lights = plan.map((name,j) => {
        const state = rows[j]?.state || "pending";
        const label = os+" · 第 "+(j+1)+" 步 · "+name+" · "+statuses[state];
        return `<button type="button" class="op-light ${state}" title="${esc(label)}" aria-label="${esc(label)}" data-step="${j+1}" data-os="${i}" aria-disabled="${!rows[j]}"></button>`;
      }).join("");
      return `<section class="op-lane" data-lane="${i}"><div class="op-device">${tlGlyph(latest.state)}<b>${os}</b><span>${device}</span>
        <span class="op-stage">第 ${latest.number} / ${plan.length} 步</span>${shots(rows[0].start,total,os)}</div>
        <div class="op-lights" role="group" aria-label="${os} 计划步骤">${lights}</div></section>`;
    };
    this.innerHTML = `<div class="op-head"><button type="button" aria-expanded="true" data-log>${icon("wrench","s")}已操作 ${all.length} 次 ${phase === "running" ? runningMark() : ""}${icon("down","xs")}</button>${shots(0,frames.length,"本次运行")}</div>
      <div class="op-overview">${logs.map((l,i)=>lane(l,i)+`<div class="op-preview">${group(l,false)}</div>`).join("")}</div>
      <div class="op-body">
      <div class="op-full" hidden><div class="op-filters" role="group" aria-label="按平台筛选">${["全部",...logs.map(l=>l.os)].map((os,i)=>`<button type="button" data-platform="${i}" aria-pressed="${i===0}">${os} ${i ? logs[i-1].rows.length : all.length}</button>`).join("")}</div>
      <div class="op-scroll" role="region" aria-label="本次运行的全部操作" tabindex="0">${logs.map(l=>group(l,true)).join("")}</div></div>
      <button type="button" data-all aria-expanded="false"></button></div>`;
    const find = s => this.querySelector(s);
    const more = find("[data-all]");
    const show = expanded => {
      this.querySelectorAll(".op-preview").forEach(el => el.hidden = expanded || find(".op-body").hidden);
      find(".op-full").hidden = !expanded;
      more.setAttribute("aria-expanded", String(expanded));
      more.innerHTML = (expanded ? "收起完整记录" : "查看全部 " + all.length + " 次操作") + icon(expanded ? "up" : "down","xs");
    };
    show(new URLSearchParams(location.search).get("log") === "all");
    this.addEventListener("click", e => {
      const b = e.target.closest("button");
      if (!b) return;
      if (b.hasAttribute("data-shot")) {
        const device = b.closest("[data-lane]");
        const subset = device ? frames.filter(f => f.source === logs[device.dataset.lane].device) : frames;
        mediaGallery(subset,device ? 0 : Number(b.dataset.shot),{tile:()=>b});
      }
      if (b === more) show(find(".op-full").hidden);
      if (b.hasAttribute("data-log")) {
        const body = find(".op-body");
        body.hidden = !body.hidden;
        b.setAttribute("aria-expanded", String(!body.hidden));
        show(!body.hidden && !find(".op-full").hidden);
      }
      if (b.hasAttribute("data-step") && b.getAttribute("aria-disabled") !== "true") {
        find(".op-body").hidden = false;
        find("[data-log]").setAttribute("aria-expanded","true");
        show(true);
        find('[data-platform="'+(+b.dataset.os+1)+'"]').click();
        const target = find('.op-scroll [data-row="'+logs[b.dataset.os].os+'-'+b.dataset.step+'"]');
        target.querySelector("details").open = true;
        target.querySelector("summary").focus({preventScroll:true});
        const list = find(".op-scroll");
        list.scrollTop += target.getBoundingClientRect().top - list.getBoundingClientRect().top - list.clientHeight / 2 + 25;
      }
      if (b.hasAttribute("data-platform")) {
        this.querySelectorAll("[data-platform]").forEach(f => f.setAttribute("aria-pressed",String(f === b)));
        const filter = Number(b.dataset.platform);
        this.querySelectorAll(".op-scroll section").forEach((g,i) => g.hidden = filter !== 0 && filter !== i+1);
        find(".op-scroll").scrollTop = 0;
      }
    });
  }
}
customElements.define("tl-operations", TestLabOperations);
