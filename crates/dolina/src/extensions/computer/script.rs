use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rquickjs::{Context, Ctx, Function, Runtime};

use super::{Allow, BATCHABLE, Control, DriverCall, Result, Value, digest, json, note, result_text, short};

pub(super) const GUIDE: &str = r#"Only for a long run of actions whose targets are already known on one screen, such as many calculator keys. For navigation, dialogs and forms call the single-step tools instead: each returns the UI after it. Runs a single-app JavaScript generator body in isolated QuickJS. Put the initial read, known actions, and final check in ONE script when selectors can be resolved there; do not use a separate tool call just to read first. Write plain JS, no Markdown. Each yield performs an operation and resumes with its result. No filesystem, network, shell, imports, or persistence between scripts. A failed operation stops the script; completed actions are NOT rolled back. Return only useful verification data, not the entire state.

API:
- const state = yield pc.read({full:true}); // {text, window_id, window_ids, windows:[{window_id,elements:[{token,role,name,id,value}]}]}. window_ids includes all normal windows; windows contains only captured trees. Default read is a compact diff after the first read; full:true exposes current elements, screenshot:true attaches the window image for visual inspection. Tokens belong to that window's latest read.
- pc.find(state, {name:"7", role:"AXButton"}) returns one exact, unique live-snapshot token or throws. Match by name, role, id and/or window_id. Plan all independent targets before acting; never guess an element ID. If the tree lacks a visible target, request a screenshot and stop the script so you can inspect it.
- const state = yield pc.wait_for({find:{role:"AXTextArea"},exclude_windows:before.window_ids}); // bounded wait for one matching element in a different document. Omit exclude_windows for an update in the same window. Use find.value to check a value, or absent:{role:"AXRuler"} to wait for a known marker to disappear. Does not repeat actions.
- yield pc.click({element_token:token}); // or {window_id,x,y} using the visible screenshot
- yield pc.type_text({text:"hello"}); // or paste({text}) for multiline
- yield pc.press_key({key:"cmd+n"}); yield pc.select_menu({path:["格式","制作纯文本"]}); // use the app's actual labels
- scroll, drag, set_value, perform_secondary_action accept the same arguments as their single-step tools, without app or pid. A new read that changes the window requires fresh targets. The last state is returned with a screenshot automatically unless already captured. Use return for a small verification value.

Example: Calculator, clear and compute 12+7 in one call. Resolve targets on the actual current tree before clicking:
const state = yield pc.read({full:true});
const clear = state.windows.flatMap(w => w.elements).find(e => e.role === "AXButton" && ["AllClear","Clear"].includes(e.id));
if (!clear) throw new Error("No clear button in the current calculator mode");
const buttons = [clear.token, ...["One","Two","Add","Seven","Equals"].map(id => pc.find(state,{role:"AXButton",id}))];
for (const element_token of buttons) yield pc.click({element_token});
const final = yield pc.read({full:true,screenshot:true});
return final.text.split("\n").filter(line => line.includes("AXStaticText")).slice(0, 2);

Example: create a document, then wait for the actual editor before typing:
const before = yield pc.read();
yield pc.press_key({key:"cmd+n"});
const doc = yield pc.wait_for({find:{role:"AXTextArea"},exclude_windows:before.window_ids});
const editor = {role:"AXTextArea",window_id:doc.window_id};
yield pc.type_text({element_token:pc.find(doc,editor),text:"hello"});
// Use the localized Format menu path observed in this app when conversion is requested.
// If a format indicator changed, verify it directly in the new document; if a menu check
// is needed, read the opened menu and dismiss it inside the same script.
return (yield pc.read({window_id:doc.window_id,full:true,screenshot:true})).windows
    .flatMap(w => w.elements).find(e => e.role === "AXTextArea")?.value;

For a known search shortcut (for example cmd+f in WeChat), do the initial read, focus search, enter the search term and capture the result in the same script. Stop to visually identify ambiguous results. Keep recipient verification and the send boundary separate from searching; verify the resulting message before claiming delivery.
"#;

const MAX_SOURCE: usize = 12_000;
const MAX_FRAME: usize = 96 * 1024;
const MAX_RETURN: usize = 8_192;
const MAX_STEPS: usize = 24;
const MAX_SCRIPTS_PER_TURN: u32 = 10;
const JS_SLICE: Duration = Duration::from_millis(750);

