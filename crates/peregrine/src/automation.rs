use std::{io, path::{Path, PathBuf}, time::{Duration, Instant}};

use agent_core::{Activity, ChatOption, ConversationId, DriverOptions, ItemKind, Launch, Level, PermissionMode, StageRunner, ToolStatus, UserMessage};
use chrono::{DateTime, Datelike, Days, Local, NaiveTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::agents::AgentKind;
pub(crate) use crate::plugins::worker::points::Point;

pub const POLL: Duration = Duration::from_secs(2);
const LATE_MS: u64 = 10_000;
pub const DAY_NAMES: [&str; 7] = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];

pub fn lease(dir: &Path) -> io::Result<std::fs::File> {
    std::fs::create_dir_all(dir)?;
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("automation.lock"))?;
    file.try_lock().map_err(|_| io::Error::other("此数据目录已有自动化调度实例"))?;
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
pub enum RunStatus { Running, Complete, Failed, Skipped }

impl RunStatus {
    pub fn label(self) -> &'static str {
        match self { Self::Running => "正在运行…", Self::Complete => "已完成", Self::Failed => "运行失败", Self::Skipped => "已跳过" }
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
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Journal {
    pub plans: Vec<Plan>,
    pub runs: Vec<Run>,
    pub sequence: u64,
    pub checked: u64,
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

    pub fn running(&self, id: u64) -> bool {
        self.runs.iter().any(|run| run.task == id && run.status == RunStatus::Running)
    }

    pub fn due(&self, now: u64, live: bool) -> Vec<(Plan, u64, bool)> {
        let mut due = Vec::new();
        for plan in self.plans.iter().filter(|plan| plan.enabled) {
            let since = self.checked.max(plan.since);
            if since >= now { continue; }
            let (Some(start), Some(end)) = (local_at(since), local_at(now)) else { continue; };
            let days = (end.date_naive() - start.date_naive()).num_days().max(0) as u64;
            for at in plan.occurrences(&start, days).map(|at| stamp(&at)).filter(|at| *at > since && *at <= now) {
                if self.runs.iter().any(|run| run.task == plan.id && !run.manual && run.at == at) { continue; }
                due.push((plan.clone(), at, live && now.saturating_sub(self.checked) <= LATE_MS));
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
    let launch = Launch { cwd: run.plan.project, mode, extra_dirs: vec![], resume: None, extensions: Default::default() };
    let mut spawn = adapter.command(&run.program, &launch);
    let mut isolated = None;
    match run.agent {
        AgentKind::Pi => {
            spawn.args = ["--mode", "rpc", "--no-session", "--no-extensions", "--no-mcp",
                "--no-skills", "--no-approve", "--tools", "read,grep,find,ls"].map(str::to_owned).to_vec();
            if let Some(model) = &run.model {
                spawn.args.extend(["--provider".into(), model.provider.clone(), "--model".into(), model.id.clone()]);
            }
        }
        AgentKind::Codex => {
            let home = isolated_codex()?;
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
            if run.agent == AgentKind::Codex && let Some(model) = run.model.clone() {
                if let Err(error) = runner.set_option(ChatOption::Model(model)) { break Err(error.to_string()); }
            }
            let prompt = format!("这是 Peregrine 的定时只读任务。仅为完成任务读取项目；不要修改任何文件、运行会产生写入的命令、申请额外权限或要求人工输入。只返回结果。\n\n{}", run.plan.prompt);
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
        Plan { id: 1, name: "测试".into(), project: "/tmp".into(), agent: "pi".into(), repeat,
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
        index.runs.push(Run { task: 1, at: next_friday, manual: false, status: RunStatus::Skipped,
            detail: "应用未运行".into(), chat: None, handled: false });
        assert!(index.due(next_friday, true).is_empty());
        index.plans[0].enabled = false;
        assert!(index.due(at(18, 10, 0), true).is_empty());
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
        let folder = PathBuf::from(std::env::var_os("PEREGRINE_AUTOMATION_REAL_QA").unwrap()).canonicalize().unwrap();
        assert!(folder.starts_with("/private/tmp") || folder.starts_with(std::env::temp_dir().canonicalize().unwrap()));
        for key in ["PEREGRINE_DATA_DIR", "CODEX_HOME", "PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"] {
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
