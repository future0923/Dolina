use super::*;
use crate::automation::{self as tasks, Journal, Plan, Repeat, Run, RunStatus};
use crate::plugins::worker::points;
use crate::model_settings::menu::{self, Entry, Highlight, Item};
use crate::widgets::{plain_button, primary_button};
use agent_core::{ConversationId, ConversationMeta, now_ms};
use chrono::{NaiveTime, Timelike as _};
use gpui_kit::TestSupportExt as _;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    dialog::{Dialog, DialogEntrance},
    scroll::ScrollableElement as _,
    input::{Input, InputState, Textarea, TextareaState},
};

const EDITOR_CONTEXT: &str = "DolinaAutomationEditor";
const EDITOR_INPUT_CONTEXT: &str = "DolinaAutomationEditor > Input";
const HISTORY_CONTEXT: &str = "DolinaAutomationHistory";
const TIME_CONTEXT: &str = "DolinaAutomationTime";
actions!(dolina, [AutomationNextField, AutomationPreviousField, AutomationSave,
    TimePrevious, TimeNext, TimeHour, TimeMinute, TimeAccept]);

pub(super) fn key_bindings() -> [KeyBinding; 16] {
    let save = if cfg!(target_os = "macos") { "cmd-enter" } else { "ctrl-enter" };
    [
        KeyBinding::new("tab", AutomationNextField, Some(EDITOR_CONTEXT)),
        KeyBinding::new("shift-tab", AutomationPreviousField, Some(EDITOR_CONTEXT)),
        KeyBinding::new("tab", AutomationNextField, Some(EDITOR_INPUT_CONTEXT)),
        KeyBinding::new("shift-tab", AutomationPreviousField, Some(EDITOR_INPUT_CONTEXT)),
        KeyBinding::new("tab", AutomationNextField, Some(HISTORY_CONTEXT)),
        KeyBinding::new("shift-tab", AutomationPreviousField, Some(HISTORY_CONTEXT)),
        KeyBinding::new(save, AutomationSave, Some(EDITOR_CONTEXT)),
        KeyBinding::new(save, AutomationSave, Some(EDITOR_INPUT_CONTEXT)),
        KeyBinding::new("up", TimePrevious, Some(TIME_CONTEXT)),
        KeyBinding::new("down", TimeNext, Some(TIME_CONTEXT)),
        KeyBinding::new("left", TimeHour, Some(TIME_CONTEXT)),
        KeyBinding::new("right", TimeMinute, Some(TIME_CONTEXT)),
        KeyBinding::new("shift-tab", TimeHour, Some(TIME_CONTEXT)),
        KeyBinding::new("tab", TimeMinute, Some(TIME_CONTEXT)),
        KeyBinding::new("enter", TimeAccept, Some(TIME_CONTEXT)),
        KeyBinding::new("space", TimeAccept, Some(TIME_CONTEXT)),
    ]
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Filter { #[default] All, Enabled, Paused }

impl Filter {
    fn accepts(self, plan: &Plan) -> bool {
        match self { Self::All => true, Self::Enabled => plan.enabled, Self::Paused => !plan.enabled }
    }
}

pub(super) struct Automation {
    pub(super) opened: Option<Instant>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    filter: Filter,
    journal: Option<Journal>,
    previous_tick: Option<Instant>,
    folder: Option<PathBuf>,
    _lease: Option<std::fs::File>,
    awaiting_lease: bool,
    /// When each plugin-triggered plan was last checked, this session only:
    /// checks missed while the app was closed are not made up.
    checked: HashMap<u64, u64>,
    checking: std::collections::HashSet<u64>,
    polling: std::collections::HashSet<String>,
}

impl Automation {
    pub(super) fn owns_data(&self) -> bool { self._lease.is_some() }
    pub(super) fn busy(&self) -> bool { self.journal.as_ref().is_some_and(|journal| journal.runs.iter().any(|run| run.status == RunStatus::Running)) }
    pub(super) fn new(focus: FocusHandle, on_disk: bool, window: &mut Window, cx: &mut App) -> Self {
        let folder = on_disk.then(crate::host::data_dir);
        let mut awaiting_lease = false;
        let (journal, lease) = if let Some(dir) = &folder {
            match tasks::foreground_lease(dir).and_then(|lease| Ok((Journal::load(dir)?, lease))) {
                Ok((journal, lease)) => (Some(journal), Some(lease)),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    awaiting_lease = true;
                    (None, None)
                }
                Err(error) => {
                    window.push_notification(format!("无法启用自动化：{error}"), cx);
                    (None, None)
                }
            }
        } else { (Some(Journal::default()), None) };
        Self { opened: None, focus, scroll: ScrollHandle::new(), filter: Filter::All, journal, previous_tick: None, folder, _lease: lease, awaiting_lease,
            polling: Default::default(), checked: HashMap::new(), checking: Default::default() }
    }
}

fn execution_model(host: &AgentHost, agent: AgentKind, plan: &Plan) -> Option<agent_core::ModelInfo> {
    if let Some(route) = &plan.model_route {
        return host.choices(agent, Some(route)).into_iter()
            .find(|m| crate::pane::model_key(m)==*route && host.catalog.why(agent,m).is_none());
    }
    // Legacy schedules never inherit a different account from the chat default.
    host.get(agent).default_model.clone()
}

impl Workspace {
    pub(super) fn start_automation_timer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok(waiting) = this.update_in(cx, |this, window, cx| {
                    this.automation_tick(window, cx);
                    this.automation.awaiting_lease
                }) else { break; };
                cx.background_executor().timer(if waiting { Duration::from_millis(200) } else { tasks::POLL }).await;
            }
        }).detach();
    }

    pub(super) fn show_automation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !automation_on() { return; }
        self.plugin_surface.close();
        self.settings = None;
        self.crew.opened = None;
        self.overview.hide();
        self.close_project_card(cx);
        self.project_menu_open = None;
        self.automation.opened = Some(Instant::now());
        self.automation.scroll.set_offset(point(px(0.), px(0.)));
        window.focus(&self.automation.focus, cx);
        cx.notify();
    }

    pub(super) fn close_automation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.automation.opened.take().is_some() {
            self.read_visible_sessions(cx);
            self.focus_pane(self.focused, true, window, cx);
            cx.notify();
        }
    }

    fn auto_save(&mut self, next: Journal, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(folder) = &self.automation.folder && let Err(error) = next.save(folder) {
            window.push_notification(format!("无法保存自动化：{error}"), cx);
            return false;
        }
        self.automation.journal = Some(next);
        cx.notify();
        true
    }

    fn automation_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.automation.awaiting_lease {
            let Some(dir) = &self.automation.folder else { return; };
            match tasks::foreground_lease(dir).and_then(|lease| Ok((Journal::load(dir)?, lease))) {
                Ok((journal, lease)) => {
                    self.automation._lease = Some(lease);
                    self.automation.journal = Some(journal);
                    self.automation.awaiting_lease = false;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(error) => {
                    self.automation.awaiting_lease = false;
                    window.push_notification(format!("无法启用自动化：{error}"), cx);
                    return;
                }
            }
        }
        let tick = Instant::now();
        let previous = self.automation.previous_tick.replace(tick);
        let now = now_ms();
        let Some(mut next) = self.automation.journal.clone() else { return; };
        if let Some(dir)=&self.automation.folder {
            let drafts=next.import_drafts(dir);
            if !drafts.is_empty() && self.auto_save(next.clone(),window,cx){
                for draft in drafts {let _=std::fs::remove_file(draft);}
                window.push_notification("已收到计划草稿，请在自动化中编辑并确认权限",cx);
            }
        }
        let mut restore = Vec::new();
        if previous.is_none() {
            for run in &mut next.runs {
                if run.status == RunStatus::Running && run.job.is_none() {
                    run.status = RunStatus::Failed;
                    run.detail = "Dolina 在运行结束前退出；未自动重试。".into();
                }
                if let Some(job)=run.job.as_mut() && job.diagnosis.as_deref()==Some("正在诊断…") {
                    job.diagnosis=Some("诊断中断，原运行结果已保留".into());
                }
                if run.status == RunStatus::Failed && !run.handled { restore.extend(run.chat); }
            }
        }
        let live = previous.is_some_and(|last| {
            let monotonic = tick.duration_since(last).as_millis() as u64;
            monotonic <= 10_000 && now.saturating_sub(next.checked) <= monotonic.saturating_add(750)
        });
        let on = automation_on();
        let due = if on { next.foreground_due(now, live) } else { vec![] };
        let mut pending = Vec::new();
        let mut plugin_starts = Vec::new();
        for (plan, at, on_time) in due {
            if plan.job.is_some() {
                if let Some(job) = next.register_plugin(&plan, at, on_time) {
                    plugin_starts.push(job);
                }
            } else if on_time && !next.running(plan.id) && !pending.iter().any(|(id, _)| *id == plan.id) {
                pending.push((plan.id, at));
            } else {
                next.runs.push(Run { job:None,task: plan.id, at, manual: false, status: RunStatus::Skipped, chat: None, handled: false,
                    detail: if on_time { "上一次运行尚未结束；不补跑。" } else { "到点时应用未运行、电脑休眠或调度不可用；不补跑。" }.into() });
            }
        }
        if previous.is_none() || !pending.is_empty() || next.runs.len() != self.automation.journal.as_ref().unwrap().runs.len() {
            if !self.auto_save(next, window, cx) {
                if previous.is_none() { self.automation.previous_tick = None; }
                return;
            }
        }
        for job in plugin_starts { self.poll_job(job, true, window, cx); }
        for chat in restore { self.track_automation_chat(chat, false, window, cx); }
        for (job, at) in pending {
            if !self.start_automation(job, at, false, None, window, cx) { return; }
        }
        if on {
            self.check_triggers(now, window, cx);
            let jobs=self.automation.journal.iter().flat_map(|journal|&journal.runs)
                .filter(|run|run.status==RunStatus::Running).filter_map(|run|run.job.clone()).collect::<Vec<_>>();
            for job in jobs {self.poll_job(job,false,window,cx);}
        }
        else if self.automation.opened.is_some() { self.close_automation(window, cx); }
        if let Some(journal) = self.automation.journal.as_mut() {
            journal.checked = now;
        }
        if self.automation.opened.is_some() { cx.notify(); }
    }

    fn track_automation_chat(&mut self, id: ConversationId, unread: bool, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<Session>> {
        if let Some(existing) = self.open_sessions.iter().find(|session| session.read(cx).conversation_id() == Some(id)) {
            return Some(existing.clone());
        }
        let meta = store::conversation_store().load(id).ok()?;
        if meta.archived_at().is_some() { return None; }
        let agent = AgentKind::from_id(&meta.agent)?;
        let summary = SessionSummary::from_record(meta);
        let session = cx.new(|cx| {
            let mut state = Session::open(&summary, agent, Vec::new(), cx);
            state.unread = unread;
            state
        });
        self.track(&session, window, cx);
        self.remember_summary(&session, cx);
        Some(session)
    }

    fn start_once(&mut self,id:u64,window:&mut Window,cx:&mut Context<Self>){
        let Some(mut next)=self.automation.journal.clone() else{return};
        if next.running(id) {return;}
        let Some(mut plan)=next.plans.iter().find(|p|p.id==id).cloned() else{return};
        let Some(binding)=plan.job.as_mut() else{return};
        if binding.project!=plan.project || !self.project_dirs().contains(&plan.project){return}
        binding.approved=true;
        binding.background=false;
        let Some(run)=Run::plugin(&plan,now_ms(),true) else{return};
        let job=run.job.clone().unwrap();
        next.runs.push(run);
        if self.auto_save(next,window,cx){self.poll_job(job,true,window,cx);}
    }

    fn start_automation(&mut self, id: u64, at: u64, manual: bool, note: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(mut journal) = self.automation.journal.clone() else { return false; };
        let Some(mut plan) = journal.plans.iter().find(|plan| plan.id == id).cloned() else { return false; };
        if let Some(note) = note { plan.prompt = format!("{}\n\n{note}", plan.prompt); }
        if journal.running(id) || (!manual && !plan.enabled) { return false; }
        if plan.job.as_ref().is_some_and(|job|!job.approved) {
            if manual {self.edit_automation(Some(id),window,cx);}
            return false
        }
        if let Some(mut run)=Run::plugin(&plan,at,manual) {
            let job=run.job.clone().unwrap();
            let valid=plan.project==job.binding.project && self.project_dirs().contains(&plan.project) && plan.project.is_dir();
            if !valid {run.status=RunStatus::Skipped;run.detail="项目目录不可用，请重新选择项目".into();}
            journal.runs.push(run);
            if !self.auto_save(journal,window,cx){return false;}
            if valid {self.poll_job(job,true,window,cx);}
            return true;
        }
        let Some(agent @ (AgentKind::Pi | AgentKind::Codex)) = AgentKind::from_id(&plan.agent) else { return false; };
        let mut chat = ConversationMeta::new(plan.name.clone(), self.project_key(&plan.project), plan.project.clone(), plan.agent.clone(), now_ms());
        chat.automation = Some(id);
        chat.model_route.clone_from(&plan.model_route);
        journal.runs.push(Run { job:None,task: id, at, manual, status: RunStatus::Running, detail: String::new(), chat: Some(chat.id), handled: false });
        if !self.auto_save(journal, window, cx) { return false; }
        let chat_id = chat.id;
        if let Err(error) = store::conversation_store().create(&chat) {
            self.finish_automation(chat_id, Err(format!("无法创建运行对话：{error}")), window, cx);
            return true;
        }
        let host = cx.global::<AgentHost>();
        let runtime = host.get(agent);
        let execution = runtime.binary.clone().filter(|_| host.usable(agent));
        let model = execution_model(host, agent, &plan);
        let error = if !self.project_dirs().contains(&plan.project) || !plan.project.is_dir() { Some("项目目录不可用。请编辑计划并重新选择项目。".to_owned()) }
            else if model.is_none() { Some("计划的模型不可用，未切换到其他账号。".to_owned()) }
            else if execution.is_none() { Some(format!("{} 未就绪。请在「设置 → 智能体」检查启用状态和账号。", agent.descriptor().label)) }
            else { None };
        if let Some(error) = error {
            self.finish_automation(chat_id, Err(error), window, cx);
        } else if let Some(program) = execution {
            cx.spawn_in(window, async move |owner, cx| {
                let executor = cx.background_executor().clone();
                let result = cx.background_spawn(tasks::execute(tasks::Execution { agent, program, plan, chat: chat_id, model }, executor)).await;
                owner.update_in(cx, |this, window, cx| this.finish_automation(chat_id, result, window, cx)).ok();
            }).detach();
        }
        true
    }

    fn cancel_plugin_job(&mut self,id:u64,window:&mut Window,cx:&mut Context<Self>){
        let Some(mut next)=self.automation.journal.clone() else{return};
        if let Some(run)=next.runs.iter_mut().find(|run|run.task==id && run.status==RunStatus::Running)
            && let Some(job)=run.job.as_mut(){
            job.cancel=true;
            run.detail="正在取消…".into();
            self.auto_save(next,window,cx);
        }
    }

    fn poll_job(&mut self,mut job:crate::extensions::jobs::Execution,first:bool,window:&mut Window,cx:&mut Context<Self>){
        let request=job.request.clone();
        if !self.automation.polling.insert(request.clone()) {return;}
        if now_ms().saturating_sub(job.started)>6*3600*1000 {job.cancel=true;}
        let root=crate::extensions::root();
        cx.spawn_in(window,async move |owner,cx|{
            let result=cx.background_spawn(async move {job.step(&root,first)}).await;
            owner.update_in(cx,|this,window,cx|{
                this.automation.polling.remove(&request);
                let Some(mut next)=this.automation.journal.clone() else{return};
                let Some(run)=next.runs.iter_mut().find(|run|run.status==RunStatus::Running && run.job.as_ref().is_some_and(|item|item.request==request)) else{return};
                let before=serde_json::to_value(&*run).ok();
                run.apply(result);
                if serde_json::to_value(&*run).ok()==before {return;}
                let status=run.status;
                let detail=run.detail.clone();
                let job=run.job.clone().unwrap();
                if let Some(index)=next.runs.iter().position(|run|run.job.as_ref().is_some_and(|j|j.request==request)){
                    next.pause_invalid(index);
                }
                let plan=next.plans.iter().find(|plan|plan.id==job.plan).cloned();
                if !this.auto_save(next,window,cx) || status==RunStatus::Running {return;}
                if let Some(plan)=plan {
                    if matches!(status, RunStatus::Complete | RunStatus::Failed) {
                        this.notify_automation_result(status == RunStatus::Complete, plan.id, None, &plan.project, plan.name.clone(), window, cx);
                    }
                    if status==RunStatus::Failed && job.report.is_some() && job.binding.diagnose.is_some() && automation_on(){
                        this.diagnose_failure(plan.clone(),&job,window,cx);
                    }
                    if let Some(after)=job.after && automation_on() {
                        this.after_automation(plan,after,status==RunStatus::Complete,detail,window,cx);
                    }
                }
            }).ok();
        }).detach();
    }

    fn diagnose_failure(&mut self,mut plan:Plan,job:&crate::extensions::jobs::Execution,window:&mut Window,cx:&mut Context<Self>){
        let Some(agent @ (AgentKind::Pi|AgentKind::Codex))=job.binding.diagnose.as_deref().and_then(AgentKind::from_id) else{return};
        let Some(mut next)=self.automation.journal.clone() else{return};
        let Some(run)=next.runs.iter_mut().find(|run|run.job.as_ref().is_some_and(|j|j.request==job.request && j.diagnosis.is_none())) else{return};
        let Some(record)=run.job.as_mut() else{return};
        let host=cx.global::<AgentHost>();
        let runtime=host.get(agent);
        let model=execution_model(host,agent,&plan);
        let Some(program)=runtime.binary.clone().filter(|_|model.is_some() && host.usable(agent)) else{
            record.diagnosis=Some("诊断未启动，智能体不可用".into());
            self.auto_save(next,window,cx);
            return
        };
        let Ok(folder)=tempfile::tempdir() else{return};
        plan.agent=job.binding.diagnose.clone().unwrap();
        plan.name="自动化失败诊断".into();
        plan.prompt=format!("本次任务失败。只根据以下各组的通过、失败与跳过计数分析，区分已知事实和待验证原因，给出下一步排查建议。不要调用工具或读取本机文件。分组统计 {}",serde_json::json!(job.counts));
        plan.job=None;
        plan.after=None;
        let mut chat=ConversationMeta::new(plan.name.clone(),self.project_key(&plan.project),plan.project.clone(),plan.agent.clone(),now_ms());
        chat.automation=Some(plan.id);
        let id=chat.id;
        plan.project=folder.path().into();
        record.diagnosis=Some("正在诊断…".into());
        if store::conversation_store().create(&chat).is_err(){
            record.diagnosis=Some("无法创建诊断对话".into());
            self.auto_save(next,window,cx);
            return
        }
        run.chat=Some(id);
        if !self.auto_save(next,window,cx){return}
        cx.spawn_in(window,async move |owner,cx|{
            let executor=cx.background_executor().clone();
            let result=cx.background_spawn(tasks::execute(tasks::Execution{agent,program,plan,chat:id,model},executor)).await;
            drop(folder);
            owner.update_in(cx,|this,w,cx|{
                let Some(mut next)=this.automation.journal.clone() else{return};
                let Some(job)=next.runs.iter_mut().find(|r|r.chat==Some(id)).and_then(|r|r.job.as_mut()) else{return};
                job.diagnosis=Some(if result.is_ok(){"诊断已完成"}else{"诊断失败，原运行结果已保留"}.into());
                this.auto_save(next,w,cx);
                this.track_automation_chat(id,true,w,cx);
            }).ok();
        }).detach();
    }

    fn finish_automation(&mut self, chat: ConversationId, result: Result<String, String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut next) = self.automation.journal.clone() else { return; };
        let Some(run) = next.runs.iter_mut().find(|run| run.chat == Some(chat)) else { return; };
        if run.status != RunStatus::Running { return; }
        let task = run.task;
        let succeeded = result.is_ok();
        let reply = result.unwrap_or_else(|reason| reason);
        run.status = if succeeded { RunStatus::Complete } else { RunStatus::Failed };
        run.detail = if succeeded { tasks::preview(&reply) } else { reply.clone() };
        let plan = next.plans.iter().find(|plan| plan.id == run.task).cloned();
        let project = plan.as_ref().map(|p| p.project.clone()).unwrap_or_default();
        let title = plan.as_ref().map_or("自动化", |plan| plan.name.as_str()).to_owned();
        if let Some(plan) = plan.filter(|_| automation_on()) && let Some(after) = plan.after.clone() {
            self.after_automation(plan, after, succeeded, reply, window, cx);
        }
        let exists = store::conversation_store().load(chat).is_ok();
        if !exists { run.chat = None; }
        if !self.auto_save(next.clone(), window, cx) {
            self.automation.journal = Some(next);
            cx.notify();
        }
        let session = exists.then(|| self.track_automation_chat(chat, succeeded, window, cx)).flatten();
        self.notify_automation_result(succeeded, task, session, &project, title, window, cx);
    }

    /// Asks each plugin trigger whose interval is up, one check per plan at a
    /// time. A hit starts the plan like a timed run, with the plugin's note
    /// at the end of the prompt; a plan still running is skipped, not queued.
    fn check_triggers(&mut self, now: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(journal) = &self.automation.journal else { return; };
        let root = crate::extensions::root();
        let due = journal.plans.iter().filter(|plan| plan.enabled && plan.repeat == Repeat::Plugin).filter_map(|plan| {
            let trigger = plan.trigger.clone()?;
            let minutes = points::trigger_minutes(&root, &plan.project, &trigger)?;
            let last = self.automation.checked.get(&plan.id).copied();
            (!self.automation.checking.contains(&plan.id) && last.is_none_or(|last| now.saturating_sub(last) >= u64::from(minutes) * 60_000))
                .then(|| (plan.clone(), trigger))
        }).collect::<Vec<_>>();
        for (plan, trigger) in due {
            self.automation.checked.insert(plan.id, now);
            self.automation.checking.insert(plan.id);
            let root = root.clone();
            cx.spawn_in(window, async move |owner, cx| {
                let check = cx.background_spawn({
                    let plan = plan.clone();
                    async move { points::check_trigger(&root, &plan.project, &trigger, &plan.name) }
                }).await;
                owner.update_in(cx, |this, window, cx| {
                    this.automation.checking.remove(&plan.id);
                    let still = this.automation.journal.as_ref().is_some_and(|journal|
                        journal.plans.iter().any(|now| now.id == plan.id && now.enabled && now.trigger == plan.trigger));
                    match check {
                        Ok(check) if check.fire && still && automation_on() => {
                            let at = now_ms();
                            if this.automation.journal.as_ref().is_some_and(|journal| journal.running(plan.id)) {
                                let Some(mut next) = this.automation.journal.clone() else { return; };
                                next.runs.push(Run { job:None,task: plan.id, at, manual: false, status: RunStatus::Skipped, chat: None, handled: false,
                                    detail: "插件触发时上一次运行尚未结束；不补跑。".into() });
                                this.auto_save(next, window, cx);
                            } else {
                                this.start_automation(plan.id, at, false, check.note, window, cx);
                            }
                        }
                        Ok(_) => {}
                        Err(error) => log::warn!("automation trigger of plan {} failed: {error}", plan.id),
                    }
                }).ok();
            }).detach();
        }
    }

    fn after_automation(&mut self, plan: Plan, after: tasks::Point, succeeded: bool, reply: String, window: &mut Window, cx: &mut Context<Self>) {
        let root = crate::extensions::root();
        let name = plan.name.clone();
        cx.spawn_in(window, async move |_, cx| {
            let result = cx.background_spawn(async move {
                points::after_automation(&root, &plan.project, &after, &plan.name, succeeded, &reply)
            }).await;
            cx.update(|window, cx| match result {
                Ok(Some(message)) => window.push_notification(format!("「{name}」完成后：{message}"), cx),
                Ok(None) => {}
                Err(error) => window.push_notification(format!("「{name}」完成后的插件动作没有完成：{error}"), cx),
            }).ok();
        }).detach();
    }

    pub(super) fn ack_automation(&mut self, chat: ConversationId, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut next) = self.automation.journal.clone() else { return; };
        if let Some(run) = next.runs.iter_mut().find(|run| run.chat == Some(chat)) {
            run.handled = true;
            if self.auto_save(next, window, cx) {
                session.update(cx, |session, cx| session.acknowledge_automation(cx));
            }
        }
    }

    pub(super) fn automation_alert(&self, cx: &App) -> bool {
        self.automation.journal.as_ref().is_some_and(|journal| journal.runs.iter().any(|run|
            run.status == RunStatus::Failed && !run.handled && run.chat.is_none_or(|chat|
                !self.open_sessions.iter().any(|session| session.read(cx).conversation_id() == Some(chat) && session.read(cx).archived())
                && !self.projects.iter().flat_map(|project| &project.sessions).any(|summary| summary.id() == Some(chat) && summary.archived()))))
    }

    fn set_auto_enabled(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut next) = self.automation.journal.clone() else { return; };
        let Some(plan) = next.plans.iter_mut().find(|plan| plan.id == id) else { return; };
        if !plan.enabled && plan.job.as_ref().is_some_and(|job|!job.approved){
            self.edit_automation(Some(id),window,cx);
            return;
        }
        plan.enabled = !plan.enabled;
        plan.since = now_ms();
        if plan.enabled && (!self.project_dirs().contains(&plan.project) || !plan.project.is_dir()) {
            window.push_notification("无法启用：请先在「编辑任务」里选择可用项目", cx);
            return;
        }
        let turned_on = plan.enabled;
        if self.auto_save(next, window, cx) {
            window.push_notification(if turned_on { "已启用计划" } else { "已暂停计划；已有记录保留" }, cx);
        }
    }

    fn open_automation_chat(&mut self, id: ConversationId, window: &mut Window, cx: &mut Context<Self>) {
        match store::conversation_store().load(id) {
            Ok(meta) => self.open_stored(&SessionSummary::from_record(meta), window, cx),
            Err(error) => window.push_notification(format!("无法打开运行对话：{error}"), cx),
        }
    }

    pub(super) fn render_automation(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let narrow = window.viewport_size().width <= px(640.);
        let compact = window.viewport_size().width <= px(900.);
        let rail = self.render_rail(window, cx).into_any_element();
        let enter = settings::fade(self.automation.opened, window, cx);
        let mut content = v_flex().w_full().max_w(px(1000.)).mx_auto()
            .px(px(if narrow { 14. } else if compact { 24. } else { 40. }))
            .pt(px(if compact { 48. } else { 60. })).pb(px(if narrow { 28. } else if compact { 40. } else { 64. })).opacity(enter)
            .child(h_flex().flex_wrap().justify_between().gap(px(16.)).child(
                v_flex().gap(px(6.)).child(page_title("自动化"))
                    .child(muted("把要反复做的事设成计划，运行结果都留在这里。").text_size(px(13.5)).line_height(px(21.))))
                .child(primary_button("auto-new", "").gap(px(0.)).child(Icon::new(Lucide::Plus).size(px(14.)).mr(px(6.))).child("新建自动化")
                    .test_support().role(Role::Button).tab_index(0)
                    .aria_label("新建自动化").on_click(cx.listener(|this, _, window, cx| this.edit_automation(None, window, cx)))))
            .child(policy("在本机按时运行", "Agent 计划只查看项目，不改文件。插件任务按计划授权直接执行。电脑休眠时错过的运行不补跑。").mt(px(24.)));
        if let Some(journal) = &self.automation.journal {
            let filters = [(Filter::All, "全部"), (Filter::Enabled, "已启用"), (Filter::Paused, "已暂停")];
            let tabs = h_flex().mt(px(26.)).mb(px(10.)).gap(px(6.)).children(filters.into_iter().enumerate().map(|(index, (filter, label))| {
                let selected = self.automation.filter == filter;
                let count = journal.plans.iter().filter(|plan| filter.accepts(plan)).count();
                h_flex().id(("auto-filter", index)).tab_index(0).role(Role::Button).aria_label(label)
                    .gap(px(7.)).px(px(10.)).h(px(30.)).border_1().rounded(px(7.))
                    .border_color(alpha(theme::ACCENT, if selected { 0.25 } else { 0. }))
                    .bg(alpha(theme::ACCENT, if selected { 0.10 } else { 0. }))
                    .text_color(color(if selected { theme::ACCENT_TEXT } else { theme::MUTED })).text_size(px(12.5))
                    .hover(|style| style.bg(color(theme::RAISED))).cursor_pointer().child(label)
                    .child(div().px(px(6.)).rounded(px(5.)).bg(color(theme::RAISED_2)).text_size(px(11.5))
                        .line_height(px(16.)).text_color(color(theme::MUTED)).child(count.to_string()))
                    .on_click(cx.listener(move |this, _, _, cx| { this.automation.filter = filter; cx.notify(); }))
            }));
            let rows = journal.plans.iter().filter(|plan| self.automation.filter.accepts(plan))
                .enumerate().map(|(index, plan)| self.render_auto_row(plan, journal, index, narrow, window, cx)).collect::<Vec<_>>();
            let list = v_flex().rounded(px(14.)).bg(color(theme::LANE)).border_1().border_color(color(theme::LINE_SOFT));
            let list = if rows.is_empty() {
                let empty = journal.plans.is_empty();
                list.child(v_flex().items_center().gap(px(9.)).py(px(40.)).px(px(16.)).text_center()
                    .child(clock_tile(40.)).child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD)
                        .child(if empty { "还没有自动化" } else { "该状态下没有任务" }))
                    .child(muted(if empty { "选择项目、Agent 与运行时间，创建第一个定时任务。" } else { "切回「全部」查看其他任务。" }))
                    .when(empty, |body| body.child(plain_button("auto-new-empty", "新建自动化").tab_index(0).role(Role::Button)
                        .on_click(cx.listener(|this, _, window, cx| this.edit_automation(None, window, cx))))))
            } else {
                list.when(!narrow, |list| list.child(h_flex().px(px(16.)).py(px(12.)).gap(px(16.))
                    .rounded_t(px(13.)).bg(color(theme::RAISED)).text_size(px(12.)).line_height(px(16.)).text_color(color(theme::FAINT))
                    .child(div().flex_1().child("任务")).child(div().w(plan_column(window.viewport_size().width)).child("计划"))
                    .child(div().flex_none().w(px(62.)))))
                    .children(rows)
            };
            content = content.child(tabs).child(list);
        } else {
            content = content.child(policy("自动化配置无法读取", "为保护已有计划，未启动调度，也不会覆盖已有记录。").mt(px(24.)));
        }
        qa_resize_root(h_flex()).key_context(CONTEXT).size_full().relative().bg(color(theme::MAIN)).text_color(color(theme::TEXT))
            .on_action(cx.listener(|this, _: &OpenOverview, window, cx| this.show_overview(window, cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| this.open_agent_settings(window, cx)))
            .child(rail).child(div().id("automation-page").test_support().track_focus(&self.automation.focus)
                .flex_1().h_full().min_w_0().overflow_y_scroll().track_scroll(&self.automation.scroll).child(content))
            .children(self.render_session_toasts(window, cx)).into_any_element()
    }

    fn render_auto_row(&self, plan: &Plan, journal: &Journal, index: usize, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let id = plan.id;
        let running = journal.running(id);
        let issue = journal.runs.iter().any(|run| run.task == id && run.status == RunStatus::Failed && !run.handled);
        let agent = AgentKind::from_id(&plan.agent);
        let identity = h_flex().flex_1().min_w_0().gap(px(8.)).child(clock_tile(34.)).child(v_flex().min_w_0().gap(px(5.))
            .child(h_flex().min_w_0().flex_wrap().gap(px(8.))
                .child(div().id(("auto-history", id)).test_support().role(Role::Button).aria_label(plan.name.clone()).tab_index(0).min_w_0()
                    .cursor_pointer().hover(|style| style.text_color(color(theme::ACCENT_TEXT)))
                    .text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(plan.name.clone())
                    .on_click(cx.listener(move |this, _, window, cx| this.automation_history(id, window, cx))))
                .child(plan_badge(plan.enabled))
                .when(plan.job.as_ref().is_some_and(|job|!job.approved),|name|name.child(pill("待确认",theme::MUTED)))
                .when(issue, |name| name.child(pill("上次失败", theme::RED))))
            .child(h_flex().flex_wrap().gap(px(6.)).text_color(color(theme::MUTED)).text_size(px(12.))
                .child(Icon::new(Lucide::Folder).size(px(12.)).text_color(color(theme::FAINT))).child(self.project_title(&plan.project))
                .child("·").children(agent.map(|agent| agents::mark(agent.setup(), 16.)))
                .child(plan.job.as_ref().map_or_else(||format!("{} · 不改文件", agent.map_or("不可用", |agent|agent.descriptor().label)),|job|job.label.clone()))));
        let times = v_flex().gap(px(4.)).text_size(px(13.)).text_color(color(theme::TEXT_2)).child(schedule(&plan))
            .child(div().text_size(px(12.)).text_color(color(if plan.enabled && !running { theme::MUTED } else { theme::FAINT }))
                .child(if running { crate::widgets::running_label(("automation-sweep", id), "正在运行…") }
                    else { div().child(if plan.enabled { next_run(plan) } else { "已暂停 · 不会运行".into() }).into_any_element() }));
        let label = if running { "正在运行…" } else { "立即运行" };
        let buttons = h_flex().flex_none().w(px(62.)).gap(px(4.)).justify_end()
            .child(h_flex().id(("auto-run", id)).test_support().tab_index(0).role(Role::Button)
                .aria_label(format!("{label} {}", plan.name)).size(px(28.)).justify_center().rounded(px(7.))
                .text_color(color(theme::MUTED)).focus_visible(|style| style.bg(color(theme::HOVER)))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(label).build(window, cx))
                .when(running, |button| button.child(running_mark(14.)))
                .when(!running, |button| button.cursor_pointer().hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
                    .child(Icon::new(Lucide::Play).size(px(14.))).on_click(cx.listener(move |this, _, window, cx| {
                        this.start_automation(id, now_ms(), true, None, window, cx);
                    }))))
            .child(self.auto_row_menu(plan, running, window, cx));
        let row = v_flex().id(("automation-row", id)).test_support().px(px(if narrow { 12. } else { 16. })).py(px(12.))
            .when(index > 0 || !narrow, |row| row.border_t_1().border_color(color(theme::LINE_SOFT)));
        if narrow {
            row.gap(px(8.)).child(h_flex().gap(px(12.)).child(identity).child(buttons))
                .child(times.pl(px(42.))).into_any_element()
        } else {
            row.min_h(px(88.)).justify_center().child(h_flex().gap(px(16.)).child(identity)
                .child(times.flex_none().w(plan_column(window.viewport_size().width))).child(buttons)).into_any_element()
        }
    }

    fn auto_row_menu(&self, plan: &Plan, running: bool, window: &mut Window, cx: &mut Context<Self>) -> Popover {
        let id = plan.id;
        let owner = cx.entity().downgrade();
        let entry = |label, glyph, action: fn(&mut Workspace, u64, &mut Window, &mut Context<Workspace>)| {
            let owner = owner.clone();
            Entry::Item(Item::new(label, glyph, move |window, cx| {
                owner.update(cx, |this, cx| action(this, id, window, cx)).ok();
            }))
        };
        let delete = if running { Entry::Item(Item::disabled("删除计划…", Lucide::Trash, "等待当前运行结束")) }
        else {
            let owner = owner.clone();
            Entry::Item(Item::new("删除计划…", Lucide::Trash, move |window, cx| {
                owner.update(cx, |this, cx| this.delete_automation(id, window, cx)).ok();
            }).danger())
        };
        let focus = window.use_keyed_state(("auto-menu-focus", id), cx, |_, cx| cx.focus_handle()).read(cx).clone();
        let highlight = window.use_keyed_state(("auto-menu-hi", id), cx, |_, _| Highlight::tabbable()).read(cx).clone();
        menu::action_menu(("auto-menu", id), &focus, &highlight, move |open| {
            icon_button(("auto-more", id), Lucide::Ellipsis, 28.).test_support().role(Role::Button).tab_index(0)
                .aria_label("更多操作").aria_expanded(open).into_any_element()
        }, vec![
            if running && plan.job.is_some() {entry("取消运行",Lucide::Square,Workspace::cancel_plugin_job)}
            else {entry("编辑任务…", Lucide::Pencil, |this, id, window, cx| this.edit_automation(Some(id), window, cx))},
            entry(if plan.enabled { "暂停计划" } else { "启用计划" }, if plan.enabled { Lucide::Pause } else { Lucide::Play }, Workspace::set_auto_enabled),
            entry("查看运行记录", Lucide::Clock, Workspace::automation_history), Entry::Sep, delete,
        ])
    }

    fn edit_automation(&mut self, id: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(journal) = &self.automation.journal else { return; };
        let existing = id.and_then(|id| journal.plans.iter().find(|plan| plan.id == id)).cloned();
        let projects: Vec<_> = self.project_choices().into_iter().filter(|(_, path)| path.is_dir()).collect();
        if projects.is_empty() {
            window.push_notification("请先从对话侧栏打开一个项目文件夹", cx);
            return;
        }
        let selection = Rc::new(FormSelection {
            project: Cell::new(existing.as_ref().and_then(|plan| projects.iter().position(|(_, path)| path == &plan.project))),
            jobs:Default::default(), choice:Cell::new(None), approved:Cell::new(0), diagnosis:Cell::new(0),
            agent: Cell::new(if existing.as_ref().is_some_and(|plan|plan.job.is_some()) {2} else if existing.as_ref().is_some_and(|plan| plan.agent == "codex") { 1 } else { 0 }),
            repeat: Cell::new(existing.as_ref().and_then(|plan| REPEATS.iter().position(|repeat| *repeat == plan.repeat)).unwrap_or(1)),
            weekday: Cell::new(existing.as_ref().map_or(0, |plan| plan.weekday.min(6) as usize)),
            trigger: std::cell::RefCell::new(existing.as_ref().and_then(|plan| plan.trigger.clone())),
            after: std::cell::RefCell::new(existing.as_ref().and_then(|plan| plan.after.clone())),
        });
        let job_projects=projects.clone();
        let old_job=existing.as_ref().and_then(|plan|plan.job.clone());
        let root = crate::extensions::root();
        let offers = Rc::new(projects.iter().map(|(_, path)| (points::automation_triggers(&root, path), points::automation_actions(&root, path))).collect::<Vec<_>>());
        if existing.is_none() { selection.project.set(Some(0)); }
        let name = cx.new(|cx| InputState::new(window, cx)
            .default_value(existing.as_ref().map_or("", |plan| plan.name.as_str()).to_owned())
            .placeholder("例如：晨间改动摘要"));
        let prompt = cx.new(|cx| TextareaState::new(window, cx).placeholder("告诉 Agent 每次要检查什么、结果怎么写。"));
        prompt.update(cx, |prompt, cx| prompt.set_value(existing.as_ref().map_or("", |plan| plan.prompt.as_str()).to_owned(), window, cx));
        let time = cx.new(|cx| InputState::new(window, cx).placeholder("09:30").default_value(
            existing.as_ref().map_or_else(|| "09:30".into(), |plan| plan.time.format("%H:%M").to_string())));
        let project_names = projects.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>();
        let owner = cx.entity().downgrade();
        let form = Rc::new(AutoForm { name: name.clone(), prompt, time, selection });
        let save_offers = offers.clone();
        let save = Rc::new(move |form: &AutoForm, window: &mut Window, cx: &mut App| {
            let name = form.name.read(cx).value();
            let prompt = form.prompt.read(cx).value();
            let time = form.time.read(cx).value();
            let Some(project_index) = form.selection.project.get() else { return; };
            let Some((_, project)) = projects.get(project_index) else { return; };
            let repeat = REPEATS[form.selection.repeat.get()];
            let (triggers, actions) = &save_offers[project_index];
            let trigger = form.selection.trigger.borrow().clone().filter(|point| triggers.iter().any(|offer| offer.point == *point));
            let after = form.selection.after.borrow().clone().filter(|point| actions.iter().any(|offer| offer.point == *point));
            if repeat == Repeat::Plugin && trigger.is_none() {
                window.push_notification("请选择触发条件；提供它的插件可能已停用", cx);
                return;
            }
            let binding=if form.selection.agent.get()==2 {
                let choices=form.selection.jobs.borrow();
                let Some(mut binding)=form.selection.choice.get().and_then(|index|choices.get(&project_index)?.get(index)).cloned() else{return};
                if form.selection.approved.get()==0 {return;}
                binding.approved=form.selection.approved.get()>=2;
                binding.background=form.selection.approved.get()==3 && repeat!=Repeat::Plugin && after.is_none();
                binding.diagnose=match form.selection.diagnosis.get(){1=>Some("pi".into()),2=>Some("codex".into()),_=>None};
                Some(binding)
            } else {None};
            if name.trim().is_empty() || binding.is_none() && prompt.trim().is_empty() || name.chars().count() > 80 || prompt.chars().count() > 8000 {
                window.push_notification("请输入任务名称（最多 80 字）和任务说明（最多 8000 字）", cx);
                return;
            }
            let time = match chrono::NaiveTime::parse_from_str(&time, "%H:%M") {
                Ok(time) => time,
                Err(_) if repeat == Repeat::Plugin => NaiveTime::from_hms_opt(9, 30, 0).unwrap(),
                Err(_) => {
                    window.push_notification("时间请使用 24 小时格式，例如 09:30", cx);
                    return;
                }
            };
            let _ = owner.update(cx, |this, cx| {
                let Some(mut next) = this.automation.journal.clone() else { return; };
                let previous = id.and_then(|id| next.plans.iter().position(|plan| plan.id == id));
                if id.is_some() && previous.is_none() { return; }
                if previous.is_none() { next.sequence += 1; }
                let weekday = form.selection.weekday.get() as u8;
                let since = previous.and_then(|index| {
                    let old = &next.plans[index];
                    (old.time == time && old.repeat == repeat && old.weekday == weekday && old.trigger == trigger).then_some(old.since)
                }).unwrap_or_else(now_ms);
                let agent_id = ["pi", "codex", "plugin"][form.selection.agent.get()];
                let model_route = match previous.map(|i| &next.plans[i]) {
                    Some(old) if old.agent == agent_id => old.model_route.clone(),
                    _ => cx.global::<AgentHost>().catalog.default_model.clone().filter(|r|r.0.starts_with("pg-")),
                };
                let plan = Plan { model_route, id: id.unwrap_or(next.sequence), name: name.trim().to_owned(),
                    project: project.clone(), agent: ["pi", "codex","plugin"][form.selection.agent.get()].to_owned(),
                    job:binding.clone(),
                    repeat, weekday, time, prompt: if binding.is_some(){String::new()}else{prompt.trim().to_owned()},
                    enabled: binding.is_none() && previous.is_some_and(|index| next.plans[index].enabled), since,
                    trigger: if repeat == Repeat::Plugin { trigger } else { None }, after };
                if let Some(index) = previous && next.plans[index].trigger != plan.trigger { this.automation.checked.remove(&plan.id); }
                let once=binding.is_some() && form.selection.approved.get()==1;
                let saved_id=plan.id;
                if let Some(index) = previous { next.plans[index] = plan; }
                else { next.plans.insert(0, plan); }
                if this.auto_save(next, window, cx) {
                    if id.is_none() { this.automation.filter = Filter::All; }
                    window.close_dialog(cx);
                    if once {
                        this.start_once(saved_id,window,cx);
                        return;
                    }
                    window.push_notification(if id.is_some() { "已保存修改" } else { "已保存为暂停，可从任务菜单启用" }, cx);
                }
            });
        });
        let save_focus = cx.focus_handle().tab_index(0);
        let cancel_focus = cx.focus_handle().tab_index(0);
        let menu_focus: [FocusHandle; 9] = std::array::from_fn(|_| cx.focus_handle());
        let select_focus: [FocusHandle; 9] = std::array::from_fn(|_| cx.focus_handle().tab_index(0));
        let highlight: [Highlight; 9] = std::array::from_fn(|_| Highlight::tabbable());
        let scroll = ScrollHandle::new();
        let clock = TimePicker::new(cx);
        window.open_dialog(cx, move |dialog, window, cx| {
            let project_index = form.selection.project.get();
            let (triggers, actions) = project_index.and_then(|index| offers.get(index)).cloned().unwrap_or_default();
            let by_plugin = REPEATS[form.selection.repeat.get()] == Repeat::Plugin;
            let trigger = form.selection.trigger.borrow().clone().and_then(|point| triggers.iter().find(|offer| offer.point == point).cloned());
            let plugin_mode=form.selection.agent.get()==2;
            if plugin_mode && let Some(index)=project_index && !form.selection.jobs.borrow().contains_key(&index) {
                form.selection.jobs.borrow_mut().insert(index,vec![]);
                let path=job_projects[index].1.clone();
                let selection=form.selection.clone();
                let old=old_job.clone();
                window.spawn(cx,async move |cx|{
                    let result=cx.background_spawn(async move {crate::extensions::jobs::choices(&crate::extensions::root(),&path)}).await;
                    let _=cx.update(|window,cx|{
                        match result {
                            Ok(choices)=>{
                                if choices.is_empty() {window.push_notification("当前项目没有可运行的插件任务，请检查插件权限与工程配置",cx);}
                                if selection.project.get()==Some(index) && let Some(old)=old {
                                    selection.choice.set(choices.iter().position(|item|item.same_preset(&old)));
                                }
                                selection.jobs.borrow_mut().insert(index,choices);
                            }
                            Err(error)=>window.push_notification(error,cx)
                        }
                        window.refresh();
                    });
                }).detach();
            }
            let options=project_index.and_then(|index|form.selection.jobs.borrow().get(&index).cloned()).unwrap_or_default();
            let selected=form.selection.choice.get().and_then(|index|options.get(index));
            let valid_input=if plugin_mode {selected.is_some() && form.selection.approved.get()!=0}else{!form.prompt.read(cx).value().trim().is_empty()};
            let can_save = !form.name.read(cx).value().trim().is_empty() && valid_input
                && (by_plugin || !form.time.read(cx).value().trim().is_empty()) && project_index.is_some()
                && (!by_plugin || trigger.is_some());
            let ok_button = save.clone();
            let ok_form = form.clone();
            let shortcut = save.clone();
            let shortcut_form = form.clone();
            let enter_save = save_focus.clone();
            let enter_cancel = cancel_focus.clone();
            let controls = |key, label, labels: Vec<String>, selected, set: Rc<dyn Fn(usize)>| {
                field(label).child(choice(key, labels, selected, set, &select_focus[key], &menu_focus[key], &highlight[key]))
            };
            let selections = form.selection.clone();
            let project = controls(0, "项目", project_names.clone(), selections.project.get(), Rc::new(move |index| {selections.project.set(Some(index));selections.choice.set(None);selections.approved.set(0);}));
            let selections = form.selection.clone();
            let agent = controls(1, "执行方式", vec!["pi · 不改文件".into(), "Codex · 不改文件".into(),"插件任务".into()], Some(selections.agent.get()), Rc::new(move |index| {selections.agent.set(index);selections.approved.set(0);}));
            let selections=form.selection.clone();
            let preset=controls(6,"插件任务与运行配置",options.iter().map(|item|item.label.clone()).collect(),selections.choice.get(),Rc::new(move |index|{selections.choice.set(Some(index));selections.approved.set(0);}));
            let selections=form.selection.clone();
            let mut grants=vec!["未授权".into(),"仅立即运行一次".into(),"允许按此配置自动运行".into()];
            if !by_plugin && selections.after.borrow().is_none() {grants.push("允许自动运行，退出后由后台调度".into());}
            if selections.approved.get()>=grants.len(){selections.approved.set(0);}
            let approval=controls(7,"此计划的执行权限",grants,Some(selections.approved.get()),Rc::new(move |index|selections.approved.set(index)));
            let selections=form.selection.clone();
            if selections.approved.get()==3 {selections.diagnosis.set(0);}
            let diagnosis=controls(8,"失败诊断 · 只发送分组计数",vec!["关闭，不调用模型".into(),"pi 诊断".into(),"Codex 诊断".into()],Some(selections.diagnosis.get()),Rc::new(move |index|{selections.diagnosis.set(index);selections.approved.set(0);}));
            let selections = form.selection.clone();
            let repeats = REPEATS.iter().take(if triggers.is_empty() && !by_plugin { 3 } else { 4 });
            let first_trigger = triggers.first().map(|offer| offer.point.clone());
            let repeat = controls(2, "重复", repeats.map(|repeat| repeat.label().to_owned()).collect(),
                Some(selections.repeat.get()), Rc::new(move |index| {
                    selections.repeat.set(index);
                    if REPEATS[index] == Repeat::Plugin && selections.trigger.borrow().is_none() { *selections.trigger.borrow_mut() = first_trigger.clone(); }
                }));
            let selections = form.selection.clone();
            let trigger_points = triggers.iter().map(|offer| offer.point.clone()).collect::<Vec<_>>();
            let trigger_field = controls(4, "触发条件", triggers.iter().map(|offer| format!("{} · {}", offer.title, offer.plugin_name)).collect(),
                trigger.as_ref().and_then(|chosen| triggers.iter().position(|offer| offer.point == chosen.point)),
                Rc::new(move |index| *selections.trigger.borrow_mut() = trigger_points.get(index).cloned()));
            let selections = form.selection.clone();
            let after_points = actions.iter().map(|offer| offer.point.clone()).collect::<Vec<_>>();
            let chosen_after = form.selection.after.borrow().clone().and_then(|point| after_points.iter().position(|item| *item == point));
            let after_field = (!actions.is_empty()).then(|| controls(5, "完成后",
                std::iter::once("不做别的".to_owned()).chain(actions.iter().map(|offer| format!("{} · 来自插件「{}」", offer.title, offer.plugin_name))).collect(),
                Some(chosen_after.map_or(0, |index| index + 1)),
                Rc::new(move |index| *selections.after.borrow_mut() = index.checked_sub(1).and_then(|index| after_points.get(index).cloned()))));
            let hint = trigger.as_ref().filter(|_| by_plugin).map(|offer| format!(
                "插件「{}」每 {} 分钟检查一次，只在 Dolina 运行且计划启用时检查；错过的不补。命中时可附一句说明，追加到任务说明末尾。",
                offer.plugin_name, offer.minutes));
            let selections = form.selection.clone();
            let weekly = REPEATS[selections.repeat.get()] == Repeat::Weekly;
            let day = controls(3, "星期", tasks::DAY_NAMES.map(str::to_owned).to_vec(), Some(selections.weekday.get()),
                Rc::new(move |index| selections.weekday.set(index)));
            let stacked = window.viewport_size().width <= px(430.);
            let time = field("时间 · 本机时区").child(auto_input(&form.time, "时间 · 本机时区", window, cx)
                .pr(px(8.)).child(clock.render(&form.time)));
            let pair = |first, second| if stacked { v_flex().child(first).child(second) }
                else { h_flex().items_start().gap(px(10.)).child(first).child(second) };
            let click_form = form.clone();
            let click_save = save.clone();
            let tab_scroll = scroll.clone();
            let mut tab_order = vec![(form.name.read(cx).focus_handle(cx), 2),
                (select_focus[0].clone(), 3), (select_focus[1].clone(), 3), (select_focus[2].clone(), 4)];
            if by_plugin { tab_order.push((select_focus[4].clone(), 4)); }
            else { tab_order.extend([(form.time.read(cx).focus_handle(cx), 4), (clock.trigger.clone(), 4)]); }
            if weekly { tab_order.push((select_focus[3].clone(), 5)); }
            let after_schedule = if weekly || hint.is_some() { 6 } else { 5 };
            if plugin_mode {tab_order.extend([(select_focus[6].clone(),after_schedule),(select_focus[8].clone(),after_schedule+2),(select_focus[7].clone(),after_schedule+3)]);}
            else {tab_order.push((form.prompt.read(cx).focus_handle(cx), after_schedule));}
            let after_schedule=after_schedule+3*usize::from(plugin_mode);
            if after_field.is_some() { tab_order.push((select_focus[5].clone(), after_schedule + 1)); }
            let after_schedule = if after_field.is_some() { after_schedule + 1 } else { after_schedule };
            tab_order.push((cancel_focus.clone(), after_schedule + 2));
            if can_save { tab_order.push((save_focus.clone(), after_schedule + 2)); }
            let navigate = Rc::new(move |backwards, window: &mut Window, cx: &mut App| {
                let current = tab_order.iter().position(|(focus, _)| focus.is_focused(window));
                let (target, index) = &tab_order[next_tab(current, tab_order.len(), backwards)];
                cx.stop_propagation();
                window.focus(target, cx);
                tab_scroll.scroll_to_item(*index);
                window.refresh();
            });
            let backwards = navigate.clone();
            let prompt_focused = form.prompt.read(cx).focus_handle(cx).is_focused(window);
            dialog_base(dialog, window).on_ok(move |_, window, cx| {
                if enter_save.is_focused(window) && can_save { ok_button(&ok_form, window, cx); }
                else if enter_cancel.is_focused(window) { window.close_dialog(cx); }
                false
            }).child(dialog_body(window).id("automation-editor").test_support().key_context(EDITOR_CONTEXT).track_scroll(&scroll)
                .on_action(move |_: &AutomationNextField, window, cx| navigate(false, window, cx))
                .on_action(move |_: &AutomationPreviousField, window, cx| backwards(true, window, cx))
                .on_action(move |_: &AutomationSave, window, cx| {
                    cx.stop_propagation();
                    if can_save { shortcut(&shortcut_form, window, cx); }
                })
                .child(dialog_title(if id.is_some() { Lucide::Pencil } else { Lucide::Clock }, if id.is_some() { "编辑自动化" } else { "新建自动化" }))
                .child(muted("选择项目、执行方式和运行时间。").mt(px(8.)).text_size(px(13.)).line_height(px(18.)))
                .child(field("任务名称").flex_none().child(auto_input(&form.name, "任务名称", window, cx)))
                .child(pair(project, agent).flex_none())
                .child(pair(repeat, if by_plugin { trigger_field } else { time }).flex_none())
                .when(weekly, |body| body.child(if stacked { day } else { day.w(relative(0.5)).flex_none().pr(px(5.)) }))
                .when_some(hint, |body, hint| body.child(div().id("automation-trigger-hint").test_support().flex_none().mt(px(6.))
                    .text_size(px(12.)).line_height(relative(1.5)).text_color(color(theme::FAINT)).child(hint)))
                .when(plugin_mode,|body|body.child(preset.flex_none())
                    .when_some(selected,|body,item|body.child(muted(format!("{} · 运行本地插件代码",item.scope.split(" · ").next().unwrap_or_default())).mt(px(8.))))
                    .child(diagnosis.flex_none()).child(approval.flex_none()))
                .when(!plugin_mode, |body|body.child(field("任务说明").flex_none().child(div().id("automation-prompt").test_support()
                    .child(Textarea::new(&form.prompt).aria_label("任务说明").appearance(false).h(px(96.))
                        .text_size(px(13.5)).rounded(px(10.)).border_1()
                        .border_color(color(if prompt_focused { theme::BORDER_HOVER } else { theme::LINE }))
                        .bg(color(theme::DIALOG_FIELD))))))
                .when_some(after_field, |body, field| body.child(field.flex_none()))
                .child(policy("", if plugin_mode {"插件可运行本地代码及构建脚本。保存后暂停，启用后到点直接运行，无需模型。"}else{"运行时不改文件。需要额外权限时，本次运行停止并留下原因，不会自动授权。"}).flex_none().mt(px(15.)))
                .child(dialog_footer().flex_none().child(close_button("取消", &cancel_focus))
                    .child(div().id("automation-save-target").test_support()
                        .child(dialog_button("save-automation").primary().track_focus(&save_focus).disabled(!can_save)
                        .label(if id.is_some() { "保存修改 ⌘↵" } else { "保存为暂停 ⌘↵" })
                        .on_click(move |_, window, cx| click_save(&click_form, window, cx)))))
                .vertical_scrollbar(&scroll))
        });
        name.update(cx, |name, cx| name.focus(window, cx));
    }

    pub(super) fn open_automation_alert(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if !automation_on() || !self.automation.journal.as_ref().is_some_and(|journal| journal.plans.iter().any(|plan| plan.id == id)) {
            return self.unavailable_alert(window, cx);
        }
        self.show_automation(window, cx);
        self.automation_history(id, window, cx);
    }

    pub(super) fn automation_history(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.automation.journal.as_ref().and_then(|journal| journal.plans.iter().find(|plan| plan.id == id)).cloned() else { return; };
        let project = self.project_title(&plan.project);
        let focus = cx.focus_handle();
        let body_focus = focus.clone();
        let close_focus = cx.focus_handle().tab_index(0);
        let owner = cx.entity().downgrade();
        let links = Rc::new(std::cell::RefCell::new(HashMap::<ConversationId, FocusHandle>::new()));
        let scroll = ScrollHandle::new();
        window.open_dialog(cx, move |dialog, window, cx| {
            let mut runs = owner.upgrade().and_then(|owner| owner.read(cx).automation.journal.as_ref()
                .map(|journal| journal.runs.iter().filter(|run| run.task == id).cloned().collect::<Vec<_>>())).unwrap_or_default();
            runs.sort_by_key(|run| std::cmp::Reverse(run.at));
            let empty = runs.is_empty();
            let tab_scroll = scroll.clone();
            let mut tab_order = Vec::new();
            let rows = runs.into_iter().enumerate().map(|(index, run)| {
                let tint = match run.status { RunStatus::Complete => theme::GREEN, RunStatus::Failed => theme::RED,
                    RunStatus::Running => theme::BLUE, RunStatus::Skipped | RunStatus::Cancelled => theme::FAINT };
                let owner = owner.clone();
                let time = format!("{}{}", tasks::format_time(run.at), if run.manual { " · 手动" } else { "" });
                let mut row = v_flex().py(px(12.)).px(px(14.)).gap(px(5.)).border_1().border_color(color(theme::LINE)).rounded(px(10.))
                    .when(index > 0, |row| row.mt(px(7.)));
                let owner_link=owner.clone();
                row = row.child(h_flex().mt(px(5.)).gap(px(8.)).flex_wrap().child(pill(run.status.label(), tint)).child(muted(time)).child(div().flex_1())
                    .when_some(run.chat.filter(|_| run.status != RunStatus::Running), |row, chat| {
                        let focus = links.borrow_mut().entry(chat).or_insert_with(|| cx.focus_handle().tab_index(0)).clone();
                        tab_order.push((focus.clone(), Some(index + 3)));
                        row.child(h_flex().id(SharedString::from(format!("automation-open-chat-{chat}"))).track_focus(&focus).tab_index(0)
                            .role(Role::Button).aria_label("打开对话").text_color(color(theme::ACCENT_TEXT))
                            .gap(px(3.)).text_size(px(12.)).h(px(24.)).px(px(6.)).rounded(px(6.)).cursor_pointer()
                            .hover(|style| style.bg(color(theme::RAISED)))
                            .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT)))
                            .child("打开对话").child(Icon::new(Lucide::ChevronRight).size(px(11.)))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                owner.update(cx, |this, cx| this.open_automation_chat(chat, window, cx)).ok();
                            }))
                    }));
                if !run.detail.is_empty() { row = row.child(muted(run.detail)); }
                if let Some(state)=run.job.as_ref().and_then(|job|job.diagnosis.as_ref()){row=row.child(muted(state.clone()));}
                if let Some(job)=run.job && let Some(report)=job.report {
                    let owner=owner_link.clone();
                    row=row.child(Button::new(("job-report",index)).label("打开报告").on_click(move |_,window,cx|{
                        window.close_dialog(cx);
                        owner.update(cx,|this,cx|this.open_job_report(&job.binding,report.clone(),window,cx)).ok();
                    }));
                }
                row
            }).collect::<Vec<_>>();
            tab_order.push((close_focus.clone(), None));
            let navigate = Rc::new(move |backwards, window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                let current = tab_order.iter().position(|(focus, _)| focus.is_focused(window));
                let next = next_tab(current, tab_order.len(), backwards);
                let (focus, row) = &tab_order[next];
                window.focus(focus, cx);
                if let Some(row) = row { tab_scroll.scroll_to_item(*row); }
                else { tab_scroll.scroll_to_bottom(); }
                window.refresh();
            });
            let backwards = navigate.clone();
            let enter_close = close_focus.clone();
            let enter_links = links.clone();
            let enter_owner = owner.clone();
            dialog_base(dialog, window).on_ok(move |_, window, cx| {
                if enter_close.is_focused(window) { window.close_dialog(cx); }
                else {
                    let chat = enter_links.borrow().iter().find_map(|(chat, focus)| focus.is_focused(window).then_some(*chat));
                    if let Some(chat) = chat {
                        window.close_dialog(cx);
                        enter_owner.update(cx, |this, cx| this.open_automation_chat(chat, window, cx)).ok();
                    }
                }
                false
            }).child(dialog_body(window).id("automation-history").test_support().key_context(HISTORY_CONTEXT)
                .track_focus(&body_focus).track_scroll(&scroll)
                .on_action(move |_: &AutomationNextField, window, cx| navigate(false, window, cx))
                .on_action(move |_: &AutomationPreviousField, window, cx| backwards(true, window, cx))
                .child(dialog_title(Lucide::Clock, plan.name.clone()))
                .child(h_flex().flex_wrap().mt(px(8.)).gap(px(8.)).child(plan_badge(plan.enabled))
                .when(plan.job.as_ref().is_some_and(|job|!job.approved),|name|name.child(pill("待确认",theme::MUTED)))
                    .child(muted(format!("{project} · {} · {}", plan.job.as_ref().map(|job|job.label.as_str()).unwrap_or_else(||AgentKind::from_id(&plan.agent).map_or("—", |agent| agent.descriptor().label)), schedule(&plan)))))
                .child(muted("运行记录").mt(px(28.)).mb(px(8.)))
                .children(rows).when(empty, |body| body.child(
                    muted("还没运行过。可以回到列表点「立即运行」。").p(px(12.)).rounded(px(10.)).border_1().border_color(color(theme::LINE))))
                .child(dialog_footer().child(close_button("关闭", &close_focus))))
        });
        window.focus(&focus, cx);
    }

    fn delete_automation(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.automation.journal.as_ref().and_then(|journal| journal.plans.iter().find(|plan| plan.id == id)) else { return; };
        let detail = format!("「{}」不再定时运行。已有运行对话不删除。", plan.name);
        let focus = cx.focus_handle();
        let panel = focus.clone();
        let cancel = cx.focus_handle().tab_index(0);
        let confirm = cx.focus_handle().tab_index(0);
        let owner = cx.entity().downgrade();
        let remove = Rc::new(move |window: &mut Window, cx: &mut App| {
            owner.update(cx, |this, cx| {
                let Some(mut next) = this.automation.journal.clone() else { return; };
                if next.running(id) { return; }
                next.plans.retain(|plan| plan.id != id);
                if this.auto_save(next, window, cx) { window.close_dialog(cx); }
            }).ok();
        });
        window.open_dialog(cx, move |dialog, window, _| {
            let enter_remove = remove.clone();
            let click_remove = remove.clone();
            let enter_confirm = confirm.clone();
            let enter_cancel = cancel.clone();
            dialog_base(dialog, window).on_ok(move |_, window, cx| {
                if enter_confirm.is_focused(window) { enter_remove(window, cx); }
                else if enter_cancel.is_focused(window) { window.close_dialog(cx); }
                false
            }).child(dialog_body(window).id("delete-automation").track_focus(&panel)
                .child(dialog_title(Lucide::Trash, "删除计划？"))
                .child(muted(detail.clone()).mt(px(8.)))
                .child(dialog_footer().child(close_button("取消", &cancel))
                    .child(dialog_button("confirm-delete-automation").danger().track_focus(&confirm).label("删除计划")
                        .on_click(move |_, window, cx| { click_remove(window, cx); }))))
        });
        window.focus(&focus, cx);
    }
}

