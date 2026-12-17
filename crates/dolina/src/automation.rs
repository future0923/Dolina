use std::{io, path::{Path, PathBuf}, time::{Duration, Instant}};

use agent_core::{Activity, ChatOption, ConversationId, DriverOptions, ItemKind, Launch, Level, PermissionMode, StageRunner, ToolStatus, UserMessage};
use chrono::{DateTime, Datelike, Days, Local, NaiveTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::agents::AgentKind;
pub(crate) use crate::plugins::worker::points::Point;

pub const POLL: Duration = Duration::from_secs(2);
pub(crate) const LATE_MS: u64 = 10_000;
pub const DAY_NAMES: [&str; 7] = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];

// A service call can outlive the UI's first few frames. Ask the runner to yield,
// but never sleep on the GPUI thread. Only the lock owner may load a journal.
pub fn foreground_lease(dir: &Path) -> io::Result<std::fs::File> {
    match lease(dir) {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            let resume = dir.join("automation.resume");
            if dir.join("automation.runner").is_file() && !resume.exists() {
                std::fs::write(resume, b"resume")?;
            }
            Err(e)
        }
        result => result,
    }
}

fn background_enabled(plan: &Plan) -> bool {
    plan.enabled && plan.repeat != Repeat::Plugin && plan.after.is_none() &&
        plan.job.as_ref().is_some_and(|job| job.approved && job.background && job.project == plan.project)
}

fn background_run(run: &Run) -> bool {
    run.status == RunStatus::Running && run.job.as_ref().is_some_and(|j| {
        j.binding.approved && j.binding.background && j.plan == run.task && j.after.is_none()
    })
}

const HANDOFF: &str = "DOLINA_AUTOMATION_HANDOFF_MS";

pub fn handoff(dir: &Path) {
    use std::process::{Command, Stdio};
    if !Journal::load(dir).is_ok_and(|j| j.plans.iter().any(background_enabled) || j.runs.iter().any(background_run)) {
        return;
    }
    if let Ok(program) = std::env::current_exe() {
        // Cover the last foreground poll, including a slot reached while the new
        // process is starting. Previously recorded slots are always excluded.
        let from = agent_core::now_ms().saturating_sub(POLL.as_millis() as u64);
        if let Err(error) = Command::new(program).arg("--automation-runner")
            .env("DOLINA_DATA_DIR", dir).env(HANDOFF, from.to_string())
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            log::warn!("无法启动后台调度：{error}");
        }
    }
}

pub fn runner(dir: &Path) -> io::Result<()> {
    let start = Instant::now();
    let _lock = loop {
        match lease(dir) {
            Ok(lock) => break lock,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && start.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(e),
        }
    };
    let marker = dir.join("automation.runner");
    let resume = dir.join("automation.resume");
    let _ = std::fs::remove_file(&resume);
    std::fs::write(&marker, std::process::id().to_string())?;
    let now = agent_core::now_ms();
    let previous = std::env::var(HANDOFF).ok().and_then(|s| s.parse().ok())
        .filter(|at| *at <= now && now - *at <= LATE_MS).unwrap_or(now);
    let result = background_loop(dir, &resume, previous);
    let _ = std::fs::remove_file(marker);
    let _ = std::fs::remove_file(resume);
    result
}

