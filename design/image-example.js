// Standalone conversation fixture for the shared image viewer.
if (location.hash === "#image-viewer") {
  document.title = "Dolina · 通用看图";
  const dashboard = (title, bars, draft=false) => {
    const values = [1400, 1680, 1520, 1910, 2350, 1740, 1880];
    const path = values.map((v,i)=>[92+i*109,393-v/12]).join(" ");
    const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="1600" height="920" viewBox="0 0 800 460" font-family="Arial, PingFang SC, sans-serif" fill="#172f36">
      <defs><linearGradient id="wash" x2="0" y2="1"><stop stop-color="#41b79e" stop-opacity=".38"/><stop offset="1" stop-color="#41b79e" stop-opacity="0"/></linearGradient></defs>
      <rect width="800" height="460" fill="#fff"/>
      <text x="38" y="51" font-size="25" font-weight="600">${title}</text>
      <text x="624" y="50" font-size="17" fill="#62747c">12 月 14 日 – 20 日</text>
      ${["访问次数","独立访客","平均停留"].map((label,i)=>`<g transform="translate(${38+i*248},78)"><rect width="228" height="91" rx="12" fill="${i===0?"#e2f7f1":"#f3f6f8"}"/><text x="20" y="32" fill="#526a70" font-size="16">${label}</text><text x="20" y="69" font-size="28" font-weight="600">${["12,480","8,246","2 分 16 秒"][i]}</text></g>`).join("")}
      ${[0,600,1200,1800,2400].map(v=>`<path d="M80 ${393-v/12}h682" stroke="#dde5e6" stroke-dasharray="5 5"/><text x="64" y="${399-v/12}" text-anchor="end" fill="#718386">${v}</text>`).join("")}
      ${bars ? "" : `<polygon points="92,393 ${path} 746,393" fill="url(#wash)"/><polyline points="${path}" stroke="#079479" stroke-width="4" fill="none"/>`}
      ${values.map((v,i)=>`<g transform="translate(${92+i*109},0)">
        ${bars ? `<rect x="-17" y="${393-v/12}" width="34" height="${v/12}" rx="5" fill="${i===4?"#14665a":"#66c3ac"}"/>` : `<circle cy="${393-v/12}" r="6" stroke="#079479" stroke-width="3" fill="white"/>`}
        <text y="425" text-anchor="middle" fill="#62747c">12/${14+i}</text></g>`).join("")}
      ${draft?"":'<text x="528" y="187" font-size="15" fill="#117b64" text-anchor="middle">2,350</text>'}
      </svg>`;
    return "data:image/svg+xml;utf8," + encodeURIComponent(svg);
  };
  const image = (name,source,src) => ({kind:"image",name,source,src,dims:"1600 × 920"});
  const groups = {
    web:[image("访问概览.png","浏览器截图",dashboard("访问概览",false)),
         image("每日访问次数.png","浏览器截图",dashboard("每日访问次数",true))],
    file:[image("上周访问趋势.png","本地文件",dashboard("访问概览 · 上周",false,true))],
    chart:[image("访问次数对比.png","数据分析",dashboard("访问次数对比",true))]
  };
  const source = (group,text) => ({id:uid(),type:"image-example",group,text});
  const say = text => ({id:uid(),type:"say",text});
  const design = {...attClone("layout"), ...image("访问概览设计稿.png","聊天附件",dashboard("访问概览",false,true))};
  const s = {id:"image-example", project:"", branch:"", title:"核对页面和访问趋势", time:"刚刚", ctx:24, status:"idle",
    agent:"pi", model:AGENTS.pi.defaultModel, files:[], loaded:true,
    items:[
      {id:uid(),type:"user",text:"帮我对照设计稿看一下访问概览，再把上周的访问趋势画出来。",files:[design]},
      say("我截了概览页和每日明细，方便和设计稿对照。"),
      source("web","浏览器截图 · 2 张图像"),
      say("页面布局和设计稿一致。线上折线图还标出了最高点。"),
      source("file","本地文件 · 上周访问趋势.png"),
      source("chart","数据分析 · 访问次数对比.png"),
      say("上周共访问 12,480 次。12 月 18 日最高，达到 2,350 次，第二天回落到 1,740 次。")
    ]};
  sessions.unshift(s);
  state.panes = [{id:"p1",tabs:[s.id],active:s.id,grow:1,dock:null}];
  renderPanes();
  renderSidebar();
  const pane = paneEl(paneOf(s));
  pane.classList.add("iv-example");
  pane.querySelector(".thread").insertAdjacentHTML("beforebegin",`<nav class="iv-demo-nav"><b>通用看图</b><small>模拟演示 · 点击对话中的附件或图像打开预览</small><span class="grow"></span><a href="?theme=light&testlab=replay#testlab-replay">自动化演示 ${icon("right","xs")}</a></nav>`);
  pane.addEventListener("click",e=>{
    const opener = e.target.closest("[data-example]");
    if (opener) mediaGallery(groups[opener.dataset.example],0,{tile:()=>opener});
  });
}
