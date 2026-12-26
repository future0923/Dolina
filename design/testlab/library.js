// Demo data and transient selections for the case browser. Nothing is sent to devices.
const tlLibrary = (() => {
  const mobile = ["Android", "iOS"];
  const samples = () => [
    {title:"新用户首单满 50 减 10", platforms:mobile, source:"已发布", file:"first-order.spec.ts",
      steps:[
        ["校验账号身份","使用测试账号登录，打开「我的订单」，查看全部订单。","账号没有历史订单，符合新用户条件。"],
        ["清空购物车","删除购物车里的商品。","购物车为空。"],
        ["领取首单券","进入新人专区，领取满 50 元减 10 元的首单券。","卡包中出现一张可用的首单券。"],
        ["添加商品到购物车","选择售价 68 元的商品，数量设为 1，加入购物车。","购物车小计为 ¥68.00。"],
        ["进入结算页","在购物车勾选刚加入的商品，点击「去结算」。","结算页自动选中首单券。"],
        ["核对优惠金额","展开结算页的费用明细，查看「优惠券」一栏。","优惠券抵扣 ¥10.00，实付金额为 ¥58.00。"],
        ["提交订单","提交订单后，打开订单详情。","订单详情中的实付金额与结算页一致。"],
        ["取消测试订单","取消本次创建的订单，再次打开卡包。","订单已取消，首单券已退回。"]
      ],
      target:{Android:{device:"pixel-7",app:"DemoShop"},iOS:{device:"ios-17",app:"DemoShop"}}},
    {title:"购物车数量加减", platforms:mobile, source:"本地草稿",
      steps:[["打开购物车","购物车中有一件商品"],["数量加一","数量为 2，合计随数量更新"],["数量减到 1","减号不可再点"]]},
    {title:"订单金额校验",platforms:["接口"], source:"已发布",
      steps:[["创建订单","返回 201"],["查询应付金额","应付金额与规则一致"]]}
  ];
  const views = new Map();
  const current = () => {
    const key = JSON.stringify([tl.project, tlTeam()?.name]);
    if (!views.has(key)) views.set(key, {index:0, query:"", top:0});
    return views.get(key);
  };
  const selected = () => tlItems()[current().index];
  const matches = item => item.title.toLowerCase().includes(current().query.trim().toLowerCase());
  const active = item => item.choice || item.platforms;
  const deviceFor = (item,p) => tl.devices.find(d => d.id === item.target?.[p]?.device && d.os.startsWith(p+" "));
  const problem = d => !d || d.unavailable ? "不可用" : ({offline:"离线",busy:"使用中",booting:"启动中"})[d.state];
  const issue = (item,p) => !item.target?.[p] ? "选择设备" : problem(deviceFor(item,p)) ||
    (!item.target[p].app ? "选择应用" : null);
  const scene = query => {
    if (query.has("test-data")) tlLaunchItems[0].testData = true;
    // A saved iOS selection remains usable while Android still needs a target.
    tlLaunchItems[1].target = {iOS:{device:"ios-17", app:"DemoShop"}};
    tl.devices.push({id:"pixel-real", name:"Pixel 9 Pro", os:"Android 16 · 真机", physical:true, state:"idle", note:"已装 DemoShop"});
    tlLaunchItems.push(
      {title:"收货地址新增、编辑与删除", platforms:mobile, source:"本地草稿",
       steps:[["添加收货地址","新地址出现在列表中"],["修改收件人","列表显示新的姓名"],["删除测试地址","列表恢复原状"]]},
      {title:"订单取消后退回优惠券", platforms:mobile, source:"已发布",
       steps:[["使用优惠券下单","优惠券变为已使用"],["取消订单","订单状态为已取消"],["重新打开卡包","优惠券可再次使用"]]},
      {title:"登录凭证过期",platforms:["接口"],source:"已发布",steps:[["使用过期凭证请求订单列表","返回 401"]]}
    );
    if (query.has("offline")) tlLaunchItems[0].target.Android.device = "s25";
    if (query.has("case")) open(0);
  };
  function directory() {
    return tlItems().map((item,i) => {
      if (!matches(item)) return "";
      return `<div class="lib-row"><div class="lib-main">
        <button data-act="tl-read-case" data-i="${i}"><span>${esc(item.title)}<small>${tlItemSource(item)} · ${item.platforms.join("、")}</small></span></button>
        <button class="b sm" data-act="tl-quick-run" data-i="${i}" aria-haspopup="dialog">${icon("play","s")}运行</button>
      </div></div>`;
    }).join("") || '<p class="lib-empty">没有匹配的用例</p>';
  }
  function html() {
    return tlSyncHtml()+`<div class="tl-catalog" tabindex="-1">
      <div class="lib-directory">${directory()}</div></div>`;
  }
  function restore() {
    const input = $(".lib-search input");
    if (input) input.oninput = () => {
      current().query = input.value;
      $(".lib-directory").innerHTML = directory();
    };
    const list = $(".lib-directory");
    if (list) list.onkeydown = e => {
      if (!e.target.dataset.act || !["ArrowUp","ArrowDown"].includes(e.key)) return;
      e.preventDefault();
      const rows = [...list.querySelectorAll('[data-act="'+e.target.dataset.act+'"]')];
      rows[rows.indexOf(e.target)+(e.key==="ArrowDown"?1:-1)]?.focus();
    };
  }
  function search() {
    return `<label class="lib-search">${icon("search","s")}<input type="search" value="${esc(current().query)}" aria-label="搜索用例" placeholder="搜索用例"></label>`;
  }
  function open(index) {
    current().index = index;
    const item = selected();
    const plats = item.platforms.map(os=>os==="接口"?"api":os.toLowerCase());
    const steps = (item.steps || []).map(([title, action, expected],i)=>({
      id:String(i), title, action:expected ? action : title, expected:expected || action, state:"definition"
    }));
    const key = "definition";
    // Supply the saved definition to the report's existing tree and step inspector.
    current().definition = {definition:true, cases:Object.fromEntries(plats.map(p=>[p,{
      key, title:item.title, file:item.file, steps
    }]))};
    Object.assign(tl,{view:"case", picked:false, only:"all", plat:plats[0], caseKey:key, step:"0", ev:"action",
      groups:Object.fromEntries(plats.map(p=>[p,true])),
      cases:Object.fromEntries(plats.map(p=>[p+":"+key,p===plats[0]]))});
  }
  const definition = () => current().definition;
  function detail() {
    const item = selected();
    return `<div class="tl-crumb"><button class="b sm ghost" data-act="tl-case-list">${icon("left","s")}用例</button>
      <span>/</span><span class="mono">${esc(tl.project)}</span><span>/</span>${esc(item.title)}</div>
      ${item.steps?.length ? tlSplitHtml(definition()) : '<div class="tl-gone">这条用例没有提供步骤明细</div>'}`;
  }
  function navigate(i) {
    current().top = $(".pg-body").scrollTop;
    open(Number(i));
    tlRender(".tl-tree, .tl-gone");
    $(".pg-body").scrollTop = 0;
  }
  function runDialog(saved, source, capture) {
    const item = structuredClone(saved);
    let consent = false;
    const enabled = () => (!item.testData || consent) && active(item).length && active(item).every(p=>!mobile.includes(p) || !issue(item,p));
    const {el,close} = overlay(`<section class="dialog lib-run-dialog" role="dialog" aria-modal="true" aria-labelledby="lib-run-title" aria-describedby="lib-run-case" tabindex="-1">
      <h3 id="lib-run-title">运行用例</h3><div class="sub" id="lib-run-case">${esc(item.title)}</div>
      <div class="lib-controls"></div>
      ${item.testData ? '<button class="lib-platform lib-consent" aria-pressed="false"><span></span>仅本次允许修改并恢复当前测试账号的数据</button>' : ""}
      <div class="foot"><button class="b" data-x="cancel">取消</button><button class="b primary" data-x="start">${icon("play","s")}开始运行</button></div>
    </section>`, "lib-layer", ()=>{closeMenu();source.focus({preventScroll:true});});
    const dialog = $(".dialog",el), rows = $(".lib-controls",dialog), startButton = $('[data-x=start]',dialog);
    const check = $(".lib-consent",dialog);
    if (check) check.onclick = () => {
      consent = !consent;
      check.setAttribute("aria-pressed",String(consent));
      $("span",check).innerHTML = consent ? icon("check","xs") : "";
      startButton.disabled = !enabled();
    };
    function paint(focus) {
      if (consent) check.click();
      rows.innerHTML = item.platforms.filter(p=>mobile.includes(p)).map(p=>{
        const on = active(item).includes(p), d = deviceFor(item,p);
        const reason = issue(item,p);
        const label = d ? esc(d.name) : "选择设备与应用";
        const note = d ? [d.physical ? "真机":"模拟器",item.target[p].app,reason].filter(Boolean).join(" · ") : "";
        return `<div class="lib-target">
          <button class="lib-platform" data-os="${p}" aria-pressed="${on}" ${item.platforms.length===1?"disabled":""}>
            <span>${on ? icon("check","xs") : ""}</span>${p}</button>
          <button class="lib-device" data-device="${p}" aria-haspopup="menu" ${on?"":"disabled"}>
            <span>${label}${note?`<small>${esc(note)}</small>`:""}</span>${icon("down","s")}</button>
        </div>`;
      }).join("");
      startButton.disabled = !enabled();
      if (focus) $(focus,dialog)?.focus({preventScroll:true});
    }
    function pick(p,anchor) {
      const devices = tl.devices.filter(d=>d.os.startsWith(p+" "));
      const entries = devices.flatMap(d=>(d.apps || ["DemoShop"]).map(app=>({
        label:d.name, desc:d.os+" · "+app, checked:item.target?.[p]?.device===d.id && item.target[p].app===app,
        disabled:!!problem(d), tail:problem(d), device:d.id, app
      })));
      if (!entries.some(e=>!e.disabled)) entries.push({label:"管理设备",icon:"sliders"});
      showMenu(anchor, [{header:p+" 设备与应用"},...entries], e => {
        if (!e.device) {close();return ACTIONS["tl-tab"]({k:"devices"});}
        item.target = {...item.target, [p]:{device:e.device,app:e.app}};
        paint(`[data-device="${p}"]`);
      },true,null,"lib-picker end");
    }
    rows.onclick = event => {
      const button = event.target.closest("button");
      if (!button) return;
      const {os,device} = button.dataset;
      if (device) {
        event.stopPropagation();
        if (button.classList.contains("open")) return closeMenu();
        return pick(device,button);
      }
      const prev = active(item);
      item.choice = item.platforms.filter(p=>p===os ? !prev.includes(p) : prev.includes(p));
      paint(`[data-os="${os}"]`);
    };
    dialog.onkeydown = e => {
      if (e.key!=="Tab") return;
      const buttons = [...dialog.querySelectorAll("button:not(:disabled)")];
      const at = buttons.indexOf(document.activeElement);
      e.preventDefault();
      buttons[at<0 ? (e.shiftKey?buttons.length-1:0) : (at+(e.shiftKey?-1:1)+buttons.length)%buttons.length].focus();
    };
    $('[data-x=cancel]',dialog).onclick = close;
    startButton.onclick = () => {
      if (!enabled()) return paint();
      const platforms = active(item);
      saved.choice = platforms;
      saved.target = item.target;
      close();
      const start = () => toast("模拟运行「"+item.title+"」 · "+platforms.join(" + "),{icon:"play"});
      const dev = platforms.map(p=>deviceFor(item,p)).find(d=>d && d.id===tl.captureActive);
      if (dev && !tl.netChecked) capture(dev,null,start);
      else start();
    };
    paint();
    dialog.focus({preventScroll:true});
  }
  const actions = capture => ({
    "tl-read-case": ({i}) => navigate(i),
    "tl-case-list": () => {
      tl.view = "runs"; tl.tab = "library";
      tlRender(`[data-act="tl-read-case"][data-i="${current().index}"]`);
      $(".pg-body").scrollTop = current().top;
    },
    "tl-quick-run": ({i},button) => runDialog(tlItems()[i],button,capture)
  });
  return {samples, scene, html, search, definition, detail, restore, actions};
})();