const API: &str = r#"
const pc = (() => {
    const create = tool => (args = {}) => ({tool, args});
    function find(state, selector) {
        if (!selector || !["name", "role", "id"].some(key => typeof selector[key] === "string")) {
            throw new Error("pc.find requires name, role or id");
        }
        const matches = state.windows
            .filter(window => selector.window_id === undefined || window.window_id === selector.window_id)
            .flatMap(window => window.elements)
            .filter(element => ["name", "role", "id", "value"].every(key =>
                selector[key] === undefined || element[key] === selector[key]));
        if (matches.length !== 1) throw new Error("pc.find: " + matches.length + " matches; narrow the selector or read a screenshot");
        return matches[0].token;
    }
    return Object.freeze({
        read: create("read"), wait_for: create("wait_for"), find,
        click: create("click"), type_text: create("type_text"), paste: create("paste"),
        press_key: create("press_key"), scroll: create("scroll"), drag: create("drag"),
        set_value: create("set_value"), select_menu: create("select_menu"),
        perform_secondary_action: create("perform_secondary_action")
    });
})();
"#;

struct Observation {
    result: Value,
    screenshot: bool,
}

pub(super) fn add_tree_ids(elements: &mut Value, text: &str) {
    let Some(elements) = elements.as_array_mut() else { return };
    let ids: BTreeMap<u32, &str> = text.lines().filter_map(|line| {
        let (index, row) = line.trim_start().strip_prefix("- [")?.split_once("] ")?;
        let (_, tail) = row.rsplit_once(" [id=")?;
        let end = [" help=", " actions=", " enabled=", " custom_actions=", "]"].iter()
            .filter_map(|separator| tail.find(separator)).min()?;
        Some((index.parse().ok()?, &tail[..end]))
    }).collect();
    for row in elements {
        if row["identifier"].is_string() || row["id"].is_string() {
            continue;
        }
        let index = row["element_token"].as_str()
            .and_then(|token| token.rsplit_once(':')?.1.parse::<u32>().ok());
        if let Some(id) = index.and_then(|index| ids.get(&index)) {
            row["identifier"] = json!(id);
        }
    }
}

struct Runner<'a, 'driver, 'allow> {
    control: &'a mut Control,
    session: &'a str,
    app: super::App,
    pid: u64,
    driver: &'a mut DriverCall<'driver>,
    allow: &'a mut Allow<'allow>,
    latest: Option<Observation>,
    dirty: bool,
    sent: usize,
    completed: Vec<String>,
}