fn background_loop(dir: &Path, resume: &Path, mut previous: u64) -> io::Result<()> {
    let mut journal = Journal::load(dir)?;
    while !resume.exists() && crate::plugins::is_active(dir, crate::plugins::worker::points::AUTOMATION) {
        let now = agent_core::now_ms();
        let active = journal.plans.iter().any(background_enabled);
        let due = journal.due_since(previous, now, now.saturating_sub(previous) <= LATE_MS);
        previous = now;
        let mut pending = Vec::new();
        let before = journal.runs.len();
        for (plan, at, live) in due.into_iter().filter(|(p, _, _)| background_enabled(p)) {
            if let Some(job) = journal.register_plugin(&plan, at, live) {
                pending.push(job.request);
            }
        }
        if before != journal.runs.len() {
            journal.save(dir)?;
        }
        let mut running = false;
        for i in 0..journal.runs.len() {
            if resume.exists() { break; }
            let run = &journal.runs[i];
            if !background_run(run) { continue; }
            let mut job = run.job.clone().unwrap();
            running = true;
            if now.saturating_sub(job.started) > 6 * 3600 * 1000 { job.cancel = true; }
            let reply = job.step(dir, pending.contains(&job.request));
            let before = serde_json::to_value(&journal.runs[i])?;
            journal.runs[i].apply(reply);
            if before != serde_json::to_value(&journal.runs[i])? {
                journal.pause_invalid(i);
                journal.save(dir)?;
            }
        }
        if !active && !running { break; }
        for _ in 0..20 {
            if resume.exists() { break; }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    if resume.exists() {
        // A foreground-only plan may not catch up during a background handover.
        journal.background_checked = Some(previous);
        journal.save(dir)?;
    }
    Ok(())
}

pub fn lease(dir: &Path) -> io::Result<std::fs::File> {
    std::fs::create_dir_all(dir)?;
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("automation.lock"))?;
    file.try_lock().map_err(|e| match e {
        std::fs::TryLockError::WouldBlock => io::Error::new(io::ErrorKind::WouldBlock, "此数据目录已有自动化调度实例"),
        std::fs::TryLockError::Error(e) => e,
    })?;
    Ok(file)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum Repeat {
    Daily,
    #[default]
    Weekdays,
    Weekly,
    /// A plugin's `automationTriggers` entry decides; see [`Plan::trigger`].
    Plugin,
}

impl Repeat {
    pub fn label(self) -> &'static str {
        match self { Self::Daily => "每天", Self::Weekdays => "工作日", Self::Weekly => "每周", Self::Plugin => "由插件触发" }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    pub id: u64,
    pub name: String,
    pub project: PathBuf,
    pub agent: String,
    /// An existing task stays bound to its original billing source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_route: Option<crate::model_config::Route>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub job: Option<crate::extensions::jobs::Binding>,
    pub repeat: Repeat,
    pub weekday: u8,
    pub time: NaiveTime,
    pub prompt: String,
    pub enabled: bool,
    pub since: u64,
    /// The plugin trigger of a [`Repeat::Plugin`] plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<Point>,
    /// A plugin action handed the result after each run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Point>,
}

impl Plan {
    pub fn schedule(&self) -> String {
        let day = if self.repeat == Repeat::Weekly { format!(" · {}", DAY_NAMES[self.weekday.min(6) as usize]) } else { String::new() };
        format!("{}{day} · {}", self.repeat.label(), self.time.format("%H:%M"))
    }

    pub fn next_label(&self, now: u64) -> String {
        let Some(local) = local_at(now) else { return self.schedule(); };
        let Some(next) = self.occurrences(&local, 14).find(|at| stamp(at) > now) else { return self.schedule(); };
        let ahead = (next.date_naive() - local.date_naive()).num_days();
        let day = match ahead {
            0 => "今天", 1 => "明天", _ => DAY_NAMES[next.weekday().num_days_from_monday() as usize],
        };
        let week = if ahead >= 7 { format!(" · {}", next.format("%m-%d")) } else { String::new() };
        format!("下次：{day} {}{week}", next.format("%H:%M"))
    }

    fn occurrences<'a>(&'a self, from: &'a DateTime<Local>, days: u64) -> impl Iterator<Item = DateTime<Local>> + 'a {
        let timed = self.repeat != Repeat::Plugin;
        (0..=days).filter(move |_| timed).filter_map(move |offset| {
            let date = from.date_naive().checked_add_days(Days::new(offset))?;
            let day = date.weekday().num_days_from_monday() as u8;
            if self.repeat == Repeat::Weekdays && day >= 5 || self.repeat == Repeat::Weekly && day != self.weekday {
                return None;
            }
            Local.from_local_datetime(&date.and_time(self.time)).earliest()
        })
    }
}

fn local_at(at: u64) -> Option<DateTime<Local>> {
    DateTime::<Utc>::from_timestamp_millis(at.try_into().ok()?).map(|time| time.with_timezone(&Local))
}
fn stamp(time: &DateTime<Local>) -> u64 { time.timestamp_millis().max(0) as u64 }
/// The one-line excerpt a run record keeps of the agent's reply.
pub fn preview(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = text.chars();
    let preview: String = chars.by_ref().take(140).collect();
    if chars.next().is_some() { format!("{preview}…") } else { preview }
}

pub fn format_time(at: u64) -> String {
    local_at(at).map_or_else(|| "—".into(), |time| time.format("%m-%d %H:%M").to_string())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum RunStatus { Running, Complete, Failed, Skipped, Cancelled }

impl RunStatus {
    pub fn label(self) -> &'static str {
        match self { Self::Running => "正在运行…", Self::Complete => "已完成", Self::Failed => "运行失败", Self::Skipped => "已跳过", Self::Cancelled => "已取消" }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Run {
    pub task: u64,
    pub at: u64,
    pub manual: bool,
    pub status: RunStatus,
    pub detail: String,
    pub chat: Option<ConversationId>,
    pub handled: bool,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub job: Option<crate::extensions::jobs::Execution>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Journal {
    pub plans: Vec<Plan>,
    pub runs: Vec<Run>,
    pub sequence: u64,
    pub checked: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_checked: Option<u64>,
}

impl Run {
    pub(crate) fn plugin(plan:&Plan,at:u64,manual:bool)->Option<Self>{
        let binding=plan.job.clone()?;
        if !binding.approved {return None}
        let job=crate::extensions::jobs::Execution::new(binding,plan.id,at,manual,plan.after.clone());
        Some(Self{task:plan.id,at,manual,status:RunStatus::Running,detail:"正在启动…".into(),chat:None,handled:false,job:Some(job)})
    }

    pub(crate) fn apply(&mut self,result:Result<crate::extensions::jobs::Receipt,String>){
        let Some(job)=self.job.as_mut() else{return};
        match result {
            Ok(receipt)=>{
                if let Some(handle)=receipt.handle {job.handle=Some(handle);}
                if let Some(cursor)=receipt.cursor {job.cursor=cursor;}
                job.counts=receipt.counts.into_iter().take(32).collect();
                self.status=match receipt.state.as_str(){
                    "passed"=>RunStatus::Complete,
                    "cancelled"=>RunStatus::Cancelled,
                    "failed"|"error"|"interrupted"|"missing"=>RunStatus::Failed,
                    _=>RunStatus::Running
                };
                job.report=receipt.report.filter(|id|Some(id)==job.handle.as_ref());
                let detail=match receipt.state.as_str(){
                    "missing"=>"未找到已提交的任务，未自动重试",
                    "queued"=>"等待执行","building"=>"正在构建","cancelling"=>"正在取消…",
                    _=>self.status.label()
                };
                self.detail=preview(receipt.summary.as_deref().unwrap_or(detail));
            }
            Err(error)=>{
                self.detail=format!("待核对 · {}",preview(&error));
                if error.starts_with("计划已暂停") || agent_core::now_ms().saturating_sub(job.started)>86_400_000 {self.status=RunStatus::Failed;}
            }
        }
    }
}

impl Journal {
    pub fn load(dir: &Path) -> io::Result<Self> {
        match std::fs::read(dir.join("automations.json")) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut file, self)?;
        file.as_file().sync_all()?;
        file.persist(dir.join("automations.json"))?;
        Ok(())
    }

    pub fn pause_invalid(&mut self,index:usize){
        let run=&self.runs[index];
        // A failed request from a previous installation must not disarm a
        // replacement the user has already approved under the same plan ID.
        if run.status==RunStatus::Failed && let Some(job)=run.job.as_ref().filter(|job|job.handle.is_none())
            && let Some(plan)=self.plans.iter_mut().find(|plan|plan.id==run.task)
            && let Some(binding)=&mut plan.job && *binding==job.binding {
            plan.enabled=false;
            binding.approved=false;
        }
    }

    pub fn import_drafts(&mut self,dir:&Path)->Vec<PathBuf>{
        let mut loaded=vec![];
        for file in std::fs::read_dir(dir.join("schedule-drafts")).into_iter().flatten().flatten().take(64) {
            let path=file.path();
            if path.extension().is_none_or(|ext|ext!="json") || !file.file_type().is_ok_and(|t|t.is_file()) || !file.metadata().is_ok_and(|m|m.len()<=131072){continue}
            let Some(mut plan)=std::fs::read(&path).ok().and_then(|bytes|serde_json::from_slice::<Plan>(&bytes).ok()) else{continue};
            let Some(binding)=plan.job.as_mut() else{continue};
            if binding.project!=plan.project || plan.repeat==Repeat::Plugin {continue}
            plan.enabled=false;
            plan.trigger=None;
            plan.after=None;
            plan.agent="plugin".into();
            plan.prompt.clear();
            binding.approved=false;
            binding.background=false;
            binding.diagnose=None;
            loaded.push(path);
            if self.plans.iter().any(|p|p.since==plan.since && p.name==plan.name && p.job==plan.job){continue}
            self.sequence+=1;
            plan.id=self.sequence;
            self.plans.insert(0,plan);
        }
        loaded
    }

    pub fn running(&self, id: u64) -> bool {
        self.runs.iter().any(|run| run.task == id && run.status == RunStatus::Running)
    }

    // Both schedulers reserve exactly the same slot and request before starting a provider.
    pub fn register_plugin(&mut self, plan: &Plan, at: u64, live: bool) -> Option<crate::extensions::jobs::Execution> {
        if !plan.enabled || self.runs.iter().any(|r| r.task == plan.id && !r.manual && r.at == at) {
            return None;
        }
        let mut run = Run::plugin(plan, at, false)?;
        if !live || self.running(plan.id) {
            run.status = RunStatus::Skipped;
            run.detail = if live { "上一次运行尚未结束；不补跑。" } else { "到点时应用未运行、电脑休眠或调度不可用；不补跑。" }.into();
            run.job = None;
        }
        let job = run.job.clone();
        self.runs.push(run);
        job
    }

    pub fn due(&self, now: u64, live: bool) -> Vec<(Plan, u64, bool)> {
        self.due_since(self.checked, now, live)
    }

    pub fn foreground_due(&mut self, now: u64, live: bool) -> Vec<(Plan, u64, bool)> {
        let previous = self.background_checked.take()
            .filter(|t| *t <= now && now - *t <= LATE_MS);
        let mut due = self.due(now, live);
        if let Some(previous) = previous {
            for (plan, at, on_time) in &mut due {
                if *at > previous && background_enabled(plan) { *on_time = true; }
            }
        }
        due
    }

    fn due_since(&self, checked: u64, now: u64, live: bool) -> Vec<(Plan, u64, bool)> {
        let mut due = Vec::new();
        for plan in self.plans.iter().filter(|plan| plan.enabled && plan.job.as_ref().is_none_or(|job|job.approved)) {
            let since = checked.max(plan.since);
            if since >= now { continue; }
            let (Some(start), Some(end)) = (local_at(since), local_at(now)) else { continue; };
            let days = (end.date_naive() - start.date_naive()).num_days().max(0) as u64;
            for at in plan.occurrences(&start, days).map(|at| stamp(&at)).filter(|at| *at > since && *at <= now) {
                if self.runs.iter().any(|run| run.task == plan.id && !run.manual && run.at == at) { continue; }
                due.push((plan.clone(), at, live && now.saturating_sub(checked) <= LATE_MS));
            }
        }
        due.sort_by_key(|(_, at, _)| *at);
        due
    }
}

fn isolated_codex() -> Result<tempfile::TempDir, String> {
    let source = crate::model_config::Paths::detect().codex;
    let home = tempfile::tempdir().map_err(|error| error.to_string())?;
    let config = match std::fs::read_to_string(source.join("config.toml")) {
        Ok(contents) => contents.parse::<toml_edit::DocumentMut>().map_err(|error| format!("Codex 配置无法解析（{}）", error.message()))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Default::default(),
        Err(error) => return Err(format!("无法读取 Codex 配置：{error}")),
    };
    let mut filtered = toml_edit::DocumentMut::new();
    for key in ["model", "model_provider", "model_reasoning_effort", "openai_base_url", "chatgpt_base_url", "cli_auth_credentials_store"] {
        if let Some(item) = config.get(key) { filtered[key] = item.clone(); }
    }
    if let Some(provider) = config.get("model_provider").and_then(toml_edit::Item::as_str)
        && let Some(settings) = config.get("model_providers").and_then(|providers| providers.get(provider))
    {
        for key in ["name", "base_url", "env_key", "env_key_instructions", "http_headers", "env_http_headers", "query_params", "wire_api", "requires_openai_auth", "supports_websockets"] {
            if let Some(item) = settings.get(key) { filtered["model_providers"][provider][key] = item.clone(); }
        }
    }
    std::fs::write(home.path().join("config.toml"), filtered.to_string()).map_err(|error| error.to_string())?;
    match std::fs::copy(source.join("auth.json"), home.path().join("auth.json")) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("无法读取 Codex 凭据：{error}")),
    }
    Ok(home)
}

pub struct Execution {
    pub agent: AgentKind,
    pub program: PathBuf,
    pub plan: Plan,
    pub chat: ConversationId,
    pub model: Option<agent_core::ModelInfo>,
}

pub async fn execute(run: Execution, executor: gpui_kit::BackgroundExecutor) -> Result<String, String> {
    let mode = PermissionMode::ReadOnly;
    let adapter = run.agent.adapter();
    let mut launch = Launch { cwd: run.plan.project, mode, extra_dirs: vec![], resume: None, extensions: Default::default() };
    launch.extensions.persistence = agent_core::SessionPersistence::Ephemeral;
    let injected = run.model.as_ref().is_some_and(|m| m.provider.starts_with("pg-"));
    if let Some(m) = run.model.as_ref().filter(|_| injected) {
        let paths = crate::model_config::Paths::detect();
        let mut catalog = crate::model_config::read(&paths);
        // A scheduled run cannot switch models. It needs only the selected key.
        catalog.providers.retain(|p| m.provider.strip_prefix("pg-") == Some(p.id.as_str()));
        launch.extensions.model_injection = Some(catalog.inject(&paths, run.agent, m)?);
    }
    let _bridges = crate::model_config::bridge::prepare(run.agent, &mut launch.extensions.model_injection)?;
    let mut spawn = adapter.command(&run.program, &launch);
    let mut isolated = None;
    match run.agent {
        AgentKind::Pi => {
            let extension = spawn.args.windows(2).find(|args| args[0] == "--extension").map(|args| args[1].clone());
            spawn.args = ["--mode", "rpc", "--no-session", "--no-extensions", "--no-mcp",
                "--no-skills", "--no-approve", "--tools", "read,grep,find,ls"].map(str::to_owned).to_vec();
            if injected {
                spawn.args.extend(["--extension".into(), extension.ok_or("Pi 模型扩展不可用")?]);
            }
            if let Some(model) = &run.model {
                spawn.args.extend(["--provider".into(), model.provider.clone(), "--model".into(), model.id.clone()]);
            }
        }
        AgentKind::Codex => {
            let home = if injected { tempfile::tempdir().map_err(|e| e.to_string())? } else { isolated_codex()? };
            spawn.env.push(("CODEX_HOME".into(), home.path().to_string_lossy().into_owned()));
            for feature in ["hooks", "plugins", "remote_plugin", "multi_agent", "multi_agent_v2", "skill_mcp_dependency_install"] {
                spawn.args.extend(["--disable".into(), feature.into()]);
            }
            spawn.args.extend(["-c".into(), "web_search=\"disabled\"".into(), "-c".into(), "allow_login_shell=false".into()]);
            isolated = Some(home);
        }
        _ => return Err("此智能体不支持只读自动化".into()),
    }
    let log = crate::store::conversation_store().stages(run.chat);
    let mut runner = StageRunner::new(adapter.create_driver(DriverOptions { title: Some(run.plan.name), resume: None, mode }), Some(log));
    runner.note(Level::Info, "由自动化运行 · 只读".into());
    if runner.log_path().is_none() { return Err("无法保存运行对话".into()); }
    let output = runner.start_with_launch(&spawn, &launch).map_err(|error| format!("无法启动智能体：{error}"))?;
    let started = Instant::now();
    let mut sent = false;
    let mut finished = false;
    let result = 'running: loop {
        for _ in 0..256 {
            let Ok(frame) = output.try_recv() else { break; };
            runner.receive(frame);
            let driver = runner.driver();
            if driver.state().mode != mode { break 'running Err("智能体未保持只读权限，本次已停止。".into()); }
            if let Some(detail) = driver.items().iter().find_map(|item| match &item.kind {
                ItemKind::Question(_) => Some("智能体需要人工输入，本次已停止。".into()),
                ItemKind::Tool(tool) if tool.approval_request.is_some() || tool.status == ToolStatus::Denied
                    || (run.agent == AgentKind::Pi && !matches!(tool.name.as_str(), "read" | "grep" | "find" | "ls"))
                    || (run.agent == AgentKind::Codex && matches!(tool.name.as_str(), "fileChange" | "mcpToolCall")) =>
                    Some("需要额外权限，只读运行已停止；没有自动授权或重试。".into()),
                ItemKind::Notice { level: Level::Error, text } => Some(text.clone()),
                _ => None,
            }) { break 'running Err(detail); }
            finished |= runner.driver_mut().take_signals().into_iter().any(|signal| matches!(signal, agent_core::Signal::Finished));
        }
        let driver = runner.driver();
        if let Some(error) = driver.startup_error() { break Err(error.into()); }
        if !runner.has_process() { break Err("智能体在完成前退出，没有自动重试。".into()); }
        if started.elapsed() > Duration::from_secs(if sent { 600 } else { 30 }) {
            break Err("运行超时，没有自动重试。".into());
        }
        if !sent && driver.ready() {
            if run.agent == AgentKind::Codex && let Some(mut model) = run.model.clone() {
                if injected {model.provider = "dolina".into();}
                if let Err(error) = runner.set_option(ChatOption::Model(model)) { break Err(error.to_string()); }
            }
            let prompt = format!("这是 Dolina 的定时只读任务。仅为完成任务读取项目；不要修改任何文件、运行会产生写入的命令、申请额外权限或要求人工输入。只返回结果。\n\n{}", run.plan.prompt);
            if let Err(error) = runner.send(&UserMessage { text: prompt, ..Default::default() }) { break Err(error.to_string()); }
            sent = true;
        } else if sent && finished && driver.activity() == Activity::Idle {
            let reply = driver.items().iter().rev().find_map(|item| match &item.kind {
                ItemKind::Assistant { text, .. } if !text.trim().is_empty() => Some(text.trim().to_owned()),
                _ => None,
            });
            break reply.ok_or_else(|| "智能体没有返回结果。".into());
        }
        executor.timer(Duration::from_millis(35)).await;
    };
    if let Some(process) = runner.release() {
        executor.spawn(async move { process.shutdown(Duration::from_secs(1)); }).await;
    }
    drop(isolated);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: u32, hour: u32, minute: u32) -> u64 {
        stamp(&Local.with_ymd_and_hms(2026, 12, day, hour, minute, 0).unwrap())
    }

    fn plan(repeat: Repeat) -> Plan {
        Plan { model_route:None,job:None,id: 1, name: "测试".into(), project: "/tmp".into(), agent: "pi".into(), repeat,
            weekday: 4, time: NaiveTime::from_hms_opt(9, 30, 0).unwrap(), prompt: "只读".into(),
            enabled: true, since: at(3, 8, 0), trigger: None, after: None }
    }

    #[test]
    fn due_is_local_and_does_not_catch_up_after_restart_or_sleep() {
        let friday = at(4, 9, 30);
        let monday = at(7, 9, 30);
        let mut index = Journal { plans: vec![plan(Repeat::Weekdays)], checked: friday - 1000, ..Default::default() };
        assert_eq!(index.due(friday, true).iter().map(|(_, at, live)| (*at, *live)).collect::<Vec<_>>(), [(friday, true)]);
        assert!(!index.due(friday, false)[0].2);
        assert_eq!(index.due(monday, true).iter().map(|(_, at, live)| (*at, *live)).collect::<Vec<_>>(), [(friday, false), (monday, false)]);
        index.checked = friday;
        assert!(index.due(at(6, 12, 0), true).is_empty());
        assert_eq!(index.plans[0].next_label(at(5, 8, 0)), "下次：周一 09:30");
    }

    #[test]
    fn enable_edit_pause_and_duplicate_slots_do_not_backfill() {
        let friday = at(4, 9, 30);
        let mut task = plan(Repeat::Weekly);
        task.since = friday;
        let mut index = Journal { plans: vec![task], checked: friday - 1000, ..Default::default() };
        assert!(index.due(friday, true).is_empty());
        let next_friday = at(11, 9, 30);
        assert_eq!(index.due(next_friday, false).len(), 1);
        index.runs.push(Run { job:None,task: 1, at: next_friday, manual: false, status: RunStatus::Skipped,
            detail: "应用未运行".into(), chat: None, handled: false });
        assert!(index.due(next_friday, true).is_empty());
        index.plans[0].enabled = false;
        assert!(index.due(at(18, 10, 0), true).is_empty());
    }

    fn plugin_plan(id: u64, background: bool) -> Plan {
        let mut plan = plan(Repeat::Daily);
        plan.id = id;
        plan.agent = "plugin".into();
        plan.job = Some(serde_json::from_value(serde_json::json!({
            "plugin":"example.check", "label":"check", "project":plan.project, "dirs":[plan.project],
            "snapshot":"/tmp/fixture", "digest":"digest", "input":{}, "scope":"local",
            "approved":true, "background":background,
            "job":{"id":"check","version":1,"title":"check","schedule":true,
                "provider":{"kind":"worker"}, "input":{"type":"object","additionalProperties":false,"properties":{}}}
        })).unwrap());
        plan
    }

    #[test]
    fn automation_takeover_covers_only_recent_background_slots() {
        let at = at(4, 9, 30);
        let mut journal = Journal {
            checked: at - 60_000, background_checked: Some(at - 500),
            plans: vec![plugin_plan(1, true), plugin_plan(2, false), plan(Repeat::Daily)],
            ..Default::default()
        };
        journal.plans[2].id = 3;
        let due = journal.foreground_due(at + 500, false);
        assert_eq!(due.iter().map(|(p, _, live)| (p.id, *live)).collect::<Vec<_>>(),
            [(1, true), (2, false), (3, false)]);
        assert!(journal.background_checked.is_none());
        journal.background_checked = Some(at - 10_001);
        assert!(journal.foreground_due(at + 500, false).iter().all(|r| !r.2));
        assert!(journal.due_since(at - 1, at + 500, true)[0].2);
    }

    #[test]
    fn automation_reserves_slots_once_across_restart_and_skips_overlap() {
        let folder = tempfile::tempdir().unwrap();
        let slot = at(4, 9, 30);
        let plan = plugin_plan(42, true);
        let mut journal = Journal { plans: vec![plan.clone()], ..Default::default() };
        let job = journal.register_plugin(&plan, slot, true).unwrap();
        assert_eq!(job.request, format!("p42_{slot}"));
        journal.save(folder.path()).unwrap();
        let mut journal = Journal::load(folder.path()).unwrap();
        assert!(journal.register_plugin(&plan, slot, true).is_none());
        assert!(journal.due_since(slot - 1000, slot + 1000, true).is_empty());
        assert!(journal.register_plugin(&plan, at(5, 9, 30), true).is_none());
        assert_eq!(journal.runs.len(), 2);
        assert_eq!(journal.runs[1].status, RunStatus::Skipped);
        assert!(journal.runs[1].job.is_none());
        assert!(background_run(&journal.runs[0]));
        journal.runs[0].apply(Ok(serde_json::from_value(serde_json::json!({
            "handle":"saved","state":"passed","report":"saved","cursor":7
        })).unwrap()));
        assert!(!background_run(&journal.runs[0]));
        assert_eq!(journal.runs[0].job.as_ref().unwrap().report.as_deref(), Some("saved"));
        assert!(journal.register_plugin(&plan, slot, true).is_none());
        assert!(journal.register_plugin(&plan, at(6, 9, 30), true).is_some());
        let mut unapproved = plugin_plan(43, true);
        unapproved.job.as_mut().unwrap().approved = false;
        assert!(!background_enabled(&unapproved));
        assert!(journal.register_plugin(&unapproved, slot, true).is_none());
    }

    #[test]
    fn automation_runner_yields_without_blocking_foreground() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path();
        let mut future = plugin_plan(2, true);
        future.since = u64::MAX;
        Journal { plans: vec![future], ..Default::default() }.save(dir).unwrap();
        let owned = dir.to_owned();
        let runner = std::thread::spawn(move || runner(&owned));
        let limit = Instant::now() + Duration::from_secs(5);
        while !dir.join("automation.runner").exists() {
            assert!(Instant::now() < limit);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(foreground_lease(dir).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        runner.join().unwrap().unwrap();
        let _owner = foreground_lease(dir).unwrap();
        assert!(!dir.join("automation.runner").exists());
        assert!(!dir.join("automation.resume").exists());
        assert!(Journal::load(dir).unwrap().background_checked.is_some());
    }

    #[test]
    fn journal_survives_reopen_and_grants_one_scheduler_lease() {
        let folder = tempfile::tempdir().unwrap();
        let journal = Journal { plans: vec![plan(Repeat::Daily)], sequence: 1, checked: at(3, 12, 0), ..Default::default() };
        let owner = lease(folder.path()).unwrap();
        assert!(lease(folder.path()).is_err());
        journal.save(folder.path()).unwrap();
        let read = Journal::load(folder.path()).unwrap();
        assert_eq!(read.plans[0].name, "测试");
        assert_eq!(read.checked, journal.checked);
        drop(owner);
        assert!(lease(folder.path()).is_ok());
        std::fs::write(folder.path().join("automations.json"), "{").unwrap();
        assert!(Journal::load(folder.path()).is_err());
    }

    #[cfg(feature = "ui-test")]
    #[gpui_kit::test]
    #[ignore = "requires copied real provider configuration and an isolated fixture project"]
    fn real_pi_and_codex_automation_reads(gpui: &mut gpui_kit::TestAppContext) {
        gpui.executor().allow_parking();
        let folder = PathBuf::from(std::env::var_os("DOLINA_AUTOMATION_REAL_QA").unwrap()).canonicalize().unwrap();
        assert!(folder.starts_with("/private/tmp") || folder.starts_with(std::env::temp_dir().canonicalize().unwrap()));
        for key in ["DOLINA_DATA_DIR", "CODEX_HOME", "PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"] {
            let path = PathBuf::from(std::env::var_os(key).unwrap()).canonicalize().unwrap();
            assert!(path.starts_with(&folder));
        }
        let project = folder.join("project");
        let marker = std::fs::read_to_string(project.join("marker.txt")).unwrap();
        let mut errors = Vec::new();
        for agent in [AgentKind::Pi, AgentKind::Codex] {
            let runtime = crate::host::AgentRuntime::probe(agent);
            let mut task = plan(Repeat::Daily);
            task.project = project.clone();
            task.agent = agent.descriptor().id.into();
            task.prompt = "Read marker.txt in the project and reply with its exact contents only. Do not invent the contents.".into();
            let record = agent_core::ConversationMeta::new(task.name.clone(), project.clone(), project.clone(), task.agent.clone(), agent_core::now_ms());
            let Some(program) = runtime.binary else { errors.push(format!("{agent:?}: no binary")); continue; };
            let result = std::sync::Arc::new(std::sync::Mutex::new(None));
            let receive = result.clone();
            let executor = gpui.executor().clone();
            gpui.executor().spawn(async move {
                let run = Execution { agent, program, plan: task, chat: record.id, model: runtime.default_model };
                *receive.lock().unwrap() = Some(execute(run, executor).await);
            }).detach();
            let until = Instant::now() + Duration::from_secs(75);
            let result = loop {
                gpui.executor().advance_clock(Duration::from_millis(50));
                gpui.run_until_parked();
                if let Some(value) = result.lock().unwrap().take() { break value; }
                if Instant::now() > until { break Err("QA timed out".into()); }
                std::thread::sleep(Duration::from_millis(30));
            };
            match result {
                Ok(text) if text.trim().contains(marker.trim()) => println!("{agent:?}: real read verified"),
                Ok(_) => errors.push(format!("{agent:?}: response did not contain the fixture marker")),
                Err(error) => errors.push(format!("{agent:?}: {error}")),
            }
        }
        assert_eq!(std::fs::read_to_string(project.join("marker.txt")).unwrap(), marker);
        assert!(errors.is_empty(), "{errors:?}");
    }
}