struct AutoForm {
    name: Entity<InputState>,
    prompt: Entity<TextareaState>,
    time: Entity<InputState>,
    selection: Rc<FormSelection>,
}

struct FormSelection {
    project: Cell<Option<usize>>,
    agent: Cell<usize>,
    jobs: std::cell::RefCell<HashMap<usize,Vec<crate::extensions::jobs::Binding>>>,
    choice: Cell<Option<usize>>,
    approved: Cell<usize>,
    diagnosis: Cell<usize>,
    repeat: Cell<usize>,
    weekday: Cell<usize>,
    trigger: std::cell::RefCell<Option<tasks::Point>>,
    after: std::cell::RefCell<Option<tasks::Point>>,
}

const REPEATS: [Repeat; 4] = [Repeat::Daily, Repeat::Weekdays, Repeat::Weekly, Repeat::Plugin];

fn field(label: &'static str) -> gpui_kit::Div {
    v_flex().flex_1().min_w_0().mt(px(16.)).gap(px(6.)).child(muted(label).line_height(px(18.)))
}
fn auto_input(input: &Entity<InputState>, label: &'static str, window: &Window, cx: &App) -> gpui_kit::Div {
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    h_flex().min_w_0().h(px(36.)).px(px(2.)).rounded(px(10.)).border_1()
        .border_color(color(if focused { theme::BORDER_HOVER } else { theme::LINE })).bg(color(theme::DIALOG_FIELD))
        .child(Input::new(input).aria_label(label).appearance(false).flex_1().min_w_0().text_size(px(13.5)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimeColumn { Hour, Minute }

impl TimeColumn {
    fn count(self) -> u32 { if self == Self::Hour { 24 } else { 60 } }
    fn get(self, time: NaiveTime) -> u32 { if self == Self::Hour { time.hour() } else { time.minute() } }
    fn set(self, time: NaiveTime, value: u32) -> NaiveTime {
        if self == Self::Hour { time.with_hour(value) } else { time.with_minute(value) }.unwrap_or(time)
    }
}

#[derive(Clone)]
struct TimePicker {
    trigger: FocusHandle,
    focus: FocusHandle,
    cursor: Rc<Cell<Option<(TimeColumn, u32)>>>,
    hours: ScrollHandle,
    minutes: ScrollHandle,
}

impl TimePicker {
    fn new(cx: &mut App) -> Self {
        Self { trigger: cx.focus_handle().tab_index(0), focus: cx.focus_handle(),
            cursor: Rc::new(Cell::new(None)), hours: ScrollHandle::new(), minutes: ScrollHandle::new() }
    }

    fn scroll(&self, column: TimeColumn) -> &ScrollHandle {
        if column == TimeColumn::Hour { &self.hours } else { &self.minutes }
    }

    fn current(input: &Entity<InputState>, cx: &App) -> NaiveTime {
        NaiveTime::parse_from_str(&input.read(cx).value(), "%H:%M")
            .unwrap_or_else(|_| NaiveTime::from_hms_opt(9, 30, 0).unwrap())
    }

    fn select(input: &Entity<InputState>, column: TimeColumn, value: u32, window: &mut Window, cx: &mut App) {
        let value = column.set(Self::current(input, cx), value).format("%H:%M").to_string();
        input.update(cx, |input, cx| input.set_value(value, window, cx));
    }

    fn move_to(&self, column: TimeColumn, value: u32, window: &mut Window) {
        self.cursor.set(Some((column, value)));
        self.scroll(column).scroll_to_item(value as usize);
        window.refresh();
    }

    fn step(&self, time: NaiveTime, change: i32, window: &mut Window) {
        let (column, value) = self.cursor.get().unwrap_or((TimeColumn::Hour, time.hour()));
        self.move_to(column, (value as i32 + change).rem_euclid(column.count() as i32) as u32, window);
    }

    fn render(&self, input: &Entity<InputState>) -> Popover {
        let trigger_focus = self.trigger.clone();
        let popup_focus = self.focus.clone();
        let opened = self.clone();
        let start_value = input.clone();
        let picker = self.clone();
        let input = input.clone();
        Popover::new("automation-clock").anchor(Anchor::TopRight).offset(px(4.)).appearance(false).track_focus(&popup_focus)
            .trigger(Trigger::new(move |open| {
                icon_button("automation-clock-entry", Lucide::Clock, 22.).test_support().track_focus(&trigger_focus)
                    .tab_index(0).aria_label("选择运行时间").aria_expanded(open).role(Role::Button)
                    .text_color(color(theme::TEXT)).focus_visible(|style| style.border_1().border_color(color(theme::ACCENT)))
                    .into_any_element()
            }))
            .on_open_change(move |open, _, cx| {
                opened.cursor.set(None);
                if *open {
                    let start = Self::current(&start_value, cx);
                    opened.hours.scroll_to_top_of_item(start.hour().saturating_sub(2) as usize);
                    opened.minutes.scroll_to_top_of_item(start.minute().saturating_sub(2) as usize);
                }
            })
            .content(move |_, _, cx| {
                let time = Self::current(&input, cx);
                let column = |column, label| picker.render_column(column, label, time, &input);
                let up = picker.clone();
                let down = picker.clone();
                let left = picker.clone();
                let right = picker.clone();
                let accept = picker.clone();
                let accept_input = input.clone();
                let popup = cx.entity();
                h_flex().id("automation-time-picker").test_support().key_context(TIME_CONTEXT).track_focus(&picker.focus)
                    .gap(px(5.)).p(px(4.)).rounded(px(8.)).border_1().border_color(color(theme::LINE)).bg(color(theme::DIALOG))
                    .child(column(TimeColumn::Hour, "小时")).child(column(TimeColumn::Minute, "分钟"))
                    .on_action(move |_: &TimePrevious, window, cx| { cx.stop_propagation(); up.step(time, -1, window); })
                    .on_action(move |_: &TimeNext, window, cx| { cx.stop_propagation(); down.step(time, 1, window); })
                    .on_action(move |_: &TimeHour, window, cx| { cx.stop_propagation(); left.move_to(TimeColumn::Hour, time.hour(), window); })
                    .on_action(move |_: &TimeMinute, window, cx| { cx.stop_propagation(); right.move_to(TimeColumn::Minute, time.minute(), window); })
                    .on_action(move |_: &TimeAccept, window, cx| {
                        cx.stop_propagation();
                        let Some((column, value)) = accept.cursor.get() else { return; };
                        Self::select(&accept_input, column, value, window, cx);
                        if column == TimeColumn::Hour { accept.move_to(TimeColumn::Minute, time.minute(), window); }
                        else { popup.update(cx, |state, cx| state.dismiss(window, cx)); }
                    })
            })
    }

    fn render_column(&self, column: TimeColumn, label: &'static str, time: NaiveTime, input: &Entity<InputState>) -> AnyElement {
        v_flex().gap(px(3.)).child(div().text_center().text_size(px(11.)).text_color(color(theme::MUTED)).child(label))
            .child(v_flex().id(label).w(px(48.)).h(px(144.)).overflow_y_scroll().track_scroll(self.scroll(column))
                .children((0..column.count()).map(|value| {
                    let selected = column.get(time) == value;
                    let active = self.cursor.get() == Some((column, value));
                    let input = input.clone();
                    let picker = self.clone();
                    h_flex().id((label, value)).test_support().h(px(24.)).flex_none().justify_center()
                        .role(Role::Button).aria_label(format!("{value:02} {label}")).rounded(px(4.))
                        .border_1().border_color(if active { color(theme::ACCENT) } else { gpui_kit::transparent_black() })
                        .text_size(px(13.)).cursor_pointer()
                        .when(selected, |row| row.bg(alpha(theme::ACCENT, 0.14)).text_color(color(theme::ACCENT_TEXT)))
                        .hover(|style| style.bg(color(theme::HOVER))).child(format!("{value:02}"))
                        .on_click(move |_, window, cx| {
                            Self::select(&input, column, value, window, cx);
                            window.focus(&picker.focus, cx);
                            window.refresh();
                        })
                }))).into_any_element()
    }
}
fn next_tab(current: Option<usize>, count: usize, backwards: bool) -> usize {
    match current {
        Some(index) if backwards => (index + count - 1) % count,
        Some(index) => (index + 1) % count,
        None if backwards => count - 1,
        None => 0,
    }
}
fn choice(key: usize, labels: Vec<String>, selected: Option<usize>, set: Rc<dyn Fn(usize)>, trigger: &FocusHandle, focus: &FocusHandle, highlight: &Highlight) -> Popover {
    let title = selected.and_then(|index| labels.get(index)).cloned().unwrap_or_else(|| "请选择…".into());
    let entries = labels.into_iter().enumerate().map(|(index, label)| {
        let select = set.clone();
        Entry::Item(Item::choice(label, selected == Some(index), move |window, _| { select(index); window.refresh(); }))
    }).collect();
    let trigger = trigger.clone();
    menu::action_menu(("auto-choice", key), focus, highlight, move |open| {
        h_flex().id(("auto-choice-trigger", key)).track_focus(&trigger).w_full().min_w_0().tab_index(0).role(Role::Button).aria_label(title.clone())
            .aria_expanded(open).h(px(36.)).px(px(12.)).gap(px(6.)).justify_between().rounded(px(10.)).border_1()
            .border_color(color(theme::LINE)).bg(color(theme::DIALOG_FIELD)).text_size(px(13.)).cursor_pointer()
            .child(div().min_w_0().truncate().child(title)).child(Icon::new(Lucide::ChevronDown).size(px(14.)).text_color(color(theme::MUTED)))
            .into_any_element()
    }, entries)
}
fn dialog_base(dialog: Dialog, window: &Window) -> Dialog {
    dialog.centered().width((window.viewport_size().width - px(32.)).min(px(528.))).entrance(DialogEntrance::Fade)
        .close_button(false).rounded(px(16.)).p(px(18.)).bg(color(theme::DIALOG))
}
fn dialog_body(window: &Window) -> gpui_kit::Stateful<gpui_kit::Div> {
    let outer_spacing = px(2. * (16. + 18. + 1.));
    v_flex().id("automation-dialog-content").min_w_0().min_h_0()
        .max_h((window.viewport_size().height - outer_spacing).max(px(140.))).overflow_y_scroll()
}
fn dialog_title(glyph: Lucide, title: impl Into<SharedString>) -> gpui_kit::Div {
    h_flex().gap(px(8.)).text_size(px(15.)).font_weight(FontWeight::SEMIBOLD)
        .child(Icon::new(glyph).size(px(16.))).child(title.into())
}
fn dialog_footer() -> gpui_kit::Div {
    h_flex().mt(px(18.)).gap(px(8.)).justify_end().flex_wrap()
}
fn dialog_button(id: &'static str) -> Button {
    Button::new(id).h(px(32.)).px(px(14.)).rounded(px(9.)).text_size(px(13.5))
}
fn close_button(label: &'static str, focus: &FocusHandle) -> Button {
    dialog_button("close-automation-dialog").outline().track_focus(focus).label(label)
        .on_click(|_, window, cx| window.close_dialog(cx))
}

fn page_title(label: &'static str) -> gpui_kit::Div {
    div().text_size(px(22.)).line_height(px(31.)).font_weight(FontWeight::SEMIBOLD).child(label)
}
fn plan_column(viewport: Pixels) -> Pixels {
    let gutter = if viewport <= px(900.) { 24. } else { 40. };
    let span = f32::from((viewport - px(RAIL_WIDTH)).min(px(1000.))) - 2. * gutter - 2. - 2. * 16. - 2. * 16. - 62.;
    px((span * 0.43 / 1.43).max(150.))
}
fn muted(label: impl Into<SharedString>) -> gpui_kit::Div {
    div().text_size(px(12.5)).line_height(relative(1.6)).text_color(color(theme::MUTED)).child(label.into())
}
fn clock_tile(size: f32) -> gpui_kit::Div {
    h_flex().size(px(size)).flex_none().justify_center().rounded(px(9.))
        .bg(alpha(theme::ACCENT, 0.11)).text_color(color(theme::ACCENT_TEXT)).child(Icon::new(Lucide::Clock).size(px(15.)))
}
fn pill(label: &'static str, tint: theme::Tone) -> gpui_kit::Div {
    h_flex().h(px(20.)).px(px(8.)).gap(px(5.)).rounded_full().flex_none()
        .bg(alpha(tint, 0.12)).text_color(color(tint)).text_size(px(11.5))
        .child(div().size(px(5.)).rounded_full().bg(color(tint))).child(label)
}
fn plan_badge(enabled: bool) -> gpui_kit::Div {
    if enabled { pill("已启用", theme::GREEN) } else { pill("已暂停", theme::FAINT) }
}
fn policy(title: &'static str, detail: &'static str) -> gpui_kit::Div {
    h_flex().items_start().gap(px(10.)).px(px(14.)).py(px(13.)).rounded(px(12.)).bg(color(theme::LANE))
        .border_1().border_color(color(theme::LINE_SOFT))
        .child(Icon::new(Lucide::Shield).size(px(14.)).flex_none().mt(px(3.)).text_color(color(theme::ACCENT_TEXT)))
        .child(v_flex().min_w_0().when(!title.is_empty(), |body| body.child(div().text_size(px(12.5))
            .line_height(px(20.)).text_color(color(theme::TEXT_2)).font_weight(FontWeight::MEDIUM).child(title)))
            .child(muted(detail)))
}

fn trigger_offer(plan: &Plan) -> Option<points::Offer> {
    let trigger = plan.trigger.as_ref()?;
    points::automation_triggers(&crate::extensions::root(), &plan.project).into_iter().find(|offer| offer.point == *trigger)
}

fn schedule(plan: &Plan) -> String {
    if plan.repeat != Repeat::Plugin { return plan.schedule(); }
    trigger_offer(plan).map_or_else(|| "插件已停用 · 每 — 分钟检查".into(), |offer| format!("{} · 每 {} 分钟检查", offer.title, offer.minutes))
}

fn next_run(plan: &Plan) -> String {
    if plan.repeat != Repeat::Plugin { return plan.next_label(now_ms()); }
    format!("下次：插件「{}」命中时", trigger_offer(plan).map_or_else(|| "—".to_owned(), |offer| offer.plugin_name))
}

pub(super) fn automation_on() -> bool {
    crate::plugins::is_active(&crate::extensions::root(), points::AUTOMATION)
}