impl Control {
    pub(super) fn script(&mut self, session: &str, args: &Value, driver: &mut DriverCall<'_>, allow: &mut Allow<'_>) -> Result<Value> {
        let query = short(args, "app", 300).ok_or("请提供 app")?;
        let title = short(args, "title", 180).ok_or("请提供单行脚本标题")?;
        let code = args["code"].as_str().filter(|code| !code.trim().is_empty() && code.len() <= MAX_SOURCE)
            .ok_or("脚本为空或超过 12 KB")?;
        if self.script_runs >= MAX_SCRIPTS_PER_TURN {
            return Err("本轮脚本次数已用完；请根据最后一次结果告诉用户完成了什么、还卡在哪里".into());
        }
        self.script_runs += 1;
        let signature = format!("script {query} {}", digest(code.as_bytes()));
        let repeats = if self.last.as_deref() == Some(signature.as_str()) { self.repeats + 1 } else { 1 };
        if (repeats >= 3 && self.unchanged >= 2) || repeats >= 4 {
            return Err("同一段脚本已经执行多次；不要原样重试，根据最新界面调整或向用户说明卡点".into());
        }
        self.last = Some(signature);
        self.repeats = repeats;

        let js_deadline = Rc::new(Cell::new(Instant::now() + JS_SLICE));
        let interrupt = js_deadline.clone();
        let runtime = Runtime::new().map_err(|error| error.to_string())?;
        runtime.set_memory_limit(32 * 1024 * 1024);
        runtime.set_max_stack_size(512 * 1024);
        runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= interrupt.get())));
        let context = Context::full(&runtime).map_err(|error| error.to_string())?;
        context.with(|ctx| {
            ctx.eval::<(), _>("delete globalThis.Atomics; delete globalThis.SharedArrayBuffer;")
                .map_err(|_| "无法初始化电脑控制脚本环境")?;
            let init: Function = ctx.eval(format!("(function() {{ 'use strict'; {API}\nreturn (function* () {{\n{code}\n}})(); }})"))
                .map_err(|error| js_error(&ctx, error))?;
            let iterator: rquickjs::Object = init.call(()).map_err(|error| js_error(&ctx, error))?;
            let next: Function = iterator.get("next").map_err(|error| js_error(&ctx, error))?;
            let mut reply: rquickjs::Value = rquickjs::Value::new_undefined(ctx.clone());
            let mut runner = None;
            let mut host = Some((self, driver, allow));
            let execution = (|| -> Result<Option<String>> {
                for step in 0..=MAX_STEPS {
                    js_deadline.set(Instant::now() + JS_SLICE);
                    let frame: rquickjs::Object = next.call((rquickjs::function::This(iterator.clone()), reply))
                        .map_err(|error| js_error(&ctx, error))?;
                    let done: bool = frame.get("done").map_err(|error| js_error(&ctx, error))?;
                    let value: rquickjs::Value = frame.get("value").map_err(|error| js_error(&ctx, error))?;
                    let serial = ctx.json_stringify(value).map_err(|error| js_error(&ctx, error))?
                        .map(|text| text.to_string().map_err(|error| error.to_string())).transpose()?;
                    if done {
                        return match serial {
                            Some(text) if text.len() > MAX_RETURN => Err("脚本返回值超过 8 KB".into()),
                            other => Ok(other),
                        };
                    }
                    if step == MAX_STEPS {
                        return Err(format!("脚本达到 {MAX_STEPS} 步上限；后续步骤未执行"));
                    }
                    let frame: Value = serde_json::from_str(&serial.filter(|text| text.len() <= MAX_FRAME)
                        .ok_or("每次 yield 必须产生一个 pc 操作，且参数不超过 96 KiB")?)
                        .map_err(|_| "无效的 pc 操作")?;
                    let tool = frame["tool"].as_str().filter(|tool| matches!(*tool, "read" | "wait_for") || BATCHABLE.contains(tool))
                        .ok_or("脚本只允许 pc 接口列出的操作")?;
                    let step_args = frame["args"].as_object().ok_or("pc 操作需要对象参数")?;
                    if step_args.contains_key("app") || step_args.contains_key("pid") {
                        return Err("脚本只能操作顶层 app，不能指定其他应用或 pid".into());
                    }
                    if let Some((control, driver, allow)) = host.take() {
                        let (app, pid) = control.lookup(&query, driver)?;
                        runner = Some(Runner { control, session, app, pid, driver, allow, latest: None,
                            dirty: false, sent: 0, completed: Vec::new() });
                    }
                    let result = runner.as_mut().unwrap().step(tool, &frame["args"])
                        .map_err(|error| format!("第 {} 步 {tool}：{error}", step + 1))?;
                    let encoded = serde_json::to_vec(&result).map_err(|error| error.to_string())?;
                    if encoded.len() > 512 * 1024 {
                        return Err("界面数据过大，请用 query 缩小范围".into());
                    }
                    js_deadline.set(Instant::now() + JS_SLICE);
                    reply = ctx.json_parse(encoded).map_err(|error| js_error(&ctx, error))?;
                }
                unreachable!()
            })();
            match runner {
                Some(runner) => Ok(runner.finish(&title, execution)),
                None => Err(execution.err().unwrap_or_else(|| "脚本没有执行任何 pc 操作".into())),
            }
        })
    }
}

impl Runner<'_, '_, '_> {
    fn read(&mut self, args: &Value, screenshot: bool) -> Result<Value> {
        let mut options = args.clone();
        options["script_elements"] = json!(true);
        options["script_text_only"] = json!(!screenshot);
        let result = self.control.app_state(self.session, self.app.clone(), self.pid, args["window_id"].as_u64(),
            &options, self.driver, self.allow)?;
        let text = result_text(&result);
        if result["isError"] == true {
            return Err(text);
        }
        let state = &result["structuredContent"];
        self.pid = state["pid"].as_u64().unwrap_or(self.pid);
        let window_ids = state["window_ids"].as_array().cloned().unwrap_or_default();
        let windows: Vec<Value> = state["windows"].as_array().into_iter().flatten().map(|window| {
            let elements: Vec<Value> = window["elements"].as_array().into_iter().flatten().filter_map(|row| {
                let token = row["element_token"].as_str()?;
                Some(json!({"token":token,"role":row["role"],"name":row["label"],"id":row.get("identifier").unwrap_or(&row["id"]),
                    "value":row["value"]}))
            }).collect();
            json!({"window_id":window["window_id"],"elements":elements})
        }).collect();
        self.latest = Some(Observation { result, screenshot });
        self.dirty = false;
        let window = self.latest.as_ref().unwrap().result["structuredContent"]["window_id"].clone();
        Ok(json!({"text":text,"window_id":window,"window_ids":window_ids,"windows":windows}))
    }

    fn step(&mut self, tool: &str, args: &Value) -> Result<Value> {
        match tool {
            "read" => self.read(args, args["screenshot"] == true),
            "wait_for" => {
                let selector = &args["find"];
                let absent = &args["absent"];
                let valid_selector = |selector: &Value| ["role", "name", "id"].iter().any(|key| selector[key].is_string());
                if !valid_selector(selector) || (!absent.is_null() && !valid_selector(absent)) {
                    return Err("wait_for 的 find／absent 需要 name、role 或 id".into());
                }
                let exclude = args["exclude_windows"].as_array().map(Vec::as_slice).unwrap_or_default();
                for delay in [0, 100, 200, 400] {
                    if !cfg!(test) && delay > 0 {
                        std::thread::sleep(Duration::from_millis(delay));
                    }
                    let state = self.read(&json!({"full":true,"window_id":args["window_id"]}), false)?;
                    let count = |selector: &Value| state["windows"].as_array().into_iter().flatten()
                        .filter(|window| !exclude.contains(&window["window_id"]) &&
                            (selector["window_id"].is_null() || window["window_id"] == selector["window_id"]))
                        .flat_map(|window| window["elements"].as_array().into_iter().flatten())
                        .filter(|row| ["role", "name", "id", "value"].iter().all(|key| selector[key].is_null() || row[key] == selector[key]))
                        .count();
                    match count(selector) {
                        1 if absent.is_null() || count(absent) == 0 => return Ok(state),
                        0 | 1 => {}
                        _ => return Err("找到多个匹配元素，请缩小 wait_for 条件".into()),
                    }
                }
                Err("等待界面变化超时；没有找到指定元素，不要重复刚才的操作".into())
            }
            _ => {
                if self.pid == 0 {
                    return Err("应用还没打开；先 yield pc.read()".into());
                }
                if let Some(token) = args["element_token"].as_str() {
                    let belongs = token.rsplit_once(':').and_then(|(id, _)| self.control.snapshots.get(id))
                        .is_some_and(|(pid, win)| *pid == self.pid && args["window_id"].as_u64().is_none_or(|id| id == *win));
                    if !belongs {
                        return Err("元素不属于这个应用的当前窗口快照；请重新读取".into());
                    }
                }
                let mut args = args.clone();
                args["pid"] = json!(self.pid);
                self.sent += 1;
                let (result, _) = self.control.act(self.session, tool, &args, self.driver, self.allow, false)?;
                self.dirty = true;
                if result["isError"] == true {
                    return Err(result_text(&result));
                }
                self.completed.push(format!("{tool}{}", action_detail(tool, &args)));
                Ok(json!({"ok":true}))
            }
        }
    }

    fn finish(mut self, title: &str, execution: Result<Option<String>>) -> Value {
        let mut failure = execution.as_ref().err().cloned();
        if failure.is_none() && (self.dirty || self.latest.as_ref().is_none_or(|latest| !latest.screenshot)) {
            if let Err(error) = self.read(&json!({}), true) {
                failure = Some(format!("未能核验最终界面：{error}"));
            }
        }
        let mut heading = format!("「{title}」：已完成 {} 个动作。", self.completed.len());
        if !self.completed.is_empty() {
            heading.push_str("\n");
            heading.push_str(&self.completed.join(" → "));
        }
        if let Some(error) = &failure {
            heading.push_str(&format!("\n已停止：{error}。后续动作未执行。"));
        } else if let Ok(Some(value)) = &execution {
            heading.push_str(&format!("\n脚本返回：{value}"));
        }
        if self.dirty || (failure.is_some() && self.sent > self.completed.len()) {
            heading.push_str("\n下面仅是最后一次已观测的界面，不代表失败动作已生效。");
        }
        let mut content = vec![note(heading)];
        if let Some(mut observation) = self.latest
            && let Some(blocks) = observation.result["content"].as_array_mut()
        {
            content.append(blocks);
        }
        json!({"content":content,"isError":failure.is_some()})
    }
}

fn action_detail(tool: &str, args: &Value) -> String {
    match tool {
        "press_key" => short(args, "key", 32).map(|key| format!("({key})")).unwrap_or_default(),
        "select_menu" => args["path"].as_array().map(|path| format!("({})",
            path.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" › "))).unwrap_or_default(),
        _ => String::new(),
    }
}

fn js_error(ctx: &Ctx<'_>, error: rquickjs::Error) -> String {
    if error.is_exception() {
        let exception = ctx.catch();
        if let Some(exception) = exception.as_exception()
            && let Some(message) = exception.message()
        {
            return format!("JavaScript：{}", message.chars().take(300).collect::<String>());
        }
    }
    format!("JavaScript 执行失败（代码无效、超时或内存不足）：{error}")
}
