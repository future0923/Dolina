//! One conversation: the rows the window shows, and the agent stage behind them.
//!
//! The stage's driver turns the agent's frames into chat items. This entity
//! only turns those items into rows and keeps what is purely visual: open
//! steps, entrance animations, markdown views, dialog deadlines.
//!
//! The agent starts on the first prompt, or right away for a reopened session
//! so it can report the saved model and usage, and is released again once the
//! session is idle and out of view.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use agent_core::{
    Activity, AgentCommand, AgentDescriptor, Answer, ApprovalChoice, ChatOption, ChatState, ConversationMeta, DriverOptions, Effort, ItemChange, ItemKind,
    Launch, Level, ModelInfo, NativeResume, PermissionMode, Question, QuestionAnswer, SessionCommand, Signal, StageLog, StageRunner, Tool, ToolStatus,
    Todo, TodoStatus, UserMessage,
};
use gpui_kit::component::message_scroller::MessageScrollerState;
use gpui_kit::component::input::InputContent;
use gpui_kit::component::text::{TextViewMotion, TextViewState};
use gpui_kit::{App, AppContext as _, Context, Entity, EventEmitter, SharedString, Subscription, Task};

use crate::agents::AgentKind;
use crate::attachments::{self, Attachment};
use crate::host::{AgentFix, AgentHost, stage_dir};
use crate::{queue_journal, store};

pub(crate) mod approval;
pub(crate) mod command_rule;
pub(crate) mod handoff_context;
mod delegation;
mod delegated_teams;
mod team_history;
mod changes;
pub(crate) mod command_watch;
mod message_edit;
mod turn_detail;
mod step_groups;

pub(crate) use turn_detail::TurnTail;
pub(crate) use changes::ChangeScope;
pub(crate) use message_edit::MessageEdit;

/// Agent output is applied at most once per frame.
const FRAME: Duration = Duration::from_millis(16);
static NEXT_PROMPT: AtomicU64 = AtomicU64::new(0);
type QueuedPrompt = (u64, UserMessage, PathBuf);
type ModelSettings = (Option<ModelInfo>, Effort);

struct RunFailure {
    row: u64,
    title: &'static str,
    detail: String,
    handled: bool,
}

struct ModelFeedback {
    before: ModelSettings,
    confirmed: Option<ModelSettings>,
}

fn model_change_text(before: &ModelSettings, after: &ModelSettings) -> Option<String> {
    let mut changes = Vec::new();
    let key = |model: &Option<ModelInfo>| model.as_ref().map(|model| (model.provider.clone(), model.id.clone()));
    if key(&before.0) != key(&after.0) {
        let (with_source, with_id) = before.0.as_ref().zip(after.0.as_ref()).map_or((false, false), |(old, new)| {
            let different_source = old.provider != new.provider;
            (different_source, !different_source && crate::pane::model_display_name(old) == crate::pane::model_display_name(new))
        });
        let label = |model: &Option<ModelInfo>| model.as_ref().map_or_else(|| "未设置".into(), |model| {
            let name = crate::pane::model_display_name(model);
            if with_source { format!("{name}（{}）", crate::pane::model_source(model)) }
            else if with_id { format!("{name}（{}）", model.id) }
            else { name }
        });
        changes.push(format!("模型：{} → {}", label(&before.0), label(&after.0)));
    }
    if before.1 != after.1 {
        changes.push(format!("思考强度：{} → {}", crate::pane::effort_label(before.1), crate::pane::effort_label(after.1)));
    }
    (!changes.is_empty()).then(|| changes.join(" · "))
}

#[test]
fn model_feedback_lists_only_changed_fields_on_one_line() {
    let model = |id: &str| Some(ModelInfo { id: id.into(), name: id.into(), provider: "test".into(), ..Default::default() });
    let old = (model("A"), Effort::Medium);
    assert_eq!(model_change_text(&old, &old), None);
    assert_eq!(model_change_text(&old, &(model("B"), Effort::Medium)).as_deref(), Some("模型：A → B"));
    assert_eq!(model_change_text(&old, &(model("A"), Effort::High)).as_deref(), Some("思考强度：中 → 高"));
    assert_eq!(model_change_text(&old, &(model("B"), Effort::High)).as_deref(), Some("模型：A → B · 思考强度：中 → 高"));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Submission {
    Send,
    FollowUp,
    Steer,
}

/// The request the bottom panel shows in place of the composer.
pub enum Pending<'a> {
    Approval { item_id: u64, tool: &'a Tool },
    Dialog { item_id: u64, question: &'a Question, deadline: Option<Instant> },
}

/// One row of the timeline: a chat item and how it is shown.
/// An MCP write call Dolina asked about or let through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct McpCall {
    /// The display name is never used for matching a tool or looking up grants.
    pub source: Option<String>,
    pub server: String,
    pub tool: String,
    /// The project path a project approval covers.
    pub project: Option<String>,
    /// The app an app approval covers.
    pub app: Option<String>,
    pub state: McpState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum McpState {
    /// Waiting for the user to answer this prompt.
    Waiting(u64),
    Decided(crate::extensions::approval::Outcome),
}

pub struct Item {
    pub id: u64,
    pub sent_at: Option<u64>,
    pub kind: ItemKind,
    pub attachments: Vec<Attachment>,
    /// The rendered reply, for `Assistant` items.
    pub markdown: Option<Entity<TextViewState>>,
    pub expanded: bool,
    /// How many trailing output lines arrived in the latest live update, and when.
    pub fresh_lines: Option<(usize, Instant)>,
    pub(crate) watch: Option<Box<command_watch::Watch>>,
    /// When a question answers itself.
    pub deadline: Option<Instant>,
    /// When the current command approval appeared, not when its tool row first appeared.
    approval_since: Option<Instant>,
    /// When the row appeared during this run. Rows read from history have none and do not animate in.
    pub born: Option<Instant>,
    /// When the row was last expanded or collapsed.
    pub toggled: Option<Instant>,
    pub images_panel: Option<(bool, Instant)>,
}

pub struct PlanBar {
    pub id: u64,
    pub todos: Vec<Todo>,
    pub opened: bool,
    pub shown: Instant,
    pub leaving: Option<Instant>,
    pub toggled: Option<Instant>,
    pub previous_count: usize,
    pub changed: Option<Instant>,
    pub changed_rows: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Idle,
    Running,
    NeedsApproval,
}

pub enum SessionEvent {
    /// A tool that can change files finished, or a run settled.
    FilesMayHaveChanged,
    /// Messages pulled back out of the agent's queue by "stop", for the composer.
    RestoreDraft(String),
    Notify(SharedString),
    GroupReply { member: String, message: String },
    /// Title, file, status, or model changed: the sidebar should redraw.
    Updated,
    /// A run ended on its own (not stopped by the user).
    Finished,
    RunFailed(u64),
    AutomationAcknowledged(agent_core::ConversationId),
    Cloned { source: store::SessionSummary },
    HandedOff { target: AgentKind, stage: usize },
    /// A message carrying these delegation results was sent or queued.
    CarrySent(Vec<crate::crew_run::ReportRef>),
}

/// What the sidebar shows of a session, to tell when it needs redrawing.
#[derive(PartialEq)]
struct Shown {
    title: Option<String>,
    file: Option<String>,
    activity: Activity,
    pending: Option<u64>,
    running: bool,
    has_process: bool,
    model: Option<String>,
    reading: bool,
}

/// Only new conversations need a choice. After the first send, the regular
/// conversation record already stores the owning project and actual cwd.
#[derive(Default, PartialEq, Eq)]
pub(crate) enum WorkTarget {
    #[default]
    Direct,
    New,
    Creating,
    Linked(Box<crate::git::worktree::Checkout>),
}

pub struct Session {
    pub cwd: PathBuf,
    pub extra_dirs: Vec<PathBuf>,
    pub agent: AgentKind,
    pub items: Vec<Item>,
    rows: HashMap<u64, usize>,
    fork_note_row: Option<usize>,
    pub plan: Option<PlanBar>,
    pending_plan: Option<u64>,
    pub gate: bool,
    pub scroller: Entity<MessageScrollerState>,
    pub branch: Option<String>,
    /// Finished while the user was looking elsewhere.
    pub unread: bool,
    /// Time of the latest activity, retained when its tab is opened or closed.
    pub modified: Option<SystemTime>,
    pub loading: bool,
    member_history: Option<PathBuf>,
    archived_preview: Option<String>,
    pub(crate) message_edit: Option<MessageEdit>,
    /// Waiting for the agent to report the saved model and usage of a reopened session.
    pub reading_state: bool,
    /// The composer text while another session is in view.
    pub draft: InputContent,
    pub draft_attachments: Vec<Attachment>,
    pub(crate) composer_job: Option<crate::pane::composer_plugins::Job>,
    pub(crate) task_card: Option<crate::task_sources::Card>,
    pub(crate) message_blocks: crate::message_blocks::Cards,
    pub(crate) task_card_busy: bool,
    pub(crate) task_field_editors: std::collections::BTreeMap<String, Entity<gpui_kit::component::input::InputState>>,
    pub(crate) task_duplicate_editor: Option<Entity<gpui_kit::component::input::InputState>>,
    pub(crate) task_card_editor: Option<Entity<gpui_kit::component::input::TextareaState>>,
    pub(crate) project_commands: Option<(PathBuf, Vec<AgentCommand>)>,
    record: Option<ConversationMeta>,
    /// Set on a group chat: the members, rounds and summaries live here.
    pub(crate) group: Option<crate::group::Group>,
    /// Native participants retained only until the parent finishes its current turn.
    pub(crate) development_root: Option<std::sync::Arc<tempfile::TempDir>>,
    // Anchor the team's first tool row for this turn. A steer also inserts a
    // User row, but does not end the underlying agent turn.
    pub(crate) development_user: Option<u64>,
    pub(crate) development_job: Option<uuid::Uuid>,
    pub(crate) development_result: Option<(uuid::Uuid, AgentKind, PathBuf, PermissionMode, String)>,
    persistence: agent_core::SessionPersistence,
    member_requests: VecDeque<delegation::MemberRequest>,
    pub(crate) inherited: bool,
    pub(crate) development_members: Vec<Entity<Session>>,
    pending_delegations: HashMap<uuid::Uuid, delegated_teams::Batch>,
    // Development teams use the user row. Each general delegation owns its tool row.
    pub(crate) development_log: std::collections::BTreeMap<u64, crate::workspace::subagents::Team>,
    /// Written into the record when this conversation first registers.
    pub(crate) link: Option<agent_core::GroupLink>,
    pub(crate) origin_group: Option<agent_core::GroupOrigin>,
    /// A group chat's record, sent ahead of the first message of a single chat continued from it.
    carry: Option<String>,
    /// Delegation results inside `carry`, confirmed once the message carrying them goes out.
    carry_reports: Vec<crate::crew_run::ReportRef>,
    /// The title a continued or executing chat registers with, instead of its first line.
    title_hint: Option<String>,
    resume: Option<NativeResume>,
    native_observed: bool,
    recovery_error: Option<String>,
    failures: Vec<RunFailure>,
    pending_jump: Option<u64>,
    pub(crate) search_hit: Option<(u64, Instant)>,
    /// Browsing and reading saved model settings never update the index.
    wrote_conversation: bool,
    awaiting_fork: bool,
    runner: StageRunner,
    extension_stage: Option<crate::extensions::Stage>,
    pending_instructions: Option<crate::extensions::base_prompt::Snapshot>,
    extension_dialog: Option<crate::extensions::approval::Dialog>,
    extension_approval: Option<crate::extensions::approval::Prompt>,
    /// When the current Dolina prompt appeared.
    extension_since: Option<Instant>,
    /// MCP write calls Dolina asked about or let through, by the agent's tool call id.
    mcp_calls: HashMap<String, McpCall>,
    /// Decisions whose tool call has not shown up in the timeline yet, with the polls left to wait.
    mcp_unmatched: Vec<(crate::extensions::approval::Event, u8)>,
    grants: approval::Grants,
    extension_poll: Option<Task<()>>,
    /// Names this conversation's 「正在控制」 badge.
    badge_owner: u64,
    extension_stamp: Option<(u64, u64, Vec<crate::extensions::project_sources::Review>, PathBuf, bool, crate::extensions::Overrides, bool)>,
    pub(crate) extension_overrides: crate::extensions::Overrides,
    computer_app: Option<String>,
    turn_jobs: Vec<Task<()>>,
    open_code_stream: Option<agent_acp::OpenCodeStream>,
    open_code_recovery: Option<Task<()>>,
    open_code_subagents: HashMap<String, Task<()>>,
    pending_launch: Option<(UserMessage, PathBuf)>,
    pending_claude_warnings: Vec<String>,
    scheduled: Option<QueuedPrompt>,
    follow_ups: VecDeque<QueuedPrompt>,
    follow_ups_ready: bool,
    follow_ups_paused: bool,
    restored_queue: bool,
    uncertain_messages: BTreeSet<u64>,
    dispatched: Vec<QueuedPrompt>,
    queue_read_failed: bool,
    model_feedback: Option<ModelFeedback>,
    model_feedback_task: Option<Task<()>>,
    model_picker_active: bool,
    route: Option<ModelInfo>,
    launched: Option<agent_core::ModelInjection>,
    model_bridges: Vec<crate::model_config::bridge::Bridge>,
    compaction_focus: Option<String>,
    context_progress: bool,
    /// Whether the timeline shows the message that waits for its agent to start.
    launch_row: bool,
    launch_since: Option<Instant>,
    compaction_timeout: Option<Task<()>>,
    usage_snapshot: Option<(AgentKind, String, crate::context_usage::Supplement)>,
    usage_task: Option<Task<()>>,
    pending_handoff: Option<(AgentKind, PermissionMode, String)>,
    handoff_timeout: Option<Task<()>>,
    handoff_rows: HashMap<u64, usize>,
    launch_timeout: Option<Task<()>>,
    search_wait: Option<Task<()>>,
    /// Ends the process when a stopped turn outlasts the agent's grace.
    stop_deadline: Option<Task<()>>,
    changed_rows: BTreeSet<usize>,
    /// Turns whose details are unfolded, by the user message that started them.
    turn_details: BTreeSet<u64>,
    pub(crate) review_changes: changes::SessionChanges,
    #[cfg(target_os = "macos")]
    pub(crate) isolated: Option<crate::workspace::delivery::Run>,
    pub(crate) work_target: WorkTarget,
    pub(crate) recall_open: BTreeSet<u64>,
    turn_toggled: Option<(u64, Instant)>,
    pub(crate) card_cache: std::cell::RefCell<crate::timeline::CardCache>,
    /// Step groups the user opened, by the id of their head row.
    pub(crate) step_groups: crate::timeline::step_plan::OpenGroups,
    /// The live row, finished turns and whether a wait line shows, as last measured.
    turn_marks: (Option<usize>, usize, bool),
    /// The wait line under the running turn, keyed by its text and the row it follows, and when it appeared.
    wait_since: Option<((String, Option<u64>), Instant)>,
    appended_rows: usize,
    shown: Option<Shown>,
    _subscriptions: Vec<Subscription>,
    _io_task: Option<Task<()>>,
}

impl EventEmitter<SessionEvent> for Session {}

fn extract_attachments(kind: &mut ItemKind) -> Vec<Attachment> {
    if let ItemKind::User { text } = kind {
        if let Some((visible, _)) = text.split_once(HANDOFF_MARKER) { *text = visible.to_owned(); }
        let (original, hits) = crate::extensions::knowledge::split_context(text);
        let (body, attachments) = attachments::split(original);
        if !attachments.is_empty() { *text = crate::extensions::knowledge::attach_context(body.to_owned(), &hits); }
        attachments
    } else {
        Vec::new()
    }
}

const HANDOFF_MARKER: &str = "\n\n[Dolina: approved agent handoff]\n";
/// Row id of the message shown while its agent starts. Agents never use it.
pub(crate) const LAUNCH_ROW_ID: u64 = u64::MAX;
const ARCHIVE_BASE: u64 = 1 << 48;
/// How many extension polls (125 ms each) a decision waits for its tool call to reach the timeline.
const MCP_MATCH_POLLS: u8 = 80;

impl Session {
    /// A new conversation in `cwd`. No file exists until the first prompt.
    pub fn new(cwd: PathBuf, cx: &mut Context<Self>) -> Self {
        let agent = cx.global::<AgentHost>().draft_agent();
        let options = DriverOptions { title: None, resume: None, mode: agent.descriptor().default_mode };
        Session::with_options(cwd, agent, options, cx)
    }

    pub(crate) fn restored_update_draft(cwd: PathBuf, agent: AgentKind, mode: Option<PermissionMode>, cx: &mut Context<Self>) -> Self {
        let descriptor = agent.descriptor();
        let mode = mode.filter(|mode| descriptor.mode(*mode).is_some()).unwrap_or(descriptor.default_mode);
        Self::with_options(cwd, agent, DriverOptions { title: None, resume: None, mode }, cx)
    }

    fn with_options(cwd: PathBuf, agent: AgentKind, options: DriverOptions, cx: &mut Context<Self>) -> Self {
        Session {
            cwd,
            extra_dirs: Vec::new(),
            agent,
            items: Vec::new(),
            rows: HashMap::new(),
            fork_note_row: None,
            plan: None,
            pending_plan: None,
            gate: false,
            scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
            branch: None,
            unread: false,
            modified: None,
            loading: false,
            member_history: None,
            archived_preview: None,
            message_edit: None,
            reading_state: false,
            draft: InputContent::new(""),
            draft_attachments: Vec::new(),
            composer_job: None,
            task_card: None,
            message_blocks: Default::default(),
            task_card_busy: false,
            development_root: None,
            development_user: None,
            development_job: None,
            development_result: None,
            persistence: Default::default(),
            member_requests: VecDeque::new(),
            inherited: false,
            development_members: Vec::new(),
            development_log: Default::default(),
            pending_delegations: Default::default(),
            task_field_editors: Default::default(),
            task_duplicate_editor: None,
            task_card_editor: None,
            project_commands: None,
            record: None,
            group: None,
            link: None,
            origin_group: None,
            carry: None,
            carry_reports: vec![],
            title_hint: None,
            resume: None,
            native_observed: false,
            recovery_error: None,
            failures: Vec::new(),
            pending_jump: None,
            search_hit: None,
            wrote_conversation: false,
            awaiting_fork: false,
            runner: StageRunner::new(agent.adapter().create_driver(options), stage_dir()),
            extension_stage: None,
            pending_instructions: None,
            extension_dialog: None,
            extension_approval: None,
            extension_since: None,
            mcp_calls: HashMap::new(),
            mcp_unmatched: Vec::new(),
            grants: Default::default(),
            extension_poll: None,
            badge_owner: {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            extension_stamp: None,
            extension_overrides: Default::default(),
            computer_app: None,
            turn_jobs: Vec::new(),
            open_code_stream: None,
            open_code_recovery: None,
            open_code_subagents: HashMap::new(),
            pending_launch: None,
            pending_claude_warnings: vec![],
            scheduled: None,
            follow_ups: VecDeque::new(),
            follow_ups_ready: false,
            follow_ups_paused: false,
            restored_queue: false,
            uncertain_messages: BTreeSet::new(),
            dispatched: Vec::new(),
            queue_read_failed: false,
            model_feedback: None,
            model_feedback_task: None,
            model_picker_active: false,
            route: None, launched:None, model_bridges: vec![],
            compaction_focus: None,
            context_progress: false,
            launch_row: false,
            launch_since: None,
            compaction_timeout: None,
            usage_snapshot: None,
            usage_task: None,
            pending_handoff: None,
            handoff_timeout: None,
            handoff_rows: HashMap::new(),
            launch_timeout: None,
            search_wait: None,
            stop_deadline: None,
            changed_rows: BTreeSet::new(),
            turn_details: BTreeSet::new(),
            review_changes: changes::SessionChanges::default(),
            #[cfg(target_os = "macos")]
            isolated: None,
            work_target: WorkTarget::Direct,
            recall_open: BTreeSet::new(),
            turn_toggled: None,
            card_cache: Default::default(),
            step_groups: Default::default(),
            turn_marks: (None, 0, false),
            wait_since: None,
            appended_rows: 0,
            shown: None,
            _subscriptions: Vec::new(),
            _io_task: None,
        }
    }

    pub fn can_pick_agent(&self) -> bool {
        self.group.is_none() && !self.has_history() && self.pending_launch.is_none() && !self.runner.has_process() && self.turns() == 0
    }

    /// One member of a group chat: it only reads, in the group's folder, and never shows in the sidebar.
    pub(crate) fn member(cwd: PathBuf, agent: AgentKind, room: Option<agent_core::ConversationId>, cx: &mut Context<Self>) -> Self {
        let options = DriverOptions { title: None, resume: None, mode: crate::group::member_mode(agent) };
        let mut session = Session::with_options(cwd, agent, options, cx);
        session.link = room.map(|room| agent_core::GroupLink::Member { room });
        session
    }

    /// Temporary delegates have their own Dolina transcript. Only Pi needs a
    /// durable native file for the explicit development-member fork operation.
    pub(crate) fn delegate(cwd: PathBuf, agent: AgentKind, room: Option<agent_core::ConversationId>, cx: &mut Context<Self>) -> Self {
        let mut session = Self::member(cwd, agent, room, cx);
        if matches!(agent, AgentKind::Codex | AgentKind::OpenCode | AgentKind::Pi | AgentKind::Claude) {
            session.persistence = agent_core::SessionPersistence::Ephemeral;
        }
        session
    }

    pub(crate) fn development_member(cwd: PathBuf, agent: AgentKind, room: agent_core::ConversationId, cx: &mut Context<Self>) -> Self {
        let mut session = Self::delegate(cwd, agent, Some(room), cx);
        if agent == AgentKind::Pi {
            let dir = store::conversation_store().stages(room).with_file_name("pi-members");
            session.persistence = agent_core::SessionPersistence::Managed(dir);
        }
        session
    }

    /// A stored member, reopened to continue its native session.
    pub(crate) fn reopen_member(summary: &store::SessionSummary, agent: AgentKind, cx: &mut Context<Self>) -> Self {
        let mut session = Session::open(summary, agent, Vec::new(), cx);
        session.link = summary.record.as_ref().and_then(|record| record.group.clone());
        session.set_approval(crate::group::member_mode(agent), cx);
        session
    }

    /// A stored group chat. Its members start again only when a message needs them.
    pub(crate) fn open_room(summary: &store::SessionSummary, agent: AgentKind, cx: &mut Context<Self>) -> Self {
        let options = DriverOptions { title: Some(summary.title.clone()), resume: None, mode: crate::group::member_mode(agent) };
        let mut session = Session::with_options(summary.cwd.clone(), agent, options, cx);
        session.record.clone_from(&summary.record);
        session.route=summary.record.as_ref().and_then(|r|r.model_route.as_ref()).map(|r|{
            cx.global::<AgentHost>().choices(agent,Some(r)).into_iter().find(|m|crate::pane::model_key(m)==*r)
                .unwrap_or_else(||ModelInfo{provider:r.0.clone(),id:r.1.clone(),..Default::default()})
        });
        session.extension_overrides = summary.id().map(crate::extensions::overrides::load).unwrap_or_default();
        session.modified = Some(summary.modified);
        let saved = summary.id().map(|id| crate::group::load(&store::conversation_store().group_file(id)));
        session.group = Some(match saved {
            Some(Ok(saved)) => crate::group::Group::restore(saved),
            Some(Err(error)) => {
                cx.emit(SessionEvent::Notify(format!("无法读取群聊记录：{error}").into()));
                crate::group::Group::empty()
            }
            None => crate::group::Group::empty(),
        });
        let rows = session.group.as_ref().map_or(0, |group| group.entries.len());
        session.scroller.update(cx, |scroller, cx| scroller.reset(rows, cx));
        session
    }

    /// A single chat that starts from a group chat: executing its summary, or continuing with one member.
    pub(crate) fn from_group_chat(cwd: PathBuf, agent: AgentKind, title: String, origin: agent_core::GroupOrigin,
        carry: Option<String>, note: Option<String>, cx: &mut Context<Self>) -> Self {
        let options = DriverOptions { title: Some(title.clone()), resume: None, mode: agent.descriptor().default_mode };
        let mut session = Session::with_options(cwd, agent, options, cx);
        session.origin_group = Some(origin);
        session.carry = carry;
        session.title_hint = Some(title);
        if let Some(note) = note {
            session.runner.note(Level::Info, note);
            session.sync(cx);
        }
        session
    }

    /// Register a group chat before its first round starts.
    pub(crate) fn register_room(&mut self, title: String, project: PathBuf) -> Result<agent_core::ConversationId, String> {
        if let Some(record) = &self.record { return Ok(record.id); }
        let mut record = ConversationMeta::new(title, project, self.cwd.clone(), self.descriptor().id.to_string(), agent_core::now_ms());
        record.group = Some(agent_core::GroupLink::Room);
        store::conversation_store().create(&record).map_err(|error| format!("无法登记群聊：{error}"))?;
        self.record = Some(record);
        self.modified = Some(SystemTime::now());
        if let Err(error) = self.save_extension_overrides() { self.runner.note(Level::Warning, error); }
        Ok(self.record.as_ref().map(|record| record.id).expect("registered"))
    }

    /// Register a chat with delegated work independently of its native agent history.
    pub(crate) fn register_delegation(&mut self, text: &str, project: PathBuf) -> Result<agent_core::ConversationId, String> {
        if let Some(record) = &self.record { return Ok(record.id); }
        let title = self.title_hint.clone().unwrap_or_else(|| store::first_line(text));
        let mut record = ConversationMeta::new(title, project, self.cwd.clone(), self.descriptor().id.to_string(), agent_core::now_ms());
        record.resume.clone_from(&self.resume);
        record.awaiting_first_prompt = record.resume.is_none();
        record.from_group.clone_from(&self.origin_group);
        store::conversation_store().create(&record).map_err(|error| format!("无法保存这次对话：{error}"))?;
        let id = record.id;
        self.record = Some(record);
        self.modified = Some(SystemTime::now());
        if let Err(error) = self.save_extension_overrides() { self.runner.note(Level::Warning, error); }
        Ok(id)
    }

    /// Keep a group chat's record current after a round.
    pub(crate) fn touch_room(&mut self, cx: &mut Context<Self>) {
        self.modified = Some(SystemTime::now());
        let Some(old) = &self.record else { return };
        let mut updated = old.clone();
        updated.agent = self.descriptor().id.to_string();
        updated.updated_at = agent_core::now_ms();
        match store::conversation_store().update(&updated) {
            Ok(()) => self.record = Some(updated),
            Err(error) => log::warn!("could not update group chat {}: {error}", old.id),
        }
        cx.emit(SessionEvent::Updated);
    }

    pub(crate) fn from_group(&self) -> Option<&agent_core::GroupOrigin> {
        self.record.as_ref().and_then(|record| record.from_group.as_ref()).or(self.origin_group.as_ref())
    }

    /// The latest error the agent reported, to explain a member that did not answer.
    pub(crate) fn last_error(&self) -> Option<String> {
        self.failures.last().map(|failure| failure.detail.clone()).or_else(|| self.items.iter().rev().find_map(|item| match &item.kind {
            ItemKind::Notice { text, level: Level::Error } => Some(text.clone()),
            _ => None,
        }))
    }

    /// Results that go ahead of the user's next message, after anything already waiting.
    pub(crate) fn add_carry(&mut self, text: String) {
        self.carry = Some(match self.carry.take() {
            Some(earlier) => format!("{earlier}\n\n{text}"),
            None => text,
        });
    }

    /// A delegation result for the next message, tracked until that message goes out.
    pub(crate) fn add_carry_report(&mut self, report: crate::crew_run::ReportRef) {
        self.add_carry(report.text.clone());
        self.carry_reports.push(report);
    }

    pub(crate) fn carries(&self, report: &crate::crew_run::ReportRef) -> bool { self.carry_reports.contains(report) }

    /// Whether `text` went out with a message, or waits in this conversation's queue.
    /// Only meaningful once the history has loaded.
    pub(crate) fn sent_or_queued(&self, text: &str) -> bool {
        self.items.iter().any(|item| matches!(&item.kind, ItemKind::User { text: sent } if sent.contains(text)))
            || self.scheduled.iter().chain(self.follow_ups.iter()).any(|(_, message, _)| message.text.contains(text))
            || self.pending_launch.as_ref().is_some_and(|(message, _)| message.text.contains(text))
    }


    pub fn pick_agent(&mut self, agent: AgentKind, cx: &mut Context<Self>) -> Result<Option<String>, String> {
        if self.agent == agent { return Ok(None); }
        if !self.can_pick_agent() { return Err("已经发送的对话不能切换智能体".into()); }
        if !cx.global::<AgentHost>().usable(agent) { return Err("这个智能体当前不可用".into()); }
        self.computer_app = None;
        self.stop_extensions();
        let before = self.mode();
        let old_label = self.descriptor().mode(before).map_or("", |item| item.label);
        let old_description = self.descriptor().mode(before).map(|item| item.description);
        let descriptor = agent.descriptor();
        let mode = if agent == AgentKind::Gemini { descriptor.default_mode }
            else { descriptor.inherited_mode(self.descriptor(), before).unwrap_or(descriptor.default_mode) };
        let next = descriptor.mode(mode).expect("agent default mode is declared");
        let keep=self.model(cx).filter(|m|m.provider.starts_with("pg-") && cx.global::<AgentHost>().catalog.why(agent,m).is_none());
        self.route=keep;
        self.agent = agent;
        self.project_commands = None;
        self.model_bridges.clear();
        self.runner = StageRunner::new(agent.adapter().create_driver(DriverOptions { title:None, resume:None, mode }), stage_dir());
        self.grants = Default::default();
        self.card_cache.get_mut().clear();
        self.items.clear();
        self.rows.clear();
        self.plan = None;
        self.pending_plan = None;
        self.model_feedback = None;
        self.model_feedback_task = None;
        self.model_picker_active = false;
        self.compaction_focus = None;
        self.compaction_timeout = None;
        self.usage_snapshot = None;
        self.usage_task = None;
        self.context_progress = false;
        self.launch_row = false;
        self.launch_since = None;
        self.gate = false;
        self.changed_rows.clear();
        self.appended_rows = 0;
        self.scroller = cx.new(|cx| MessageScrollerState::new(0, cx));
        self.shown = None;
        self.sync(cx);
        if mode != before && agent == AgentKind::Gemini {
            Ok(Some(format!("{} 新草稿使用「{}」", descriptor.label, next.label)))
        } else if mode != before {
            Ok(Some(format!("{} 没有「{}」，改用「{}」", descriptor.label, old_label, next.label)))
        } else if before == PermissionMode::AcceptEdits && old_description != Some(next.description) {
            Ok(Some(format!("{}「{}」：{}", descriptor.label, next.label, next.description)))
        } else {
            Ok(Some(format!("用 {} 跑这个对话", descriptor.label)))
        }
    }

    /// Read the git branch of the session's folder in the background.
    pub fn refresh_branch(&mut self, cx: &mut Context<Self>) {
        let cwd = self.cwd.clone();
        cx.spawn(async move |this, cx| {
            let (cwd, branch) = cx.background_spawn(async move {
                let branch = crate::git::branch(&cwd);
                (cwd, branch)
            }).await;
            this.update(cx, |this, cx| {
                if this.cwd == cwd && this.branch != branch {
                    this.branch = branch;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// A stored conversation. History loads in the background.
    pub fn open(summary: &store::SessionSummary, agent: AgentKind, extra_dirs: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let options = DriverOptions {
            title: Some(summary.title.clone()),
            resume: if agent.adapter().read_saved_state_on_open() {
                summary.path().and_then(Path::to_str).map(str::to_owned)
            } else { None },
            mode: summary.record.as_ref().and_then(|record| {
                if record.automation.is_some() { Some(PermissionMode::ReadOnly) }
                else { record.handoffs.last().map(|handoff| handoff.mode).or(record.fork_mode) }
            })
                .unwrap_or(agent.descriptor().default_mode),
        };
        let mut session = Session::with_options(summary.cwd.clone(), agent, options, cx);
        session.extra_dirs = extra_dirs;
        session.record.clone_from(&summary.record);
        session.route=summary.record.as_ref().and_then(|r|r.model_route.as_ref()).map(|r|{
            cx.global::<AgentHost>().choices(agent,Some(r)).into_iter().find(|m|crate::pane::model_key(m)==*r)
                .unwrap_or_else(||ModelInfo{provider:r.0.clone(),id:r.1.clone(),..Default::default()})
        });
        session.task_card = summary.id().and_then(crate::task_sources::read_card);
        session.extension_overrides = summary.id().map(crate::extensions::overrides::load).unwrap_or_default();
        session.message_blocks = summary.id().map(crate::message_blocks::Cards::load).unwrap_or_default();
        session.resume.clone_from(&summary.resume);
        session.native_observed = summary.resume.is_some();
        session.modified = Some(summary.modified);
        session.loading = true;
        session.reading_state = true;

        let resume = summary.resume.clone();
        let meta = summary.record.clone();
        let id = summary.id();
        let handoffs = summary.record.as_ref().map(|record| record.handoffs.clone()).unwrap_or_default();
        let has_handoffs = !handoffs.is_empty();
        let has_resume = resume.is_some();
        let continued = handoffs.last().is_some_and(|h| h.resumed_from.is_some());
        let queued_first = summary.record.as_ref().is_some_and(|record| record.awaiting_first_prompt);
        let automation = summary.record.as_ref().and_then(|record| record.automation);
        cx.spawn(async move |this, cx| {
            // Start the native probe in parallel. A complete local Codex stage can
            // already populate the scroller while the CLI opens the native thread.
            let native_read = cx.background_spawn(async move {
                // A reused native thread spans multiple Dolina phases. Its full
                // transcript belongs to none of them individually.
                if continued { return Ok(serde_json::Value::Null); }
                resume.as_ref().ok_or_else(|| "没有已保存的原生恢复引用".to_string())
                    .and_then(|reference| agent.adapter().load_history(reference).map_err(|error| error.to_string()))
            });
            let (mut stages, archives, queued, automation_run, review_changes, isolated, teams) = cx.background_spawn(async move {
                let store = store::conversation_store();
                let archives = meta.as_ref().map(|meta| handoffs.iter().enumerate().map(|(phase, handoff)| {
                    let native = AgentKind::from_id(&handoff.from)
                        .filter(|_| !handoff_context::shared_phase(&handoffs, phase))
                        .and_then(|agent| handoff.resume.as_ref()
                        .and_then(|resume| agent.adapter().load_history(resume).ok()));
                    (native, StageLog::read_stages(&store.revision_phase(meta, phase)))
                }).collect::<Vec<_>>()).unwrap_or_default();
                let stages = meta.as_ref().map(|meta| StageLog::read_stages(&store.active_stages(meta))).unwrap_or_default();
                let queued = id.map(|id| queue_journal::load(&crate::host::data_dir(), id))
                    .unwrap_or_else(|| Ok(Vec::new()))
                    .map(|entries| entries.into_iter().map(|entry| {
                        let images = attachments::recovered_images(&entry.text, entry.images);
                        (entry, images)
                    }).collect::<Vec<_>>());
                let automation_run = automation.and_then(|_| crate::automation::Journal::load(&crate::host::data_dir()).ok())
                    .and_then(|journal| journal.runs.into_iter().find(|run| run.chat == id && run.status == crate::automation::RunStatus::Failed));
                #[cfg(target_os = "macos")]
                let isolated = id.map(crate::workspace::delivery::Run::load).transpose().map(Option::flatten);
                #[cfg(not(target_os = "macos"))]
                let isolated = ();
                let teams = id.map(|id| team_history::load(&store, id, &stages)).unwrap_or_default();
                (stages, archives, queued, automation_run, id.map(changes::SessionChanges::load).unwrap_or_default(), isolated, teams)
            }).await;
            if agent == AgentKind::Codex && has_resume && !has_handoffs && !stages.is_empty() {
                if this.update(cx, |this,cx| {
                    this.runner.driver_mut().restore(None, &stages);
                    this.sync_rows(None, cx);
                    cx.notify();
                }).is_err() { return; }
                stages.clear();
            }
            let history = if !has_resume && (automation.is_some() || queued_first || has_handoffs && stages.is_empty()) {
                Ok(serde_json::Value::Null)
            } else { native_read.await };
            this.update(cx, |this, cx| {
                this.loading = false;
                this.review_changes = review_changes;
                match queued {
                    Ok(queued) => this.restore_journal(queued),
                    Err(error) => {
                        this.queue_read_failed = true;
                        this.runner.note(Level::Error, format!("无法读取未发队列，原记录未覆盖：{error}"));
                    }
                }
                this.restore_handoffs(archives, cx);
                match history {
                    Ok(native) => {
                        this.runner.driver_mut().restore((!continued && (automation.is_none() || has_resume)).then_some(native), &stages);
                        if let Some(run) = automation_run {
                            this.runner.note(Level::Error, run.detail.clone());
                            if let Some(item) = this.runner.driver().items().last() {
                                let row = item.id;
                                this.failures.push(RunFailure { row, title: "自动化运行已停止", detail: run.detail, handled: run.handled });
                            }
                        }
                        // History appears as a whole, without the entrance new rows get.
                        this.sync_rows(None, cx);
                        if has_resume && agent.adapter().read_saved_state_on_open() && cx.global::<AgentHost>().usable(agent) {
                            this.read_saved_state(cx);
                        } else {
                            this.reading_state = false;
                        }
                    }
                    Err(error) => {
                        this.runner.driver_mut().restore(None, &stages);
                        this.recovery_error = Some(error.clone());
                        this.runner.note(Level::Error, format!("读取会话失败：{error}"));
                        this.sync_rows(None, cx);
                        this.reading_state = false;
                    }
                }
                this.confirm_handoff_delivery();
                this.restore_teams(teams, cx);
                #[cfg(target_os = "macos")]
                match isolated {
                    Ok(run) => this.isolated = run,
                    Err(error) => this.runner.note(Level::Warning, format!("无法读取改动记录：{error}")),
                }
                #[cfg(not(target_os = "macos"))]
                let _ = isolated;
                this.sync(cx);
                #[cfg(target_os = "macos")]
                if let Some(run) = &mut this.isolated { run.clamp_anchor(this.items.len()); }
                if this.recovery_error.is_none() && matches!(agent, AgentKind::OpenCode | AgentKind::Gemini | AgentKind::Codex | AgentKind::Claude) {
                    this.refresh_context_usage(cx);
                }
            })
            .ok();
        })
        .detach();
        session
    }

    /// Start the agent on the session file; it reports the saved model and usage when it is up.
    fn read_saved_state(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = self.ensure_process(cx) {
            log::warn!("reading saved session state failed: {error}");
            self.reading_state = false;
        }
    }

    // -----------------------------------------------------------------------
    // What the window reads
    // -----------------------------------------------------------------------

    pub fn state(&self) -> &ChatState {
        self.runner.driver().state()
    }

    pub fn descriptor(&self) -> &'static AgentDescriptor {
        self.agent.descriptor()
    }

    pub fn title(&self) -> SharedString {
        if let Some(title) = self.record.as_ref().and_then(ConversationMeta::custom_title) {
            return title.to_owned().into();
        }
        if let Some(record) = self.record.as_ref().filter(|record| !record.handoffs.is_empty() || record.from_group.is_some()) {
            return record.title.clone().into();
        }
        if let Some(title) = &self.title_hint {
            return title.clone().into();
        }
        self.state().title.as_ref().filter(|title| !crate::group::is_context_title(title) && !attachments::is_bundle_title(title))
            .or_else(|| self.record.as_ref().map(|record| &record.title))
            .map_or_else(|| "新对话".into(), |title| SharedString::from(title.clone()))
    }

    pub(crate) fn conversation_id(&self) -> Option<agent_core::ConversationId> {
        self.record.as_ref().map(|record| record.id)
    }

    /// Keep this chat's extension choices across restarts; a chat without a record saves on registration.
    pub(crate) fn save_extension_overrides(&self) -> Result<(), String> {
        let Some(id) = self.conversation_id() else { return Ok(()); };
        crate::extensions::overrides::save(id, &self.extension_overrides)
            .map_err(|error| format!("无法保存本对话的扩展设置：{error}"))
    }

    pub(crate) fn extension_overrides_changed(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = self.save_extension_overrides() {
            cx.emit(SessionEvent::Notify(error.into()));
        }
        cx.notify();
    }

    pub(crate) fn archived(&self) -> bool { self.record.as_ref().and_then(ConversationMeta::archived_at).is_some() }

    pub(crate) fn can_archive(&self) -> bool {
        self.conversation_id().is_some() && !self.archived() && self.status() == Status::Idle
            && self.pending_launch.is_none() && self.scheduled.is_none() && self.follow_ups.is_empty()
            && self.dispatched.is_empty()
            && self.state().queue.follow_up.is_empty() && self.state().queue.steering.is_empty()
    }

    pub(crate) fn update_catalog_record(&mut self, record: ConversationMeta, cx: &mut Context<Self>) {
        if self.conversation_id() == Some(record.id) { self.record = Some(record); cx.notify(); }
    }

    pub fn file(&self) -> Option<PathBuf> {
        self.resume.as_ref().and_then(NativeResume::path).map(Path::to_path_buf)
    }

    pub fn context_file(&self) -> Option<PathBuf> {
        if self.agent == AgentKind::OpenCode { return None; }
        self.file().or_else(|| self.state().session_ref.as_ref().map(PathBuf::from))
            .or_else(|| self.usage_supplement().and_then(|usage| usage.file.clone()))
    }

    fn context_usage_session(&self) -> Option<&str> {
        self.state().provider_session_id.as_deref().or_else(|| match self.resume.as_ref()? {
            NativeResume::Provider { id, .. } => Some(id.as_str()),
            NativeResume::File { .. } => None,
        })
    }

    fn usage_supplement(&self) -> Option<&crate::context_usage::Supplement> {
        let (agent, id, snapshot) = self.usage_snapshot.as_ref()?;
        (*agent == self.agent && self.context_usage_session() == Some(id.as_str())).then_some(snapshot)
    }

    pub fn context_stats(&self) -> Option<agent_core::Stats> {
        if self.reading_state { return None; }
        let supplement = self.usage_supplement();
        let mut stats = self.state().stats.clone().or_else(|| supplement.map(|_| agent_core::Stats::default()))?;
        if let Some(tokens) = supplement.and_then(|usage| usage.tokens.as_ref()) {
            stats.tokens = tokens.clone();
        }
        if let Some(cost) = supplement.and_then(|usage| usage.native_cost) { stats.cost = Some(cost); }
        Some(stats)
    }

    pub fn context_cost(&self, stats: Option<&agent_core::Stats>) -> Option<(f64, crate::context_usage::CostSource)> {
        use crate::context_usage::CostSource;
        let stats = stats?;
        if let Some(cost) = stats.cost { return Some((cost, CostSource::Native)); }
        self.usage_supplement().and_then(|usage| usage.estimate)
    }

    pub fn context_pending_text(&self) -> String {
        if self.reading_state { return "正在读取上下文用量".into(); }
        if self.state().context_after_compaction { return "刚压缩过，下一次回复后显示准确数值".into(); }
        if self.has_history() {
            return format!("等 {} 下一次回复后更新上下文用量", self.descriptor().label);
        }
        "发出第一条消息后显示".into()
    }

    pub fn context_progress(&self) -> bool { self.context_progress }

    pub fn launch_row(&self) -> bool { self.launch_row }

    /// The message shown while its agent starts: text, files, when it appeared and the wait label.
    pub(crate) fn launch_preview(&self) -> Option<(String, Vec<Attachment>, Option<Instant>, String)> {
        let (message, _) = self.pending_launch.as_ref().filter(|_| self.launch_row)?;
        let mut kind = ItemKind::User { text: message.text.clone() };
        let files = extract_attachments(&mut kind);
        let ItemKind::User { text } = kind else { return None; };
        Some((text, files, self.launch_since, format!("正在启动 {}", self.descriptor().label)))
    }

    fn refresh_context_usage(&mut self, cx: &mut Context<Self>) {
        if self.agent == AgentKind::Pi || self.group.is_some() { return; }
        let Some(id) = self.context_usage_session().map(str::to_owned) else { return; };
        let agent = self.agent;
        let host = cx.global::<AgentHost>();
        let models = AgentKind::all().iter().flat_map(|kind| host.get(*kind).models.iter().cloned()).collect::<Vec<_>>();
        let program = host.get(agent).binary.clone();
        let cwd = self.cwd.clone();
        let wire = self.state().stats.as_ref().map(|stats| stats.tokens.clone());
        let model = self.model(cx);
        // This loopback GET is only a source for pricing the same native session.
        let allow_magpie = matches!(agent, AgentKind::Codex | AgentKind::Gemini);
        self.usage_task = Some(cx.spawn(async move |this, cx| {
            let lookup = id.clone();
            let snapshot = cx.background_spawn(async move {
                crate::context_usage::read(agent, &lookup, program.as_deref(), &cwd, &models, wire, model, allow_magpie)
            }).await;
            this.update(cx, |this, cx| {
                if this.agent == agent && this.context_usage_session() == Some(id.as_str()) {
                    if snapshot.apply_child_results(&mut this.runner) {
                        this.sync_rows(None, cx);
                    }
                    this.usage_snapshot = Some((agent, id, snapshot));
                    cx.notify();
                }
            }).ok();
        }));
    }

    pub fn fork_origin(&self) -> Option<&agent_core::ForkOrigin> {
        self.record.as_ref().and_then(|record| record.fork_origin.as_ref())
    }

    pub fn fork_note_row(&self) -> Option<usize> {
        self.fork_note_row
    }

    pub(crate) fn fork_prompt_prefix(&self, id: u64) -> Option<Vec<agent_core::ForkPrompt>> {
        if !self.has_forkable_row(id) { return None; }
        let mut prompts = Vec::new();
        for item in self.runner.driver().items() {
            if let ItemKind::User { text } = &item.kind {
                prompts.push(agent_core::ForkPrompt {
                    text: text.clone(),
                    native: self.runner.driver().native_fork_prompt(item.id).map(str::to_owned),
                });
                if item.id == id { return Some(prompts); }
            }
        }
        None
    }

    pub(crate) fn codex_fork_turn(&self, id: u64) -> Option<String> {
        (self.agent == AgentKind::Codex).then(|| self.runner.driver().native_fork_boundary(id).map(str::to_owned)).flatten()
    }

    pub(crate) fn fork_source(&self) -> Option<NativeResume> {
        self.resume.clone()
    }

    pub fn can_handoff(&self) -> bool {
        self.record.is_some() && !self.loading && !self.awaiting_fork && !self.revising_message() && self.pending_handoff.is_none()
    }

    pub fn handoff_mode(&self, target: AgentKind) -> Option<PermissionMode> {
        let descriptor = target.descriptor();
        descriptor.inherited_mode(self.descriptor(), self.mode())
    }

    pub fn request_handoff(&mut self, target: AgentKind, note: String, cx: &mut Context<Self>) -> Result<(), String> {
        if !self.can_handoff() || target == self.agent { return Err("当前对话不能交接".into()); }
        if !cx.global::<AgentHost>().usable(target) { return Err("接手的智能体不可用".into()); }
        if note.trim().is_empty() || note.len() > 48_000 { return Err("请填写不超过 48 KB 的交接说明".into()); }
        let mode = self.handoff_mode(target).ok_or("找不到不扩大权限的模式，不能交接")?;
        self.computer_app = None;
        self.stop_extensions();
        if self.status() == Status::Idle { return self.switch_stage(target, mode, note, cx); }
        self.pending_handoff = Some((target, mode, note));
        self.handoff_timeout = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(12)).await;
            this.update(cx, |this, cx| if this.pending_handoff.take().is_some() {
                this.handoff_timeout.take();
                cx.emit(SessionEvent::Notify("原智能体尚未停止，未执行交接".into()));
                cx.notify();
            }).ok();
        }));
        self.stop(cx);
        self.maybe_handoff(cx);
        Ok(())
    }

    fn maybe_handoff(&mut self, cx: &mut Context<Self>) {
        if self.status() != Status::Idle { return; }
        let Some((target, mode, note)) = self.pending_handoff.take() else { return; };
        self.handoff_timeout = None;
        if let Err(error) = self.switch_stage(target, mode, note, cx) {
            cx.emit(SessionEvent::Notify(format!("未完成交接：{error}").into()));
        }
    }

    fn switch_stage(&mut self, target: AgentKind, mode: PermissionMode, note: String, cx: &mut Context<Self>) -> Result<(), String> {
        use std::io::Write as _;
        if !cx.global::<AgentHost>().usable(target) { return Err("接手的智能体不再可用".into()); }
        let mut record = self.record.clone().ok_or("会话尚未登记")?;
        let store = store::conversation_store();
        let number = record.handoffs.len() + 1;
        let path = store.handoff_file(record.id, number);
        let dir = path.parent().ok_or("交接文件路径无效")?;
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|error| error.to_string())?;
        let note = handoff_context::redact(&note);
        let archive = handoff_context::snapshot(self, &note)?;
        file.write_all(archive.as_bytes())
            .map_err(|error| error.to_string())?;
        file.as_file().sync_all().map_err(|error| error.to_string())?;
        file.persist_noclobber(&path).map_err(|error| error.to_string())?;
        record.title = self.title().to_string();
        let at = agent_core::now_ms();
        let returning = handoff_context::returning(&record, target);
        let checkpoint = self.handoff_checkpoint(&record);
        record.handoffs.push(agent_core::Handoff {
            checkpoint, resumed_from: returning.as_ref().map(|(phase, _)| *phase),
            archive_hash: Some(handoff_context::digest(&archive)), delivery: None,
            from: record.agent.clone(), to: target.descriptor().id.into(),
            resume: self.resume.clone(), note, at, mode });
        record.resume = returning.map(|(_, reference)| reference);
        let route = self.route.clone().filter(|m| cx.global::<AgentHost>().catalog.why(target, m).is_none());
        record.model_route = route.as_ref().map(crate::pane::model_key);
        record.agent = target.descriptor().id.into();
        record.updated_at = record.updated_at.max(at);
        if let Err(error) = store.update(&record) {
            std::fs::remove_file(path).ok();
            return Err(error.to_string());
        }
        self.restore_follow_ups(cx);
        if let Some(process) = self.release_process() {
            cx.background_spawn(async move { process.shutdown(Duration::from_secs(2)); }).detach();
        }
        self._io_task = None;
        self.stop_deadline = None;
        self.launch_timeout = None;
        self.record = Some(record);
        self.archive_phase(number - 1, Some(Instant::now()), cx);
        self.resume = self.record.as_ref().and_then(|r| r.resume.clone());
        self.native_observed = self.resume.is_some();
        self.recovery_error = None;
        self.reading_state = false;
        self.wrote_conversation = false;
        self.gate = false;
        self.plan = None;
        self.pending_plan = None;
        self.model_feedback = None;
        self.model_feedback_task = None;
        self.model_picker_active = false;
        self.compaction_focus = None;
        self.compaction_timeout = None;
        self.usage_snapshot = None;
        self.usage_task = None;
        self.context_progress = false;
        self.modified = Some(SystemTime::now());
        let resume = self.resume.as_ref().and_then(|r| target.adapter().resume_argument(r).ok());
        let options = DriverOptions { title: Some(self.title().to_string()), resume, mode };
        self.grants.archive();
        self.agent = target;
        self.route=route; self.launched=None;
        self.runner = StageRunner::new(target.adapter().create_driver(options), stage_dir());
        self.finish_frame(cx);
        self.shown = None;
        cx.emit(SessionEvent::Updated);
        cx.emit(SessionEvent::HandedOff { target, stage: number + 1 });
        cx.notify();
        Ok(())
    }

    fn restore_handoffs(&mut self, archives: Vec<(Option<serde_json::Value>, Vec<Vec<agent_core::Record>>)>, cx: &mut Context<Self>) {
        let Some(record) = self.record.as_ref() else { return; };
        let handoffs = record.handoffs.clone();
        for (phase, (history, stages)) in archives.into_iter().enumerate() {
            let Some(handoff) = handoffs.get(phase) else { break; };
            if let Some(agent) = AgentKind::from_id(&handoff.from) {
                let options = DriverOptions { title: None, resume: None, mode: agent.descriptor().default_mode };
                let mut driver = agent.adapter().create_driver(options);
                driver.restore(history, &stages);
                let mut archived = StageRunner::new(driver, None);
                std::mem::swap(&mut self.runner, &mut archived);
                self.sync_rows(None, cx);
                self.pending_plan = None;
                std::mem::swap(&mut self.runner, &mut archived);
            }
            self.archive_phase(phase, None, cx);
        }
    }

    fn archive_phase(&mut self, phase: usize, born: Option<Instant>, _: &mut Context<Self>) {
        self.card_cache.get_mut().clear();
        let base = (phase as u64 + 1) * ARCHIVE_BASE;
        for failure in self.failures.iter_mut().filter(|failure| failure.row < ARCHIVE_BASE) {
            failure.row += base;
        }
        for (index, item) in self.items.iter_mut().enumerate().filter(|(_, item)| item.id < ARCHIVE_BASE) {
            self.rows.remove(&item.id);
            item.id += base;
            item.deadline = None;
            match &mut item.kind {
                ItemKind::Tool(tool) if matches!(tool.status, ToolStatus::Pending | ToolStatus::Running | ToolStatus::AwaitingApproval) => {
                    tool.status = ToolStatus::Stopped;
                    tool.approval_request = None;
                }
                ItemKind::Question(question) if question.answer.is_none() => question.answer = Some(QuestionAnswer::Cancelled),
                ItemKind::Assistant { streaming, .. } | ItemKind::Reasoning { streaming, .. } => *streaming = false,
                _ => {}
            }
            self.rows.insert(item.id, index);
            self.changed_rows.insert(index);
        }
        let id = base + ARCHIVE_BASE - 1;
        self.handoff_rows.insert(id, phase);
        self.append_row(Item { id, sent_at: None, kind: ItemKind::Notice { level: Level::Info, text: String::new() },
            attachments: Vec::new(), markdown: None, expanded: born.is_some(), fresh_lines: None, watch: None, deadline: None,
            approval_since: None, born, toggled: None, images_panel: None });
    }

    pub(crate) fn archived_item_id(phase: usize, item: u64) -> u64 { (phase as u64 + 1) * ARCHIVE_BASE + item }

    pub(crate) fn jump_to_message(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(index) = self.index_of(id) {
            self.scroller.update(cx, |scroller, cx| { scroller.scroll_to_item(index, cx); });
            self.search_hit = Some((id, Instant::now()));
            self.pending_jump = None;
            cx.notify();
        } else if self.loading {
            self.pending_jump = Some(id);
        }
    }

    pub(crate) fn last_turn_failed(&self) -> bool {
        let Some(last) = self.failures.last() else { return false };
        self.items.iter().rev().take_while(|item| !matches!(item.kind, ItemKind::User { .. }))
            .any(|item| item.id == last.row)
    }

    pub(crate) fn failure(&self) -> Option<(u64, &'static str, &str)> {
        self.failures.iter().rev().find(|failure| !failure.handled)
            .map(|failure| (failure.row, failure.title, failure.detail.as_str()))
    }

    pub(crate) fn failure_at(&self, id: u64) -> Option<(&'static str, &str, bool)> {
        self.failures.iter().find(|failure| failure.row == id)
            .map(|failure| (failure.title, failure.detail.as_str(), failure.handled))
    }

    pub(crate) fn handle_failure(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(failure) = self.failures.iter_mut().find(|failure| failure.row == id) {
            if let Some(record) = &self.record && record.automation.is_some() {
                cx.emit(SessionEvent::AutomationAcknowledged(record.id));
                return;
            }
            failure.handled = true;
            if let Some(index) = self.index_of(id) {
                self.scroller.update(cx, |scroller, cx| scroller.remeasure_items(index..index + 1, cx));
            }
            cx.emit(SessionEvent::Updated);
            cx.notify();
        }
    }

    pub(crate) fn acknowledge_automation(&mut self, cx: &mut Context<Self>) {
        for failure in &mut self.failures { failure.handled = true; }
        self.sync_rows(None, cx);
        self.scroller.update(cx, |scroller, cx| scroller.remeasure_items(0..self.items.len(), cx));
        cx.emit(SessionEvent::Updated);
        cx.notify();
    }

    pub(crate) fn automation_id(&self) -> Option<u64> {
        self.record.as_ref().and_then(|record| record.automation)
    }

    pub fn handoff_at(&self, id: u64) -> Option<(usize, &agent_core::Handoff)> {
        let phase = *self.handoff_rows.get(&id)?;
        Some((phase + 1, self.record.as_ref()?.handoffs.get(phase)?))
    }

    pub(crate) fn has_forkable_row(&self, id: u64) -> bool {
        (self.can_copy_session() || self.agent == AgentKind::Codex && self.resume.is_some()
            && self.status() == Status::Idle && self.record.as_ref().is_some_and(|record| record.handoffs.is_empty())
            && self.runner.driver().native_fork_boundary(id).is_some()) && !self.loading
            && self.runner.driver().item(id).is_some_and(|item| matches!(item.kind, ItemKind::User { .. }))
    }

    pub(crate) fn can_copy_session(&self) -> bool {
        self.agent == AgentKind::Pi && self.resume.is_some()
            && self.record.as_ref().is_none_or(|record| record.handoffs.is_empty())
    }

    pub fn project(&self) -> &Path {
        if let Some(record) = &self.record { return &record.project; }
        if let WorkTarget::Linked(tree) = &self.work_target { return &tree.source; }
        &self.cwd
    }

    pub fn has_history(&self) -> bool {
        self.record.is_some() || self.resume.is_some()
    }

    pub fn matches(&self, summary: &store::SessionSummary) -> bool {
        summary.matches(self.record.as_ref().map(|record| record.id), self.descriptor().id, self.resume.as_ref())
    }

    pub fn summary(&self) -> Option<store::SessionSummary> {
        if let Some(record) = &self.record {
            return Some(store::SessionSummary::from_record(record.clone()));
        }
        self.resume.clone().map(|resume| store::SessionSummary::legacy(
            self.cwd.clone(), self.title().to_string(), self.modified.unwrap_or(SystemTime::UNIX_EPOCH), resume,
        ))
    }

    /// The model the next message uses. Until the agent says otherwise, its default one.
    pub fn model(&self, cx: &App) -> Option<ModelInfo> {
        if let Some(m)=&self.route {return Some(m.clone())}
        if !self.has_history() && self.link.is_none() && self.group.is_none() && self.state().model.is_none() {
            let host=cx.global::<AgentHost>();
            if host.catalog.default_model.is_some() || host.catalog.hide_native || !host.catalog.providers.is_empty(){
                return host.default_choice(self.agent)
            }
        }
        let model = self.state().model.clone();
        if self.reading_state { return model; }
        let runtime = cx.global::<AgentHost>().get(self.agent);
        model.map(|model| runtime.models.iter().find(|entry| entry.id == model.id && entry.provider == model.provider)
            .cloned().unwrap_or(model)).or_else(|| runtime.default_model.clone())
    }

    pub fn effort(&self, cx: &App) -> Effort {
        self.state().effort.or_else(|| self.model(cx).and_then(|model| model.default_effort))
            .or(cx.global::<AgentHost>().get(self.agent).default_effort).unwrap_or(Effort::Medium)
    }

    pub fn mode(&self) -> PermissionMode {
        self.state().mode
    }

    pub fn context_percent(&self) -> Option<f64> {
        self.state().context_percent()
    }

    pub fn status(&self) -> Status {
        if let Some(group) = &self.group { return group.status(); }
        if self.extension_dialog.is_some() || self.extension_approval.is_some() || !self.member_requests.is_empty() { return Status::NeedsApproval; }
        if self.scheduled.is_some() || self.pending_launch.is_some() { return Status::Running; }
        match self.runner.driver().activity() {
            Activity::Waiting => Status::NeedsApproval,
            Activity::Running => Status::Running,
            Activity::Idle if self.development_job.is_some() => Status::Running,
            Activity::Idle if self.follow_ups_ready && !self.follow_ups.is_empty() => Status::Running,
            Activity::Idle => Status::Idle,
        }
    }

    pub fn scheduled_order(&self) -> Option<u64> {
        self.scheduled.as_ref().map(|(order, _, _)| *order).or_else(|| {
            (self.follow_ups_ready && !self.occupies_slot() && self.pending_handoff.is_none())
                .then(|| self.follow_ups.iter().filter(|(order, _, _)| !self.uncertain_messages.contains(order))
                    .map(|(order, _, _)| *order).min()).flatten()
        })
    }

    pub fn scheduled_text(&self) -> Option<&str> {
        self.scheduled.as_ref().map(|(_, message, _)| message.text.as_str())
    }

    pub fn occupies_slot(&self) -> bool {
        self.development_job.is_some() || self.pending_launch.is_some() || self.runner.driver().activity() != Activity::Idle
    }

    pub(crate) fn can_steer(&self) -> bool {
        self.descriptor().capabilities.steer && self.runner.has_process() && self.pending_launch.is_none()
            && self.pending_handoff.is_none() && self.stop_deadline.is_none()
            && !self.state().compacting
            && self.runner.driver().activity() == Activity::Running
    }

    fn manages_follow_ups(&self) -> bool {
        matches!(self.agent, AgentKind::Pi | AgentKind::Codex)
    }

    pub(crate) fn follow_ups(&self) -> impl Iterator<Item = (u64, &str)> {
        self.follow_ups.iter().map(|(id, message, _)| (*id, message.text.as_str()))
    }

    pub(crate) fn restored_queue(&self) -> bool { self.restored_queue }

    pub(crate) fn uncertain_message(&self, id: u64) -> bool { self.uncertain_messages.contains(&id) }

    pub(crate) fn has_sendable_follow_up(&self) -> bool {
        self.follow_ups.iter().any(|(id, _, _)| !self.uncertain_messages.contains(id))
    }

    fn restore_journal(&mut self, queued: Vec<(queue_journal::Entry, Option<Vec<agent_core::PromptImage>>)>) {
        for (entry, images) in queued {
            let id = NEXT_PROMPT.fetch_add(1, Ordering::Relaxed);
            if entry.uncertain || images.is_none() { self.uncertain_messages.insert(id); }
            let references = agent_core::text::file_references(attachments::split(&entry.text).0)
                .into_iter().map(|path| self.cwd.join(path)).filter(|path| path.is_file()).collect();
            self.follow_ups.push_back((id, UserMessage {
                text: entry.text, follow_up: false, references, images: images.unwrap_or_default(),
            }, entry.project));
        }
        self.pause_recovered_queue();
    }

    fn pause_recovered_queue(&mut self) {
        self.restored_queue = !self.follow_ups.is_empty();
        self.follow_ups_paused = self.restored_queue;
        self.follow_ups_ready = false;
    }

    fn recover_dispatched(&mut self) {
        while let Some(prompt) = self.dispatched.pop() {
            self.uncertain_messages.insert(prompt.0);
            self.follow_ups.push_front(prompt);
        }
        self.pause_recovered_queue();
    }

    fn persist_queue(&self, cx: &mut Context<Self>) -> bool {
        if !queue_journal::enabled() { return true; }
        let Some(id) = self.conversation_id() else { return true; };
        let entries = self.dispatched.iter().map(|prompt| (prompt, true))
            .chain(self.scheduled.iter().map(|prompt| (prompt, false)))
            .chain(self.follow_ups.iter().map(|prompt| (prompt, self.uncertain_messages.contains(&prompt.0))))
            .map(|((_, message, project), uncertain)| queue_journal::Entry {
                text: message.text.clone(), project: project.clone(), uncertain, images: message.images.len(),
            }).collect::<Vec<_>>();
        if self.queue_read_failed {
            cx.emit(SessionEvent::Notify("原队列记录无法读取，未覆盖".into()));
            return false;
        }
        match queue_journal::save(&crate::host::data_dir(), id, &entries) {
            Ok(()) => true,
            Err(error) => { cx.emit(SessionEvent::Notify(format!("无法保存未发队列：{error}").into())); false }
        }
    }

    pub(crate) fn cancel_follow_up(&mut self, id: u64, cx: &mut Context<Self>) {
        self.take_follow_up(id, cx);
    }

    pub(crate) fn take_follow_up(&mut self, id: u64, cx: &mut Context<Self>) -> Option<String> {
        if let Some(index) = self.follow_ups.iter().position(|(key, _, _)| *key == id) {
            let prompt = self.follow_ups.remove(index)?;
            if !self.persist_queue(cx) { self.follow_ups.insert(index, prompt); return None; }
            self.uncertain_messages.remove(&id);
            if self.follow_ups.is_empty() {
                self.follow_ups_ready = false;
                self.follow_ups_paused = false;
                self.restored_queue = false;
            }
            cx.emit(SessionEvent::Updated);
            cx.notify();
            return Some(prompt.1.text);
        }
        None
    }

    pub(crate) fn prioritize_follow_up(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(index) = self.follow_ups.iter().position(|(key, _, _)| *key == id)
            && let Some(prompt) = self.follow_ups.remove(index)
        {
            self.follow_ups.push_front(prompt);
            if !self.persist_queue(cx) && let Some(prompt) = self.follow_ups.pop_front() {
                self.follow_ups.insert(index, prompt);
            }
            cx.emit(SessionEvent::Updated);
            cx.notify();
        }
    }

    pub(crate) fn follow_ups_paused(&self) -> bool {
        self.follow_ups_paused
    }

    pub(crate) fn set_follow_ups_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        if self.follow_ups.is_empty() { return; }
        if !paused && !self.has_sendable_follow_up() { return; }
        self.follow_ups_paused = paused;
        if !paused { self.restored_queue = false; }
        self.follow_ups_ready = !paused && !self.occupies_slot();
        cx.emit(SessionEvent::Updated);
        cx.notify();
    }

    pub(crate) fn steer_follow_up(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(index) = self.follow_ups.iter().position(|(key, _, _)| *key == id) else { return; };
        let Some((_, message, _)) = self.follow_ups.get(index) else { return; };
        let error = if self.restored_queue || self.uncertain_message(id) || !self.can_steer() || !cx.global::<AgentHost>().usable(self.agent) {
            Some("当前轮已结束或暂不能引导".into())
        } else if !message.images.is_empty() && !attachments::supports_images(self.agent, self.model(cx).as_ref()) {
            Some("当前模型无法读取这条消息的图片".into())
        } else {
            let prompt = self.follow_ups.remove(index).unwrap();
            let (message, project) = (prompt.1.clone(), prompt.2.clone());
            self.dispatched.push(prompt);
            if !self.persist_queue(cx) {
                self.follow_ups.insert(index, self.dispatched.pop().unwrap());
                return;
            }
            let error = self.commit_submission(message, project, cx).err();
            if error.is_some() { self.recover_dispatched(); }
            error
        };
        if let Some(error) = error {
            cx.emit(SessionEvent::Notify(format!("未引导，排队消息已保留：{error}").into()));
        }
        self.sync(cx);
    }

    pub(crate) fn host_dialog(&self, item_id: u64) -> bool {
        self.extension_dialog.as_ref().is_some_and(|dialog| dialog.id == item_id)
    }

    /// The oldest request still waiting for the user.
    pub fn pending(&self) -> Option<Pending<'_>> {
        self.items.iter().filter(|item| item.id < ARCHIVE_BASE).find_map(|item| match &item.kind {
            ItemKind::Tool(tool) if tool.status == ToolStatus::AwaitingApproval => Some(Pending::Approval { item_id: item.id, tool }),
            ItemKind::Question(question) if question.answer.is_none() => {
                Some(Pending::Dialog { item_id: item.id, question, deadline: item.deadline })
            }
            _ => None,
        }).or_else(|| self.extension_dialog.as_ref().map(|d| Pending::Dialog {
            item_id: d.id, question: &d.question, deadline: Some(d.deadline),
        }))
    }

    /// Number of prompts the user has sent.
    pub fn turns(&self) -> usize {
        if let Some(group) = &self.group { return group.turns(); }
        self.items.iter().filter(|item| matches!(item.kind, ItemKind::User { .. })).count()
    }

    /// What the agent is doing right now, including running commands in the overview.
    pub fn activity(&self) -> Option<String> {
        self.activity_label(true)
    }

    /// The sidebar's second line: a running group or queued message, or what waits for the user.
    /// A turn that is only running keeps a one-line row so it does not jump with every tool call.
    pub(crate) fn sidebar_activity(&self) -> Option<(String, Option<Duration>)> {
        let status = self.status();
        if status == Status::Idle { return None; }
        if status == Status::Running && self.group.is_none() && self.scheduled.is_none() { return None; }
        if let Some(Pending::Approval { item_id, tool }) = self.pending()
            && is_shell_command(tool)
        {
            let command = crate::timeline::command_of(tool);
            return (status == Status::NeedsApproval && !command.trim().is_empty()).then(|| {
                let waited = self.row(item_id).and_then(|row| row.approval_since).map_or(Duration::ZERO, |at| at.elapsed());
                (format!("$ {}", command.trim()), Some(waited))
            });
        }
        let waited = if status != Status::NeedsApproval || self.group.is_some() {
            self.state().live.as_ref().map(|live| live.elapsed(agent_core::now_ms()))
        } else if self.extension_approval.is_some() {
            self.extension_since.map(|at| at.elapsed())
        } else {
            let item = match self.pending() {
                Some(Pending::Approval { item_id, .. }) => Some(item_id),
                _ => None,
            };
            Some(item.and_then(|id| self.row(id)).and_then(|row| row.approval_since).map_or(Duration::ZERO, |at| at.elapsed()))
        };
        self.activity_label(false).map(|what| (what, waited))
    }

    fn activity_label(&self, show_running_command: bool) -> Option<String> {
        if let Some(group) = &self.group { return group.activity(); }
        if self.scheduled.is_some() { return Some("等待并发名额".into()); }
        if let Some(prompt) = &self.extension_approval { return Some(format!("{} · {}", prompt.server, prompt.tool)); }
        if let Some(pending) = self.pending() {
            return Some(match pending {
                Pending::Approval { tool, .. } => crate::timeline::tool_activity(tool),
                Pending::Dialog { question, .. } => question.title.clone(),
            });
        }
        if !self.is_running() {
            return None;
        }
        let tool = self.items.iter().rev().find_map(|item| match &item.kind {
            ItemKind::Tool(tool) if matches!(tool.status, ToolStatus::Running | ToolStatus::Pending) => Some(tool),
            _ => None,
        })?;
        (show_running_command || !is_shell_command(tool)).then(|| crate::timeline::tool_activity(tool))
    }

    pub(crate) fn member_test_permission(&self)->Option<crate::crew::development::scratch::Permit>{
        if !self.state().running { return None; }
        if self.mode()==PermissionMode::Bypass {return Some(Box::new(|_|true));}
        self.extension_stage.as_ref()?.gate.as_ref()?.member_permission()
    }

    pub(crate) fn inherit_member(&mut self, reference: NativeResume) {
        self.resume=Some(reference);
    }

    pub(crate) fn development_activity(&self) -> (usize, u64, u64) {
        // Several providers only publish usage at the end of the turn.
        // Streaming edits update the last item's revision without adding rows.
        let items = self.runner.driver().items();
        (items.len(), items.last().map_or(0, |item| item.revision),
            self.state().live.as_ref().map_or(0, |live| live.output_tokens()))
    }

    pub(crate) fn member_started(&self) {
        if let Some(gate) = self.extension_stage.as_ref().and_then(|stage| stage.gate.as_ref()) {
            gate.member_started();
        }
    }

    pub(crate) fn may_continue_development(&self) -> bool {
        self.may_delegate() && crate::crew::development::supported(self.agent)
            && !matches!(self.mode(), PermissionMode::ReadOnly | PermissionMode::Plan)
    }

    pub(crate) fn may_delegate(&self) -> bool {
        self.is_running() && self.stop_deadline.is_none() && self.pending_handoff.is_none()
            && self.supports_delegation()
    }

    fn supports_delegation(&self) -> bool {
        self.link.is_none() && self.group.is_none() && self.automation_id().is_none()
            && !store::is_chat_dir(&self.cwd) && self.agent.delegation_available()
            && self.descriptor().mode(self.mode()).is_some()
            && !self.extension_overrides.mcp_off.contains(crate::crew::call::SERVER)
    }

    pub fn is_running(&self) -> bool {
        if let Some(group) = &self.group { return group.status() == Status::Running; }
        self.state().running || self.development_job.is_some()
    }

    pub fn has_process(&self) -> bool {
        self.runner.has_process()
    }

    /// Evidence belongs to the live process and the configuration it launched with.
    pub(crate) fn mcp_delivery(
        &self, name: &str, revision: u64, project: &Path,
    ) -> Option<crate::extensions::approval::Delivery> {
        let (version, plugins, _, cwd, read_only, choices, _) = self.extension_stamp.as_ref()?;
        if !self.runner.has_process() || *version != revision || cwd != project
            || choices != &self.extension_overrides
            || *plugins != crate::plugins::revision(&crate::extensions::root())
            || *read_only != ((self.link.is_some() && !self.inherited) || matches!(self.state().mode, PermissionMode::ReadOnly | PermissionMode::Plan))
        {
            return None;
        }
        self.extension_stage.as_ref()?.gate.as_ref()?.delivery(name)
    }

    // -----------------------------------------------------------------------
    // Commands from the UI
    // -----------------------------------------------------------------------

    pub(crate) fn submit(&mut self, text: String, action: Submission, project: PathBuf, queue: bool, cx: &mut Context<Self>) -> bool {
        if self.revising_message() { return false; }
        self.submit_with_context(text, action, project, queue, vec![], cx)
    }

    pub(crate) fn submit_with_context(&mut self, text: String, action: Submission, project: PathBuf, queue: bool,
        citations: Vec<crate::extensions::knowledge::Hit>, cx: &mut Context<Self>,
    ) -> bool {
        self.submit_prompt(text, action, project, queue, (citations, None), cx)
    }

    /// Sends or queues a prompt. Delegation results waiting in `carry` go with
    /// it; when the prompt does not go out they stay for the next one.
    pub(crate) fn submit_prompt(
        &mut self, text: String, action: Submission, project: PathBuf, queue: bool,
        prepared: (Vec<crate::extensions::knowledge::Hit>, Option<(crate::plugins::Outcome, Vec<agent_core::PromptImage>)>), cx: &mut Context<Self>,
    ) -> bool {
        if matches!(self.work_target, WorkTarget::New | WorkTarget::Creating) { return false; }
        if let Err(error) = crate::git::worktree::validate(&self.cwd) {
            cx.emit(SessionEvent::Notify(error.into()));
            return false;
        }
        let carry = self.carry.clone();
        let previous = self.extension_overrides.task.clone();
        match crate::extensions::plugin_task::selection(self, &text, cx) {
            Ok(Some(task)) => self.extension_overrides.task = Some(task),
            Ok(None) => {}
            Err(reason) => { cx.emit(SessionEvent::Notify(reason.into())); return false; }
        }
        let sent = self.send_prompt(text, action, project, queue, prepared, cx);
        if !sent {
            self.extension_overrides.task = previous;
        } else if self.extension_overrides.task != previous
            && let Err(error) = self.save_extension_overrides() {
            cx.emit(SessionEvent::Notify(error.into()));
        }
        if carry.is_some() && self.carry.is_none() {
            if sent {
                let reports = std::mem::take(&mut self.carry_reports);
                if !reports.is_empty() { cx.emit(SessionEvent::CarrySent(reports)); }
            } else {
                self.carry = carry;
            }
        }
        sent
    }

    fn send_prompt(
        &mut self, text: String, action: Submission, project: PathBuf, queue: bool,
        (citations, checked): (Vec<crate::extensions::knowledge::Hit>, Option<(crate::plugins::Outcome, Vec<agent_core::PromptImage>)>), cx: &mut Context<Self>,
    ) -> bool {
        if self.group.is_some() { return self.group_submit(text, project, cx); }
        if self.automation_id().is_some() { return false; }
        if action == Submission::Steer && !self.can_steer() {
            cx.emit(SessionEvent::Notify("当前轮已结束或暂不能引导，草稿已保留".into()));
            return false;
        }
        if self.scheduled.is_some() || self.pending_handoff.is_some() { return false; }
        let host = cx.global::<AgentHost>();
        if !self.agent.provided() {
            cx.emit(SessionEvent::Notify(crate::agents::PLUGIN_OFF.into()));
            return false;
        }
        if !self.has_history() && self.link.is_none() && self.group.is_none() && self.route.is_none() && self.state().model.is_none() &&
            (host.catalog.default_model.is_some()||host.catalog.hide_native||!host.catalog.providers.is_empty()){
            let Some(choice)=host.default_choice(self.agent) else{cx.emit(SessionEvent::Notify("请选择可用模型".into()));return false};
            if let Err(e)=self.apply_route(choice,cx){cx.emit(SessionEvent::Notify(e.into()));return false}
        }
        let host=cx.global::<AgentHost>();
        if !host.usable(self.agent) {
            if host.enabled(self.agent) && AgentFix::for_runtime(self.agent, host.get(self.agent)).is_some() {
                self.show_gate(cx);
                return false;
            }
            let error = if !host.enabled(self.agent) { "智能体已停用；历史仍可查看" }
                else if host.get(self.agent).status == crate::host::AgentStatus::Missing { self.agent.missing_hint() }
                else if host.get(self.agent).status == crate::host::AgentStatus::NeedsLogin { self.agent.no_models_hint() }
                else { host.get(self.agent).status.label() };
            cx.emit(SessionEvent::Notify(error.into()));
            return false;
        }
        if self.gate {
            self.gate = false;
            let end = self.items.len();
            self.scroller.update(cx, |scroller, cx| scroller.splice(end..end + 1, 0, cx));
            cx.notify();
        }
        if store::is_chat_dir(&self.cwd) && let Err(error) = std::fs::create_dir_all(&self.cwd) {
            cx.emit(SessionEvent::Notify(format!("无法创建聊天目录：{error}").into()));
            return false;
        }
        let supports = attachments::supports_images(self.agent, self.model(cx).as_ref());
        if self.draft_attachments.iter().any(|file| file.blocked(supports)) { return false; }
        let worker_text = text.clone();
        let references = agent_core::text::file_references(&text).into_iter().map(|path| self.cwd.join(path)).filter(|path| path.exists()).collect();
        let (outcome, images) = if let Some(checked) = checked { checked } else {
            let (text, images) = match attachments::prepare(&text, &self.draft_attachments) {
                Ok(prepared) => prepared,
                Err(error) => { cx.emit(SessionEvent::Notify(format!("无法发送附件：{error}").into())); return false; }
            };
            let text = match crate::slash::expand_managed(&text, &project, self, cx) {
                Ok(text) => text,
                Err(error) => { cx.emit(SessionEvent::Notify(error.into())); return false; }
            };
            (crate::plugins::before_prompt(crate::plugins::Prompt { conversation: self.hook_conversation(project.clone()), text }), images)
        };
        for notice in outcome.notices { cx.emit(SessionEvent::Notify(notice.into())); }
        if let Some(reason) = outcome.denied { cx.emit(SessionEvent::Notify(reason.into())); return false; }
        for notice in crate::plugins::worker::observe(&self.hook_conversation(project.clone()), &worker_text) {
            cx.emit(SessionEvent::Notify(notice.into()));
        }
        let text = crate::plugins::attach_notes(outcome.text, &outcome.notes);
        let text = match self.carry.take() {
            Some(carry) => crate::group::with_context(&carry, &text),
            None => text,
        };
        let background_wait = self.development_job.is_some() && self.runner.driver().activity() == Activity::Idle;
        let app_follow_up = background_wait || action != Submission::Steer && self.manages_follow_ups()
            && (action == Submission::FollowUp && self.occupies_slot() || !self.follow_ups_paused && !self.follow_ups.is_empty());
        let follow_up = !background_wait && action == Submission::FollowUp && !self.manages_follow_ups();
        let text = crate::extensions::knowledge::attach_context(text, &citations);
        let message = UserMessage { text, follow_up, references, images };
        if app_follow_up {
            self.follow_ups.push_back((NEXT_PROMPT.fetch_add(1, Ordering::Relaxed), message, project));
            if !self.persist_queue(cx) { self.follow_ups.pop_back(); return false; }
            if background_wait { self.follow_ups_ready = !self.follow_ups_paused; }
            self.draft_attachments.clear();
            cx.emit(SessionEvent::Updated);
            cx.notify();
            return true;
        }
        if queue {
            let mut registered = false;
            if self.record.is_none() && queue_journal::enabled() {
                let (body, files) = attachments::split(crate::group::display_text(crate::extensions::knowledge::split_context(&message.text).0));
                let title = if let Some(hint) = &self.title_hint { hint.clone() } else if body.trim().is_empty() {
                    files.first().map_or_else(|| "新对话".to_owned(), |file| file.name().to_owned())
                } else { store::first_line(body) };
                let mut record = ConversationMeta::new(title, project.clone(), self.cwd.clone(), self.descriptor().id.to_owned(), agent_core::now_ms());
                record.awaiting_first_prompt = true;
                record.model_route=self.route.as_ref().map(crate::pane::model_key);
                record.from_group.clone_from(&self.origin_group);
                if let Err(error) = store::conversation_store().create(&record) {
                    cx.emit(SessionEvent::Notify(format!("无法保存等待启动的会话：{error}").into()));
                    return false;
                }
                self.record = Some(record);
                registered = true;
                if let Err(error) = self.save_extension_overrides() {
                    cx.emit(SessionEvent::Notify(error.into()));
                }
            }
            self.scheduled = Some((NEXT_PROMPT.fetch_add(1, Ordering::Relaxed), message, project));
            if !self.persist_queue(cx) {
                self.scheduled.take();
                if registered && let Some(record) = self.record.take() {
                    let _ = store::conversation_store().discard_unsubmitted(&record);
                }
                return false;
            }
            self.draft_attachments.clear();
            cx.emit(SessionEvent::Updated);
            cx.notify();
            return true;
        }
        let result = self.launch_message(message, project, cx);
        if let Err(error) = &result { self.runner.note(Level::Error, format!("发送失败：{error}")); }
        if result.is_ok() { self.draft_attachments.clear(); }
        self.sync(cx);
        result.is_ok()
    }

    fn launch_message(&mut self, message: UserMessage, project: PathBuf, cx: &mut Context<Self>) -> Result<(), String> {
        let result = self.ensure_process_for(Some(&project), cx).and_then(|()| {
            if self.waiting_for_runtime() {
                if let Some(error) = self.runner.driver().startup_error() { return Err(error.to_owned()); }
                if self.pending_launch.is_some() { return Err("智能体正在连接，请稍候".into()); }
                self.pending_launch = Some((message, project));
                return Ok(());
            }
            self.prepare_submission(message, project, false, cx)
        });
        result
    }

    fn prepare_submission(&mut self, message: UserMessage, project: PathBuf, prepared: bool, cx: &mut Context<Self>) -> Result<(), String> {
        if self.pending_launch.is_some() { return Err("智能体正在连接，请稍候".into()); }
        if !prepared && self.runner.driver().activity() == Activity::Idle
            && let Some(probe) = self.runner.search_probe().cloned()
        {
            let mode = self.state().mode;
            let publish = self.search_publication();
            if publish.is_some() || probe.snapshot(mode).1.is_zero() {
                // OpenCode can issue a request immediately on session/resume.
                // Publish before writing the ACP prompt, with a bounded fallback.
                self.pending_launch = Some((message, project));
                let work = cx.background_spawn(async move {
                    if let Some(publish) = publish { let _ = publish(); }
                    else { probe.wait_for_snapshot(mode); }
                });
                self.search_wait = Some(cx.spawn(async move |this, cx| {
                    let timer = cx.background_executor().timer(Duration::from_millis(80));
                    smol::future::race(work, async move { timer.await; }).await;
                    this.update(cx, |this, cx| {
                        this.search_wait = None;
                        this.advance_launch(true, cx);
                        this.sync(cx);
                    }).ok();
                }));
                return Ok(());
            }
        }
        match self.runner.prepare_runtime() {
            Err(error) => {
                self.cancel_launch(cx);
                return Err(error.0);
            }
            Ok(true) => {
                // Codex answers once its thread has finished starting, which can take seconds.
                // This is part of starting the agent, so it shares the startup limit.
                // No user message has been written. Reuse launch cancellation
                // and draft restoration if the private acknowledgement is lost.
                self.pending_launch = Some((message, project));
                let timeout = self.agent.adapter().startup_timeout();
                self.launch_timeout = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(timeout).await;
                    this.update(cx, |this, cx| {
                        if this.runner.driver().runtime_pending() && this.pending_launch.is_some() {
                            this.runner.note(Level::Error, "智能体连接超时".into());
                            this.cancel_launch(cx);
                            this.sync(cx);
                        }
                    }).ok();
                }));
                return Ok(());
            }
            Ok(false) => {}
        }
        self.commit_submission(message, project, cx)
    }

    fn search_publication(&self) -> Option<impl FnOnce() -> std::io::Result<()> + Send + 'static> {
        self.open_code_stream.as_ref()?.publication(self.state().provider_session_id.clone()?,
            self.runner.search_probe()?.clone(), self.state().mode)
    }

    pub fn start_scheduled(&mut self, cx: &mut Context<Self>) {
        let next = self.scheduled.take().or_else(|| {
            if !self.follow_ups_ready || self.occupies_slot() || self.pending_handoff.is_some() { return None; }
            self.follow_ups_ready = false;
            let index = self.follow_ups.iter().position(|(id, _, _)| !self.uncertain_messages.contains(id))?;
            self.follow_ups.remove(index)
        });
        let Some(prompt) = next else { return; };
        let durable = self.conversation_id().is_some() && queue_journal::enabled();
        let (_, message, project) = prompt.clone();
        let preflight = if !cx.global::<AgentHost>().usable(self.agent) {
            Some("智能体已不可用")
        } else if !message.images.is_empty() && !attachments::supports_images(self.agent, self.model(cx).as_ref()) {
            Some("当前模型无法读取排队消息中的图片")
        } else { None };
        if durable && let Some(error) = preflight {
            self.follow_ups.push_front(prompt);
            self.pause_recovered_queue();
            let _ = self.persist_queue(cx);
            cx.emit(SessionEvent::Notify(format!("排队的消息未发送：{error}").into()));
            cx.emit(SessionEvent::Updated);
            cx.notify();
            return;
        }
        if durable {
            self.dispatched.push(prompt);
            if !self.persist_queue(cx) { self.recover_dispatched(); return; }
        }
        let draft = message.text.clone();
        let result = if let Some(error) = preflight { Err(error.into()) } else { self.launch_message(message, project, cx) };
        if let Err(error) = result {
            cx.emit(SessionEvent::Notify(format!("排队的消息未发送：{error}").into()));
            if durable { self.recover_dispatched(); }
            else { self.restore_follow_ups(cx); cx.emit(SessionEvent::RestoreDraft(draft)); }
        }
        cx.emit(SessionEvent::Updated);
        self.sync(cx);
    }

    fn show_gate(&mut self, cx: &mut Context<Self>) {
        if !self.gate {
            self.gate = true;
            let existing = self.items.len() - self.appended_rows;
            self.scroller.update(cx, |scroller, cx| scroller.splice(existing..existing, 1, cx));
        }
        self.scroller.update(cx, |scroller, cx| scroller.scroll_to_end(cx));
        cx.notify();
    }

    pub fn refresh_gate(&self, cx: &mut Context<Self>) {
        if self.gate {
            let end = self.items.len();
            self.scroller.update(cx, |scroller, cx| scroller.remeasure_items(end..end + 1, cx));
            cx.notify();
        }
    }

    pub fn cancelable_follow_ups(&self) -> Vec<u64> {
        self.runner.driver().cancelable_follow_ups()
    }

    pub fn cancel_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.runner.cancel_queued(id) {
            self.sync(cx);
        }
    }

    pub fn toggle_plan_bar(&mut self, cx: &mut Context<Self>) {
        if let Some(plan) = &mut self.plan && plan.leaving.is_none() {
            plan.opened = !plan.opened;
            plan.toggled = Some(Instant::now());
            cx.notify();
        }
    }

    pub fn plan_stopped(&self, id: u64) -> bool {
        self.runner.driver().plan_stopped(id)
    }

    #[cfg(all(test, feature = "ui-test"))]
    pub(crate) fn register_development_fixture(&mut self) {
        self.record = Some(ConversationMeta::new("development".into(), self.cwd.clone(), self.cwd.clone(),
            self.descriptor().id.into(), agent_core::now_ms()));
    }

    #[cfg(all(test, feature = "ui-test"))]
    pub fn apply_records_for_test(&mut self, records: &[agent_core::Record], replay: bool, cx: &mut Context<Self>) {
        if replay {
            self.runner.driver_mut().restore(None, &[records.to_vec()]);
            self.sync_rows(None, cx);
            cx.notify();
        } else {
            for record in records { self.runner.driver_mut().apply(record); }
            self.sync(cx);
        }
    }

    fn commit_submission(&mut self, mut message: UserMessage, project: PathBuf, cx: &App) -> Result<(), String> {
        self.confirm_recovery()?;
        self.turn_jobs.clear();
        let index = store::conversation_store();
        let first = self.record.is_none();
        if first {
            let title = if let Some(hint) = &self.title_hint { hint.clone() } else if self.has_history() { self.title().to_string() } else {
                let (body, files) = attachments::split(crate::group::display_text(crate::extensions::knowledge::split_context(&message.text).0));
                if body.trim().is_empty() { files.first().map_or_else(|| "新对话".into(), |file| file.name().to_owned()) }
                else { store::first_line(body) }
            };
            let mut record = ConversationMeta::new(title, project, self.cwd.clone(), self.descriptor().id.to_string(), agent_core::now_ms());
            record.opencode_runtime = self.open_code_stream.as_ref().is_some_and(agent_acp::OpenCodeStream::runtime_enabled);
            record.resume.clone_from(&self.resume);
            record.group.clone_from(&self.link);
            record.model_route=self.route.as_ref().map(crate::pane::model_key);
            record.from_group.clone_from(&self.origin_group);
            index.create(&record).map_err(|error| format!("无法登记会话：{error}"))?;
            self.record = Some(record);
            if let Err(error) = self.save_extension_overrides() { self.runner.note(Level::Warning, error); }
        }
        let handoff = self.prepare_handoff_prompt(&mut message, cx)?;
        let record = self.record.as_ref().expect("record registered before send");
        let gate = self.extension_stage.as_ref().and_then(|stage| stage.gate.as_ref());
        let begin = self.runner.driver().activity() == Activity::Idle;
        if !begin && let Some(gate) = gate { gate.note_input(); }
        let review_start = begin.then(|| self.start_changes(record.id)).flatten();
        if begin && let Some(gate) = gate {
            let allow_writes = (self.link.is_none() || self.inherited) && self.group.is_none() && self.automation_id().is_none()
                && !matches!(self.state().mode, PermissionMode::ReadOnly | PermissionMode::Plan);
            let ordinary_chat = self.origin_group.is_none() && record.from_group.is_none() && record.handoffs.is_empty();
            gate.begin_turn(
                allow_writes,
                ordinary_chat,
                Some(record.id),
                self.mode() == PermissionMode::Bypass,
            );
            gate.set_review_route(crate::extensions::turn_receipt::route(self.descriptor().id.as_ref(), self.model(cx)));
            if self.extension_stage.as_ref().is_some_and(|s| s.questions) {
                gate.enable_questions();
            }
        }
        let work = self.extension_stage.as_ref().filter(|s|s.execution && begin
            && !matches!(self.state().mode, PermissionMode::ReadOnly | PermissionMode::Plan));
        let mut context = Vec::new();
        if let Some(stage) = work {
            if let Some(gate)=gate {
                gate.enable_work();
                if let Some(profile) = stage.profile.as_ref()
                    && let Some(note) = gate.track_work(index.revision_phase(record,0),profile,stage.restore_work || handoff.is_some()) {
                    context.push(note);
                }
            }
            if handoff.is_none() && context.is_empty() && let Some(note)=crate::extensions::work_context::recap(self.items.iter().map(|i| &i.kind),stage.restore_work) {
                context.push(note);
            }
            context.extend(stage.preflight.iter().cloned());
        }
        if begin && let Some(stage) = self.extension_stage.as_ref()
            && let Some(note) = crate::extensions::work_context::plugin_updates(&crate::extensions::root(), &record.id.to_string(), &stage.plugins) {
            context.insert(0, note);
        }
        let mut instructions = self.pending_instructions.take();
        if let Some(snapshot) = &mut instructions {
            if !self.runner.driver().instructions_available() {
                for slot in [0, 1, 2, 3, 6] { snapshot.parts[slot].clear(); }
            }
            if let Err(error) = snapshot.store(&crate::extensions::root(), record.id, crate::extensions::base_prompt::Delivery::Pending) {
                self.runner.note(Level::Warning, format!("保存指令快照失败：{error}"));
            }
        }
        let note = crate::extensions::work_context::bounded_note(&context);
        let mut attempted = None;
        let sent = if let Some(delivery) = handoff {
            self.runner.send_handoff(&message, index.active_stages(record), note.as_deref(), || {
                let mut updated = record.clone();
                updated.handoffs.last_mut().unwrap().delivery = Some(delivery);
                index.update(&updated).map_err(|e| agent_core::Rejection(format!("保存交接请求失败：{e}")))?;
                attempted = Some(updated);
                Ok(())
            })
        } else {
            self.runner.send_recorded_with_context(&message, index.active_stages(record), note.as_deref())
        };
        if let Some(mut snapshot) = instructions {
            use crate::extensions::base_prompt::Delivery;
            let delivery = if sent.is_ok() { Delivery::Sent } else { Delivery::Failed };
            if let Err(error) = snapshot.store(&crate::extensions::root(), record.id, delivery) {
                self.runner.note(Level::Warning, format!("更新指令记录失败：{error}"));
            }
            if sent.is_err() { self.pending_instructions = Some(snapshot); }
        }
        if begin && sent.is_err() && let Some(gate) = gate { gate.stop(); }
        if (matches!(sent, Ok(true)) || (sent.is_ok() && work.is_some() && context.is_empty()))
            && let Some(stage) = self.extension_stage.as_mut() {
            stage.restore_work=false;
            stage.preflight=None;
        }
        if sent.is_err() && first {
            match index.discard_unsubmitted(record) {
                Ok(()) => {
                    crate::extensions::base_prompt::discard_unsent(&crate::extensions::root(), record.id);
                    self.record = None;
                }
                Err(error) => log::warn!("cannot roll back unsent conversation {}: {error}", record.id),
            }
        }
        if let Some(updated) = attempted { self.record = Some(updated); }
        let warnings = std::mem::take(&mut self.pending_claude_warnings);
        sent.map_err(|error| error.to_string())?;
        if begin { self.review_changes.start = review_start; }
        self.note_claude_warnings(warnings);
        self.modified = Some(SystemTime::now());
        self.wrote_conversation = true;
        Ok(())
    }

    fn waiting_for_runtime(&self) -> bool {
        self.search_wait.is_some() || self.runner.driver().runtime_pending()
            || (self.runner.driver().needs_handshake() && !self.runner.driver().ready())
            || (self.resume.is_some() && self.native_observed && !self.state().native_confirmed)
    }

    fn advance_launch(&mut self, prepared: bool, cx: &mut Context<Self>) {
        let err = self.runner.driver().startup_error().map(str::to_owned)
            .or_else(|| (!self.runner.has_process()).then(|| "智能体在连接时退出".into()));
        let ready = !self.waiting_for_runtime() && self.runner.has_process();
        if (ready || err.is_some()) && let Some((message, project)) = self.pending_launch.take() {
            self.launch_timeout = None;
            let draft = message.text.clone();
            if let Err(error) = match err { Some(error) => Err(error), None => self.prepare_submission(message, project, prepared, cx) } {
                if self.launched.is_none() && matches!(self.agent, AgentKind::OpenCode | AgentKind::Gemini) && self.runner.driver().startup_needs_login() {
                    cx.global_mut::<AgentHost>().mark_login_needed(self.agent);
                    self.show_gate(cx);
                } else {
                    self.runner.note(Level::Error, format!("发送失败：{error}"));
                }
                cx.emit(SessionEvent::RestoreDraft(draft));
                if !ready { self.cancel_launch(cx); }
            }
        }
    }

    fn cancel_launch(&mut self, cx: &mut Context<Self>) {
        self.search_wait = None;
        self.pending_claude_warnings.clear();
        if let Some((message, _)) = self.pending_launch.take() {
            cx.emit(SessionEvent::RestoreDraft(message.text));
        }
        if let Some(process) = self.release_process() {
            self._io_task = None;
            cx.background_spawn(async move { process.shutdown(Duration::from_secs(2)) }).detach();
        }
    }

    /// Stop the run. Queued messages come back to the composer.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(gate) = self.extension_stage.as_ref().and_then(|s| s.gate.as_ref()) {
            gate.pause_work();
        }
        self.cancel_member_requests(cx);
        self.computer_app = None;
        self.stop_extensions();
        if self.group.is_some() { self.group_stop(cx); return; }
        self.restore_follow_ups(cx);
        if let Some((_, message, _)) = self.scheduled.take() {
            self.pending_claude_warnings.clear();
            let _ = self.persist_queue(cx);
            cx.emit(SessionEvent::RestoreDraft(message.text));
            cx.emit(SessionEvent::Updated);
            cx.notify();
            return;
        }
        if self.pending_launch.is_some() {
            self.launch_timeout = None;
            self.cancel_launch(cx);
            self.sync(cx);
            return;
        }
        if !self.runner.has_process() {
            return;
        }
        for item in &mut self.items {
            if let Some(watch) = item.watch.as_deref_mut() && watch.elapsed.is_none() {
                watch.phase = command_watch::Phase::Ending;
                watch.changed = Instant::now();
            }
        }
        self.runner.interrupt();
        if let Some(grace) = self.agent.adapter().stop_grace() && self.status() != Status::Idle {
            self.stop_deadline = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(grace).await;
                this.update(cx, |this, cx| {
                    this.stop_deadline = None;
                    if this.status() == Status::Idle { return; }
                    let Some(process) = this.release_process() else { return };
                    this._io_task = None;
                    cx.background_spawn(async move { process.shutdown(Duration::from_secs(2)) }).detach();
                    this.sync(cx);
                }).ok();
            }));
        }
        self.sync(cx);
    }

    fn restore_follow_ups(&mut self, cx: &mut Context<Self>) {
        if !self.dispatched.is_empty() || self.restored_queue || !self.uncertain_messages.is_empty() {
            self.recover_dispatched();
            let _ = self.persist_queue(cx);
            return;
        }
        self.follow_ups_ready = false;
        self.follow_ups_paused = false;
        while let Some((_, message, _)) = self.follow_ups.pop_back() {
            cx.emit(SessionEvent::RestoreDraft(message.text));
        }
        let _ = self.persist_queue(cx);
    }

    /// Answer an approval request. `edited` replaces the command the agent
    /// proposed. `reason` tells the agent why the user declined.
    pub fn answer_approval(&mut self, item_id: u64, choice: ApprovalChoice, edited: Option<String>, reason: String, cx: &mut Context<Self>) -> bool {
        if item_id >= ARCHIVE_BASE { return false; }
        let request = self.row(item_id).and_then(|item| match &item.kind {
            ItemKind::Tool(tool) if tool.status == ToolStatus::AwaitingApproval
                && tool.approval_prompt.as_ref().is_none_or(|prompt| prompt.choices.contains(&choice)) => tool.approval_request.clone(),
            _ => None,
        });
        let Some(request) = request else {
            return false;
        };
        let answer = Answer::Approval { choice, edited, reason: reason.trim().to_string() };
        let accepted = self.runner.respond(&request, answer).map_err(|rejection| {
            log::warn!("approval response failed: {rejection}");
        }).is_ok();
        self.sync(cx);
        accepted
    }

    pub fn answer_dialog(&mut self, item_id: u64, answer: QuestionAnswer, cx: &mut Context<Self>) {
        if self.extension_dialog.as_ref().is_some_and(|d| d.id == item_id)
            && let Some(gate) = self.extension_stage.as_ref().and_then(|s| s.gate.as_ref())
        {
            gate.answer_dialog(item_id, answer);
            self.extension_dialog = gate.dialog();
            cx.notify();
            cx.emit(SessionEvent::Updated);
            return;
        }
        if item_id >= ARCHIVE_BASE { return; }
        let request = self.row(item_id).and_then(|item| match &item.kind {
            ItemKind::Question(question) if question.answer.is_none() => Some(question.request_id.clone()),
            _ => None,
        });
        let Some(request) = request else {
            return;
        };
        if let Err(rejection) = self.runner.respond(&request, Answer::Question { answer }) {
            log::warn!("dialog response failed: {rejection}");
        }
        self.sync(cx);
    }

    /// The agent resolves timed-out dialogs on its own. Mark them so the panel closes.
    pub fn expire_dialogs(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let expired: Vec<String> = self
            .items
            .iter()
            .filter_map(|item| match &item.kind {
                ItemKind::Question(question) if question.answer.is_none() && item.deadline.is_some_and(|deadline| deadline <= now) => {
                    Some(question.request_id.clone())
                }
                _ => None,
            })
            .collect();
        if expired.is_empty() {
            return;
        }
        for request in expired {
            let _ = self.runner.respond(&request, Answer::Question { answer: QuestionAnswer::TimedOut });
        }
        self.sync(cx);
    }

    pub fn compact(&mut self, instructions: String, cx: &mut Context<Self>) {
        let instructions = instructions.trim().to_string();
        let instructions = (!instructions.is_empty()).then_some(instructions);
        self.compaction_focus = instructions.clone();
        if !self.run_command(SessionCommand::Compact { instructions }, cx) {
            self.compaction_focus = None;
        } else if self.agent == AgentKind::OpenCode {
            self.compaction_timeout = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(120)).await;
                this.update(cx, |this, cx| this.receive_agent_output(vec![agent_core::Output::Frame {
                    at: agent_core::now_ms(),
                    frame: serde_json::json!({"method":"dolina/opencode-compaction-unconfirmed"}),
                }], cx)).ok();
            }));
        }
    }

    pub fn set_auto_compaction(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.set_option(ChatOption::AutoCompaction(enabled), cx);
    }

    /// Duplicate this conversation into a new session file and keep working in the copy.
    pub fn clone_session(&mut self, cx: &mut Context<Self>) {
        if self.can_copy_session() {
            self.run_command(SessionCommand::Fork, cx);
        }
    }

    pub fn export_html(&mut self, cx: &mut Context<Self>) {
        self.run_command(SessionCommand::ExportHtml, cx);
    }

    /// Send a one-off command, starting the agent if needed. The result arrives as a notification.
    fn run_command(&mut self, command: SessionCommand, cx: &mut Context<Self>) -> bool {
        let result = self.ensure_process(cx).and_then(|()| self.confirm_recovery())
            .and_then(|()| self.runner.command(&command).map_err(|rejection| rejection.0));
        if let Err(error) = &result {
            cx.emit(SessionEvent::Notify(error.clone().into()));
        }
        self.sync(cx);
        result.is_ok()
    }

    pub fn toggle_expanded(&mut self, item_id: u64, cx: &mut Context<Self>) {
        self.toggle_row_panel(item_id, false, cx);
    }

    pub(crate) fn toggle_images(&mut self, item_id: u64, cx: &mut Context<Self>) {
        self.toggle_row_panel(item_id, true, cx);
    }

    fn toggle_row_panel(&mut self, item_id: u64, images: bool, cx: &mut Context<Self>) {
        let Some(index) = self.index_of(item_id) else {
            return;
        };
        let handoff = self.handoff_rows.contains_key(&item_id);
        let item = &mut self.items[index];
        if !handoff && !matches!(item.kind, ItemKind::Tool(_) | ItemKind::Reasoning { .. } | ItemKind::Todos(_))
            && !matches!(&item.kind,ItemKind::Assistant{text,..} if crate::crew::development::Proposal::parse(text).is_ok()) {
            return;
        }
        let started = Instant::now();
        if images {
            item.images_panel = Some((!item.images_panel.is_some_and(|(open, _)| open), started));
        } else {
            item.expanded = !item.expanded;
            item.toggled = Some(started);
        }
        // A command inside a step group is drawn, and measured, on the group's head row.
        self.changed_rows.insert(self.drawn_row(index));
        self.finish_frame(cx);
        cx.notify();
        if !cx.reduce_motion() {
            cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(FRAME).await;
                if !this.update(cx, |this, cx| {
                    let Some(index) = this.index_of(item_id) else { return false; };
                    let item = &this.items[index];
                    let toggled = if images { item.images_panel.map(|(_, at)| at) } else { item.toggled };
                    if toggled != Some(started) { return false; }
                    this.changed_rows.insert(this.drawn_row(index));
                    this.finish_frame(cx);
                    cx.notify();
                    started.elapsed() < crate::timeline::HANDOFF_EXPAND
                }).unwrap_or(false) { break; }
            }).detach();
        }
    }

    pub fn set_model(&mut self, model: ModelInfo, cx: &mut Context<Self>) {
        if self.development_job.is_some() {
            cx.emit(SessionEvent::Notify("请等待当前开发任务结束再切换模型".into()));
            return;
        }
        if let Err(e)=self.apply_route(model,cx){cx.emit(SessionEvent::Notify(e.into()));}
    }

    pub(crate) fn apply_route(&mut self,model:ModelInfo,cx:&mut Context<Self>)->Result<(),String>{
        let host=cx.global::<AgentHost>();
        if let Some(reason)=host.catalog.why(self.agent,&model){return Err(reason.into())}
        let unified=model.provider.starts_with("pg-");
        let explicit=unified||model.provider.starts_with("native:");
        let mut wire=model.clone();
        if !unified && explicit {
            wire.provider=self.agent.native_provider(&model.provider).ok_or("原生模型不可用")?.into();
        }
        if unified {
            match self.agent{
                AgentKind::OpenCode=>{wire.id=format!("{}/{}",model.provider,model.id);wire.provider="dolina".into();}
                AgentKind::Codex|AgentKind::Claude|AgentKind::Gemini=>wire.provider="dolina".into(),
                _=>{}
            }
        }
        if self.runner.has_process() && (unified||self.launched.is_some()){
            if self.status()!=Status::Idle{return Err("请等待当前回复结束再切换模型".into())}
            let hot=unified && self.launched.as_ref().is_some_and(|i|{
                (self.agent != AgentKind::Gemini || i.model_id == model.id) &&
                (i.provider_id==model.provider||matches!(self.agent,AgentKind::Pi|AgentKind::OpenCode)) &&
                i.providers.iter().any(|p|p.id==model.provider && p.models.iter().any(|m|m.id==model.id))
            });
            if !hot {
                if self.wrote_conversation && self.resume.is_none(){return Err("等待智能体保存会话后再切换".into())}
                self.release_if_idle(cx);
                if self.runner.has_process(){return Err("会话仍在运行".into())}
                self.launched=None;
            }
        }
        let before = (self.has_history() && self.manages_follow_ups() && self.model_feedback.is_none())
            .then(||(self.model(cx), self.effort(cx)));
        self.runner.set_option(ChatOption::Model(wire)).map_err(|e|e.to_string())?;
        if let Some(before)=before{self.model_feedback=Some(ModelFeedback{before,confirmed:None});}
        self.route=explicit.then_some(model.clone());
        if let Some(r)=&mut self.record{
            r.model_route=self.route.as_ref().map(crate::pane::model_key);
            store::conversation_store().update(r).map_err(|e|e.to_string())?;
        }
        if explicit && self.link.is_none() && self.development_root.is_none() {cx.global_mut::<AgentHost>().remember(self.agent,&model);}
        self.sync(cx);
        Ok(())
    }

    pub fn set_thinking(&mut self, level: Effort, cx: &mut Context<Self>) {
        self.set_option(ChatOption::Effort(level), cx);
    }

    pub fn set_approval(&mut self, mode: PermissionMode, cx: &mut Context<Self>) {
        if self.state().mode != mode {
            self.cancel_member_requests(cx);
            self.grants.clear_active();
            let restricted = matches!(mode, PermissionMode::ReadOnly | PermissionMode::Plan);
            if restricted { self.computer_app = None; }
            if restricted || self.development_job.is_some() {
                let had_prompt = self.extension_approval.is_some() || self.extension_dialog.is_some();
                self.stop_extensions();
                if had_prompt { cx.emit(SessionEvent::Updated); }
            }
        }
        self.set_option(ChatOption::Mode(mode), cx);
        if let Some(gate) = self.extension_stage.as_ref().and_then(|stage| stage.gate.as_ref()) {
            gate.set_full_access(self.mode() == PermissionMode::Bypass);
        }
    }

    /// Applied now when the agent runs, otherwise when it next starts.
    fn set_option(&mut self, option: ChatOption, cx: &mut Context<Self>) {
        let before = if !self.has_history() || !self.manages_follow_ups() || self.model_feedback.is_some() {
            None
        } else {
            match &option {
                ChatOption::Model(next) if self.model(cx).is_none_or(|old| old.id != next.id || old.provider != next.provider) =>
                    Some((self.model(cx), self.effort(cx))),
                ChatOption::Effort(next) if self.effort(cx) != *next => Some((self.model(cx), self.effort(cx))),
                _ => None,
            }
        };
        if let Err(rejection) = self.runner.set_option(option) {
            log::warn!("setting failed: {rejection}");
        } else if let Some(before) = before {
            self.model_feedback = Some(ModelFeedback { before, confirmed: None });
        }
        self.sync(cx);
    }

    fn release_process(&mut self) -> Option<agent_core::Process> {
        let process = self.runner.release();
        self.model_bridges.clear();
        process
    }

    /// Stop the agent process when nothing is happening in this session.
    pub fn release_if_idle(&mut self, cx: &mut Context<Self>) {
        if self.group.is_some() { self.group_release(cx); return; }
        if self.status() != Status::Idle || !self.follow_ups.is_empty() || !self.open_code_subagents.is_empty() {
            return;
        }
        let Some(process) = self.release_process() else {
            return;
        };
        self._io_task = None;
        let stage = self.extension_stage.take();
        cx.background_spawn(async move {
            process.shutdown(Duration::from_secs(2));
            drop(stage);
        }).detach();
        self.sync(cx);
    }

    fn ensure_process(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        self.ensure_process_for(None, cx)
    }

    fn ensure_process_for(&mut self, project: Option<&std::path::Path>, cx: &mut Context<Self>) -> Result<(), String> {
        if self.loading { return Err("正在读取会话，请稍候".into()); }
        if matches!(self.work_target, WorkTarget::New | WorkTarget::Creating) {
            return Err("请先发送消息创建 Worktree。".into());
        }
        crate::git::worktree::validate(&self.cwd)?;
        if self.awaiting_fork { return Err("正在读取会话副本，请稍候".into()); }
        if let Some(error) = &self.recovery_error {
            return Err(format!("无法恢复原会话：{error}"));
        }
        let resume = match self.resume.as_ref().map(|reference| self.agent.adapter().resume_argument(reference)).transpose() {
            Ok(resume) => resume,
            // Pi may report the target before it writes the first turn. The
            // original live process can still take a queued message.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !self.native_observed
                && self.runner.has_process() && self.wrote_conversation => None,
            Err(error) => return Err(format!("无法恢复原会话：{error}")),
        };
        let injection=if let Some(m)=self.route.as_ref().filter(|m|m.provider.starts_with("pg-")){
            Some(cx.global::<AgentHost>().catalog.inject(&crate::model_config::Paths::detect(),self.agent,m)?)
        }else{None};
        if injection.is_none() && cx.global::<AgentHost>().get(self.agent).requires_unified_model() {
            return Err("原生账号不可用，请选择已配置的模型".into());
        }
        if self.runner.has_process() && self.launched.as_ref().map(|i|&i.providers)!=injection.as_ref().map(|i|&i.providers){
            if self.wrote_conversation && resume.is_none(){return Err("无法安全恢复原会话".into())}
            self.release_if_idle(cx);
            if self.runner.has_process(){return Err("模型配置已变更，请等待当前回复结束".into())}
        }
        let root = crate::extensions::root();
        let project = crate::extensions::canonical(project.or_else(|| self.record.as_ref().map(|record| record.project.as_path())).unwrap_or(&self.cwd));
        let group = self.link.is_some() && !self.inherited;
        let read_only = group || matches!(self.state().mode, PermissionMode::ReadOnly | PermissionMode::Plan);
        let library = crate::extensions::Library::load(&root).map_err(|error| format!("无法读取扩展库：{error}"))?;
        let review_stamp = if group { vec![] } else { crate::extensions::project_sources::stamp(&library, &project) };
        let computer = crate::extensions::computer::ready().is_some() && !read_only;
        let stamp = (library.revision, crate::plugins::revision(&root), review_stamp,
            project.clone(), read_only, self.extension_overrides.clone(), computer);
        if self.runner.has_process() {
            if self.extension_stamp.as_ref() == Some(&stamp) || self.status() != Status::Idle || self.pending_launch.is_some()
                || self.wrote_conversation && resume.is_none() || !self.open_code_subagents.is_empty() {
                return Ok(());
            }
            if let Some(process) = self.release_process() {
                self._io_task = None;
                let stage = self.extension_stage.take();
                cx.background_spawn(async move {
                    process.shutdown(Duration::from_secs(2));
                    drop(stage);
                }).detach();
            }
        }
        let first_handoff_turn = self.record.as_ref().is_some_and(|record| !record.handoffs.is_empty())
            && !self.wrote_conversation
            && !self.runner.driver().items().iter().any(|item| matches!(item.kind, ItemKind::User { .. }));
        if resume.is_none() && self.record.as_ref().is_some_and(|record| !record.awaiting_first_prompt) && !first_handoff_turn {
            return Err("无法恢复原会话：没有已保存的原生恢复引用".into());
        }
        let binary = cx.global::<AgentHost>().get(self.agent).binary.clone().ok_or(self.agent.missing_hint())?;
        let state = self.state();
        let conversation = format!("{:?}", cx.entity_id());
        use crate::extensions::base_prompt::{self, Delivery, Snapshot};
        let agent = self.descriptor().id;
        let linked = group || self.group.is_some() || self.origin_group.is_some();
        #[cfg(target_os = "macos")]
        let linked = linked || self.isolated.is_some();
        let resolution = crate::extensions::Resolution::Launch {
            interactive: base_prompt::execution_chat(linked, self.record.as_ref())
                && self.automation_id().is_none() && self.link.is_none(),
            crew: if self.link.is_none() { crate::crew::call::endpoint() } else { None },
            delegation: self.supports_delegation(),
            managed_gemini: self.agent == AgentKind::Gemini && injection.is_some(),
        };
        let (mut extensions, stage) = crate::extensions::resolve_for(&root, &project, self.descriptor().id,
            read_only, group, &self.extension_overrides, &conversation, &self.extra_dirs, resolution)
            .map_err(|error| format!("无法准备会话扩展：{error}"))?;
        if let Some(record) = self.record.as_ref().filter(|r| !r.handoffs.is_empty())
            && !linked && self.link.is_none() && self.automation_id().is_none()
            && !self.extension_overrides.mcp_off.contains(handoff_context::SERVER)
            && let Some(stage) = stage.as_ref()
            && let Some(source) = handoff_context::Source::new(crate::host::data_dir(), record)
        {
            stage.attach_handoff(&mut extensions, source)?;
        }
        let mut pending = None;
        let fresh = resume.is_none() && self.record.as_ref().is_none_or(|r| r.awaiting_first_prompt && r.fork_origin.is_none());
        if base_prompt::eligible(agent, linked, self.record.as_ref()) {
            if fresh {
                let scope = (!store::is_chat_dir(&self.cwd)).then_some(project.as_path());
                let snapshot = Snapshot::build(&root, agent, scope, state.mode, &extensions)
                    .map_err(|error| format!("无法准备系统指令：{error}"))?;
                snapshot.apply(&mut extensions, true);
                pending = Some(snapshot);
            } else if let Some(id) = self.conversation_id()
                && let Some(snapshot) = base_prompt::load(&root, id)?
                && snapshot.delivery == Delivery::Sent && snapshot.agent == agent
            {
                snapshot.apply(&mut extensions, false);
            }
        }
        if stage.as_ref().is_some_and(|s|s.execution) && base_prompt::supported(agent)
            && !extensions.instructions.as_deref().is_some_and(|s|s.contains(base_prompt::EXECUTION.trim())) {
            // Legacy snapshots and handoffs retain their saved settings.
            extensions.instructions.get_or_insert_default().push_str(&format!("\n\n{}",base_prompt::EXECUTION));
        }
        if self.agent == AgentKind::OpenCode {
            extensions.runtime_search = base_prompt::ordinary_chat(linked, self.record.as_ref())
                && (fresh || self.record.as_ref().is_some_and(|r| r.opencode_runtime));
        }
        // Compare the original provider configuration across turns, never
        // the ephemeral loopback ports or credentials of a running adapter.
        extensions.persistence.clone_from(&self.persistence);
        if self.agent == AgentKind::Codex && self.persistence == agent_core::SessionPersistence::Native
            && self.resume.as_ref().is_none_or(agent_codex::is_managed)
        {
            // Existing native history stays in its original store. Never silently
            // fall back to the native sidebar if a private launch fails.
            extensions.persistence = agent_core::SessionPersistence::Managed(
                agent_codex::managed_home().map_err(|e| format!("无法准备 Codex 会话目录：{e}"))?
            );
        }
        if let agent_core::SessionPersistence::Managed(dir) = &self.persistence {
            std::fs::create_dir_all(dir).map_err(|e| format!("无法准备成员会话目录：{e}"))?;
        }
        extensions.model_injection = injection.clone();
        let bridges = crate::model_config::bridge::prepare(self.agent, &mut extensions.model_injection)?;
        let launch = Launch { cwd: self.cwd.clone(), resume, mode: state.mode, extra_dirs: self.extra_dirs.clone(), extensions };
        let mut spawn = self.agent.adapter().command(&binary, &launch);
        if self.agent == AgentKind::Pi {
            // Pi enforces the selected permissions in the bundled extension.
            if !spawn.env.iter().any(|(name, _)| name == "DOLINA_COMMAND_CONTROL") {
                return Err("无法加载 Pi 权限扩展，已停止启动。".into());
            }
            if injection.is_some() && !spawn.env.iter().any(|(name, _)| name == "DOLINA_PI_PROVIDERS") {
                return Err("Pi 模型扩展不可用".into());
            }
        }
        self.launched = injection;
        let stream = if self.agent == AgentKind::OpenCode {
            let version = cx.global::<AgentHost>().get(self.agent).version.as_deref().unwrap_or_default();
            agent_acp::OpenCodeStream::install_with_runtime(&mut spawn, version, launch.extensions.runtime_search).unwrap_or_else(|error| {
                log::debug!("OpenCode live command feed unavailable: {error}");
                None
            })
        } else { None };
        let output = if self.runner.driver().needs_handshake() {
            self.runner.start_with_launch(&spawn, &launch)
        } else {
            self.runner.start(&spawn)
        }.map_err(|error| format!("启动 {} 失败：{error}", self.descriptor().label))?;
        self.model_bridges = bridges;
        self.extension_stage = stage;
        self.pending_instructions = pending;
        self.extension_stamp = Some(stamp);
        self.watch_extensions(cx);
        self.open_code_stream = stream;
        if self.waiting_for_runtime() {
            let timeout = self.agent.adapter().startup_timeout();
            self.launch_timeout = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(timeout).await;
                this.update(cx, |this, cx| {
                    if this.waiting_for_runtime() && this.runner.has_process() {
                        this.runner.note(Level::Error, "智能体连接超时".to_string());
                        this.cancel_launch(cx);
                        this.sync(cx);
                    }
                }).ok();
            }));
        }

        self._io_task = Some(cx.spawn(async move |this, cx| {
            while let Ok(first) = output.recv().await {
                let mut batch = vec![first];
                while let Ok(next) = output.try_recv() {
                    batch.push(next);
                }
                let applied = this.update(cx, |this, cx| {
                    this.receive_agent_output(batch, cx);
                });
                if applied.is_err() {
                    break;
                }
                cx.background_executor().timer(FRAME).await;
            }
        }));
        Ok(())
    }

    fn receive_agent_output(&mut self, batch: Vec<agent_core::Output>, cx: &mut Context<Self>) {
        let start = self.runner.driver().items().len();
        let active = self.runner.driver().activity() != Activity::Idle;
        let expected_stop = self.stop_deadline.is_some() || self.pending_handoff.is_some();
        let mut exit = None;
        let mut refresh_search = false;
        for output in batch {
            if self.open_code_stream.is_some() && let agent_core::Output::Frame { frame, .. } = &output {
                let update = &frame["params"]["update"];
                refresh_search |= update["sessionUpdate"] == "tool_call_update"
                    && matches!(update["status"].as_str(), Some("completed" | "failed"));
            }
            let unexpected_exit = if let agent_core::Output::Exit(code) = &output
                && self.runner.driver().activity() != Activity::Idle && !expected_stop
            {
                Some((*code, self.runner.driver().items().len()))
            } else { None };
            self.runner.receive(output);
            if let Some((code, from)) = unexpected_exit {
                let row = self.runner.driver().items().iter().skip(from).rev().find_map(|row| {
                    matches!(row.kind, ItemKind::Notice { level: Level::Error | Level::Warning, .. }).then_some(row.id)
                });
                exit = Some((code, row));
            }
        }
        if refresh_search && let Some(publish) = self.search_publication() {
            cx.background_spawn(async move { let _ = publish(); }).detach();
        }
        self.advance_launch(false, cx);
        if !self.runner.has_process() { self.model_bridges.clear(); self.stop_extensions(); self.extension_poll = None; self.extension_stage.take(); }
        let reported = if let Some((code, row)) = exit {
            let detail = code.map_or_else(|| "进程在回复过程中中断。".to_owned(),
                |code| format!("进程在回复过程中退出（退出码 {code}）。"));
            let detail = format!("{detail} 未完成的工作没有自动重试。");
            let row = row.or_else(|| {
                self.runner.note(Level::Error, detail.clone());
                self.runner.driver().items().last().map(|row| row.id)
            });
            row.map(|row| (row, "Agent 意外退出", detail))
        } else if active && !expected_stop && self.runner.driver().activity() == Activity::Idle {
            self.runner.driver().items().iter().skip(start).rev().find_map(|row| match &row.kind {
                ItemKind::Notice { level: Level::Error, text } => Some((row.id, "Agent 执行失败", text.clone())),
                _ => None,
            })
        } else { None };
        if let Some((row, title, detail)) = reported {
            self.recover_dispatched();
            let _ = self.persist_queue(cx);
            self.failures.push(RunFailure { row, title, detail, handled: false });
            cx.emit(SessionEvent::RunFailed(row));
        }
        self.sync(cx);
    }

    #[cfg(all(test, feature = "ui-test"))]
    pub(crate) fn attach_gate_for_test(&mut self, gate: crate::extensions::approval::Gate, cx: &mut Context<Self>) {
        self.extension_stage = Some(crate::extensions::Stage::for_test(gate));
        self.watch_extensions(cx);
    }

    #[cfg(all(test, feature = "ui-test"))]
    pub(crate) fn extension_gate_for_test(&self) -> Option<&crate::extensions::approval::Gate> {
        self.extension_stage.as_ref().and_then(|stage| stage.gate.as_ref())
    }

    #[cfg(all(test, feature = "ui-test"))]
    pub(crate) fn apply_process_output_for_test(&mut self, output: agent_core::Output, cx: &mut Context<Self>) {
        self.receive_agent_output(vec![output], cx);
    }

    fn confirm_recovery(&self) -> Result<(), String> {
        if self.resume.is_some() && self.native_observed && !self.state().native_confirmed {
            return Err("尚未确认恢复原会话，请稍候".into());
        }
        Ok(())
    }

    fn recover_open_code_reply(&mut self, id: u64, session: String, sent_at: u64, cx: &mut Context<Self>) {
        let program = cx.global::<AgentHost>().get(AgentKind::OpenCode).binary.clone();
        let cwd = self.cwd.clone();
        let stream = self.open_code_stream.clone().filter(|stream| stream.watch(id, &session, sent_at).is_ok());
        self.open_code_recovery = Some(cx.spawn(async move |this, cx| {
            let until = Instant::now() + Duration::from_secs(90);
            let delay = if stream.is_some() { Duration::from_millis(65) } else { Duration::from_millis(800) };
            let mut next_export = Instant::now();
            let mut previous = None;
            let mut inbox = None;
            let mut visible = String::new();
            let result = loop {
                let Some(program) = program.clone().filter(|_| Instant::now() < until) else { break None; };
                if let Some(stream) = stream.clone() {
                    let session = session.clone();
                    let snapshot = cx.background_spawn(async move { stream.snapshot(id, &session, sent_at) }).await;
                    if let Some(snapshot) = snapshot
                        && let (Some(key), Some(text)) = (snapshot["inbox"].as_str(), snapshot["text"].as_str())
                        && !text.is_empty() && text != visible
                        && inbox.as_deref().is_none_or(|current| current == key)
                    {
                        if inbox.is_none() { inbox = Some(key.to_owned()); }
                        let tail = text.strip_prefix(&visible);
                        let frame = serde_json::json!({"method":"dolina/opencode-command-text",
                            "params":{"call":id,"text":tail.unwrap_or(text),"replace":tail.is_none()}});
                        visible = text.to_owned();
                        if this.update(cx, |this, cx| this.receive_agent_output(vec![agent_core::Output::Frame {
                            at: agent_core::now_ms(), frame,
                        }], cx)).is_err() { return; }
                    }
                }
                if Instant::now() >= next_export {
                    let cwd = cwd.clone();
                    let session = session.clone();
                    let observed = cx.background_spawn(async move {
                        agent_acp::completed_command(&program, &cwd, &session, sent_at)
                    }).await;
                    if observed.is_some() && observed == previous { break observed; }
                    previous = observed;
                    next_export = Instant::now() + Duration::from_millis(800);
                }
                cx.background_executor().timer(delay).await;
            };
            let result = result.unwrap_or_else(|| serde_json::json!({"outcome":"unconfirmed"}));
            this.update(cx, |this, cx| this.receive_agent_output(vec![agent_core::Output::Frame {
                at: agent_core::now_ms(),
                frame: serde_json::json!({"method":"dolina/opencode-command-result",
                    "params":{"call":id,"outcome":result["outcome"],"text":result["text"]}}),
            }], cx)).ok();
        }));
    }

    fn recover_open_code_subagent(&mut self, call: String, child: String, parent: String, sent_at: u64, cx: &mut Context<Self>) {
        let program = cx.global::<AgentHost>().get(AgentKind::OpenCode).binary.clone();
        let cwd = self.cwd.clone();
        self.open_code_subagents.insert(call.clone(), cx.spawn(async move |this, cx| {
            let deadline = Instant::now() + Duration::from_secs(300);
            let result = loop {
                let Some(program) = program.clone().filter(|_| Instant::now() < deadline) else {
                    break serde_json::json!({"outcome":"unconfirmed","text":"未能确认 OpenCode 子 Agent 的运行结果。"});
                };
                let (cwd, child, parent) = (cwd.clone(), child.clone(), parent.clone());
                let result = cx.background_spawn(async move {
                    agent_acp::completed_subagent(&program, &cwd, &child, &parent, sent_at)
                }).await;
                if let Some(result) = result { break result; }
                cx.background_executor().timer(Duration::from_secs(1)).await;
            };
            this.update(cx, |this, cx| {
                this.open_code_subagents.remove(&call);
                this.receive_agent_output(vec![agent_core::Output::Frame {
                    at: agent_core::now_ms(),
                    frame: serde_json::json!({"method":"dolina/opencode-subagent-result",
                        "params":{"call":call,"child":child,"outcome":result["outcome"],"text":result["text"],"duration_ms":result["duration_ms"]}}),
                }], cx);
            }).ok();
        }));
    }

    // -----------------------------------------------------------------------
    // Rows from chat items
    // -----------------------------------------------------------------------

    /// Bring the rows up to date with the driver, then pass on its signals.
    fn sync(&mut self, cx: &mut Context<Self>) {
        self.reuse_commands();
        let mut refresh_usage = false;
        let mut finished = false;
        for signal in self.runner.driver_mut().take_signals() {
            if signal == Signal::Forked {
                self.awaiting_fork = true;
                continue;
            }
            let event = match signal {
                Signal::Notify(message) => SessionEvent::Notify(message.into()),
                Signal::RestoreDraft(text) => SessionEvent::RestoreDraft(text),
                Signal::FilesChanged => SessionEvent::FilesMayHaveChanged,
                Signal::Finished => {
                    finished = true;
                    refresh_usage = true;
                    if let Some(audit) = self.extension_stage.as_ref().and_then(|s| s.gate.as_ref())
                        .and_then(|gate| gate.take_receipts())
                    {
                        let route = crate::extensions::turn_receipt::route(self.descriptor().id.as_ref(), self.model(cx));
                        let results = audit.finish(self.runner.driver().items(), route);
                        let root = crate::extensions::root();
                        cx.background_spawn(async move { results.save(&root); }).detach();
                    }
                    if self.development_job.is_some() && self.last_error_for_turn().is_none() {
                        self.stop_gate();
                    } else {
                        self.stop_extensions();
                    }
                    if !self.dispatched.is_empty() {
                        self.dispatched.clear();
                        let _ = self.persist_queue(cx);
                    }
                    self.follow_ups_ready = !self.follow_ups_paused && self.has_sendable_follow_up();
                    self.modified = Some(SystemTime::now());
                    self.run_turn_hooks(crate::plugins::Moment::TurnEnd, cx);
                    SessionEvent::Finished
                }
                Signal::ModelConfirmed => {
                    self.note_confirmed_model(cx);
                    if let Some(gate) = self.extension_stage.as_ref().and_then(|s| s.gate.as_ref()) {
                        gate.check_review_route(crate::extensions::turn_receipt::route(self.descriptor().id.as_ref(), self.model(cx)));
                    }
                    continue;
                }
                Signal::Compacted { before, after, auto } => {
                    if let Some(stage)=self.extension_stage.as_mut() {stage.restore_work=stage.execution;}
                    self.compaction_timeout = None;
                    // An automatic compaction is reported mid-turn; the turn's
                    // own end decides when queued messages may go.
                    if !auto {
                        self.follow_ups_ready = !self.follow_ups_paused && self.has_sendable_follow_up();
                    }
                    let tokens = |value: Option<u64>| value.map_or_else(|| "—".into(), crate::pane::format_tokens);
                    let before = tokens(before);
                    let after = tokens(after);
                    let focus = self.compaction_focus.take().map_or_else(String::new, |focus| format!("，重点保留「{focus}」"));
                    let completed = if auto { "已自动压缩上下文" } else { "已压缩上下文" };
                    self.runner.note(Level::Info, format!("{completed} {before} → {after}{focus}"));
                    continue;
                }
                Signal::CompactionFailed(error) => {
                    self.compaction_timeout = None;
                    self.compaction_focus = None;
                    self.follow_ups_ready = !self.follow_ups_paused && self.has_sendable_follow_up();
                    self.runner.note(Level::Warning, format!("压缩没有完成：{error}。上下文没有变化。"));
                    continue;
                }
                Signal::RefreshSessionUsage => {
                    refresh_usage = true;
                    continue;
                }
                Signal::RecoverOpenCodeReply { id, session, sent_at } => {
                    self.recover_open_code_reply(id, session, sent_at, cx);
                    continue;
                }
                Signal::RecoverOpenCodeSubagent { call, child, parent, sent_at } => {
                    self.recover_open_code_subagent(call, child, parent, sent_at, cx);
                    continue;
                }
                Signal::Forked => unreachable!(),
            };
            cx.emit(event);
        }
        if !self.occupies_slot() && (!self.runner.has_process() && !self.follow_ups_paused
            || !self.follow_ups_ready && !self.follow_ups_paused)
            && (!self.follow_ups.is_empty() || !self.dispatched.is_empty())
        {
            self.restore_follow_ups(cx);
        }
        if self.status() == Status::Idle { self.stop_deadline = None; }
        // A queued turn can start without an intervening Idle notification.
        if self.development_job.is_none() && (finished || self.status() == Status::Idle) {
            self.development_user = None;
            for member in std::mem::take(&mut self.development_members) {
                member.update(cx, |s, cx| {
                    s.release_if_idle(cx);
                    let root=s.development_root.take();
                    cx.background_spawn(async move { drop(root); }).detach();
                });
            }
        }
        if !self.runner.has_process() || self.runner.driver().activity() == Activity::Idle {
            self.open_code_recovery = None;
        }
        if !self.runner.has_process() {
            self.open_code_stream = None;
            self.open_code_subagents.clear();
        }
        self.confirm_handoff_delivery();
        self.sync_metadata(cx);
        self.sync_rows(Some(Instant::now()), cx);
        if finished || self.status() == Status::Idle {
            self.pending_delegations.clear();
        }
        if finished {
            if let Some(id) = self.development_job
                && self.development_result.as_ref().is_some_and(|r| r.0 == id) {
                let session = cx.entity().downgrade();
                cx.defer(move |cx| { let _ = session.update(cx, |s, cx| s.wake_development(id, cx)); });
            }
            self.finish_changes(cx);
            self.offer_task_card(cx);
            if self.group.is_none() && self.link.is_none() && self.automation_id().is_none() && !self.archived()
                && self.status() == Status::Idle && !store::is_chat_dir(self.project()) {
                crate::message_blocks::offer(self, cx);
            }
        }
        if refresh_usage { self.refresh_context_usage(cx); }
        if !self.loading && let Some(id) = self.pending_jump.take() { self.jump_to_message(id, cx); }
        self.maybe_handoff(cx);
        if self.reading_state && self.state().synced {
            self.reading_state = false;
        }
        let shown = Some(self.shown());
        if shown != self.shown {
            self.shown = shown;
            cx.emit(SessionEvent::Updated);
        }
        cx.notify();
    }

    fn offer_task_card(&mut self, cx: &mut Context<Self>) {
        use crate::task_sources::{self, Card, Decision};
        let Some(proposal) = self.extension_stage.as_ref().and_then(|stage| stage.take_task_proposal()) else { return; };
        if self.task_card_busy || self.task_card.as_ref().is_some_and(|card| card.decision == Decision::Unknown) || self.group.is_some() || self.link.is_some()
            || self.automation_id().is_some() || self.fork_origin().is_some() || self.status() != Status::Idle {
            return;
        }
        let Some(user) = self.items.iter().rposition(|item| matches!(item.kind, ItemKind::User { .. })) else { return; };
        if self.items[user].sent_at.is_some_and(|sent| proposal.created < sent) { return; }
        let link = proposal.link;
        if self.items[user + 1..].iter().any(|item| matches!(item.kind, ItemKind::Notice { level: Level::Error, .. })) { return; }
        let Some((anchor, answer)) = self.items.iter().enumerate().skip(user + 1).rev().find_map(|(index, item)| {
            match &item.kind {
                ItemKind::Assistant { text, streaming: false } if !text.trim().is_empty() => Some((index, text)),
                _ => None,
            }
        }) else { return; };
        let Some(target) = task_sources::target_for(self.project(), &link) else { return; };
        if !proposal.operation.permitted(&target, &link.task)
            || (target.view.task.is_some() && task_sources::default_operation(self.project(), &link).is_none()) { return; }
        let (resolution, build) = task_sources::defaults(&target);
        let card = Card { anchor, answer_digest: task_sources::answer_digest(answer), link,
            fields:proposal.fields, note: proposal.note, decision: Decision::Ask, operation: proposal.operation, resolution, build, duplicate: String::new(), feedback: String::new() };
        if self.set_task_card(card, cx) {
            self.task_card_editor = None;
            self.task_duplicate_editor = None;
        }
    }

    pub(crate) fn set_task_card(&mut self, card: crate::task_sources::Card, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.conversation_id() else { return false; };
        if crate::task_sources::save_card(id, &card).is_err() {
            cx.emit(SessionEvent::Notify("无法保存任务写回记录".into()));
            return false;
        }
        let anchor = card.anchor;
        let previous = self.task_card.as_ref().map(|card| card.anchor);
        if self.task_card.as_ref().is_none_or(|old|old.anchor!=card.anchor || old.operation!=card.operation || old.link.revision!=card.link.revision || old.link.task.id!=card.link.task.id || old.link.task.kind!=card.link.task.kind || old.fields!=card.fields) {
            self.task_field_editors.clear();
        }
        self.task_card = Some(card);
        if let Some(previous) = previous.filter(|old| *old != anchor) { self.refresh_task_card(previous, cx); }
        self.refresh_task_card(anchor, cx);
        true
    }

    pub(crate) fn manual_task_card(&self, message: u64) -> Option<crate::task_sources::Card> {
        use crate::task_sources::{self, Card, Decision};
        if self.archived() || self.status() != Status::Idle || self.group.is_some() || self.link.is_some()
            || self.automation_id().is_some() || self.task_card_busy || self.task_card.as_ref().is_some_and(|card| card.decision == Decision::Unknown) { return None; }
        let user = self.index_of(message)?;
        let (link, (operation, resolution, build)) = self.items[user].attachments.iter().filter_map(Attachment::task_link)
            .find_map(|link| task_sources::default_operation(self.project(), link).map(|op| (link, op)))?;
        let (anchor, answer) = self.items.iter().enumerate().skip(user + 1).take_while(|(_, item)| !matches!(item.kind, ItemKind::User { .. }))
            .filter_map(|(index, item)| match &item.kind {
                ItemKind::Assistant { text, streaming: false } if !text.trim().is_empty() => Some((index, text)), _ => None,
            }).last()?;
        Some(Card { anchor, answer_digest: task_sources::answer_digest(answer), link: link.clone(),
            note: task_sources::bounded(answer.trim(), 4096).into(), decision: Decision::Ask, operation, fields:Default::default(),
            resolution, build, duplicate: String::new(), feedback: String::new() })
    }

    pub(crate) fn refresh_task_card(&self, anchor: usize, cx: &mut Context<Self>) {
        if anchor < self.items.len() {
            self.scroller.update(cx, |scroller, cx| scroller.remeasure_items(anchor..anchor + 1, cx));
        }
        cx.notify();
    }

    pub(crate) fn toggle_recall(&mut self, user: u64, anchor: usize, cx: &mut Context<Self>) {
        if !self.recall_open.remove(&user) {
            self.recall_open.insert(user);
        }
        self.refresh_task_card(anchor, cx);
    }

    pub(crate) fn has_agent_process(&self) -> bool { self.runner.has_process() }

    pub(crate) fn claude_hook_warnings(&mut self, warnings: Vec<String>, cx: &mut Context<Self>) {
        if self.pending_launch.is_some() || self.scheduled.is_some() {
            self.pending_claude_warnings.extend(warnings);
        } else {
            self.note_claude_warnings(warnings);
            self.sync(cx);
        }
    }

    fn note_claude_warnings(&mut self, warnings: Vec<String>) {
        for warning in warnings {
            self.runner.note(Level::Warning, format!("发送前钩子出错，消息已照常发送 · {warning}"));
        }
    }

    pub(crate) fn hook_conversation(&self, project: PathBuf) -> crate::plugins::Conversation {
        crate::plugins::Conversation {
            root: crate::extensions::root(),
            project,
            agent: self.agent.descriptor().id.to_owned(),
            id: self.record.as_ref().map(|record| record.id.to_string()),
            group: self.group.is_some(),
            linked: self.link.is_some(),
            automation: self.automation_id().is_some(),
            overrides: self.extension_overrides.clone(),
        }
    }

    /// Runs the plugins' `turn.end` or `session.archive` hooks. Jobs they leave
    /// wait in the background; a new prompt cancels the ones of `turn.end`.
    pub(crate) fn run_turn_hooks(&mut self, moment: crate::plugins::Moment, cx: &mut Context<Self>) {
        self.turn_jobs.clear();
        let Some(record) = &self.record else { return; };
        if !crate::plugins::listens(&crate::extensions::root(), moment) { return; }
        let user = self.items.iter().filter_map(|item| match &item.kind {
            ItemKind::User { text } => Some(crate::group::display_text(crate::extensions::knowledge::split_context(text).0).to_owned()),
            _ => None,
        }).collect();
        let turn = crate::plugins::Turn { conversation: self.hook_conversation(record.project.clone()), moment, user };
        for job in crate::plugins::after_turn(turn) {
            let task = cx.spawn(async move |_, cx| {
                if !job.delay.is_zero() { cx.background_executor().timer(job.delay).await; }
                cx.background_spawn(async move { job.run() }).await;
            });
            if moment == crate::plugins::Moment::Archive { task.detach(); } else { self.turn_jobs.push(task); }
        }
    }

    pub(crate) fn last_error_for_turn(&self) -> Option<String> {
        self.runner.driver().items().iter().rev()
            .take_while(|item| !matches!(item.kind, ItemKind::User { .. }))
            .find_map(|item| match &item.kind {
                ItemKind::Notice { text, level: Level::Error } => Some(text.clone()),
                _ => None,
            })
    }

    // A terminal result is consumed either by a status call or by one wake
    // after the parent becomes idle. Never consume the user's pending draft.
    pub(crate) fn wake_development(&mut self, id: uuid::Uuid, cx: &mut Context<Self>) {
        if self.development_job != Some(id) || self.runner.driver().activity() != Activity::Idle { return; }
        let allowed = self.may_continue_development() && self.runner.has_process()
            && self.pending_launch.is_none() && self.scheduled.is_none() && !self.follow_ups_ready
            && self.extension_approval.is_none() && !self.archived()
            && self.development_result.as_ref().is_some_and(|(job, agent, cwd, mode, _)|
                *job == id && *agent == self.agent && *cwd == self.cwd && *mode == self.mode());
        self.development_job = None;
        if allowed {
            let message = UserMessage {
                text: format!("[Dolina 后台任务 {id}] 成员已结束工作。请用 development_status(task_id=\"{id}\") 读取结果，仅继续原任务并遵守最新要求。"),
                follow_up: false, images: vec![], references: vec![],
            };
            if let Err(e) = self.launch_message(message, self.project().to_owned(), cx) {
                self.runner.note(Level::Error, format!("未能接续后台任务 {id}：{e}"));
            }
        }
        self.sync(cx);
    }

    fn stop_extensions(&mut self) {
        self.development_job = None;
        self.development_user = None;
        self.stop_gate();
    }

    fn stop_gate(&mut self) {
        if let Some(gate) = self.extension_stage.as_ref().and_then(|stage| stage.gate.as_ref()) { gate.stop(); }
        crate::extensions::computer::badge(self.badge_owner, None);
        self.extension_dialog = None;
        self.set_extension_approval(None);
    }

    fn set_extension_approval(&mut self, prompt: Option<crate::extensions::approval::Prompt>) {
        let same = prompt.as_ref().map(|prompt| prompt.id) == self.extension_approval.as_ref().map(|prompt| prompt.id);
        if !same { self.extension_since = prompt.is_some().then(Instant::now); }
        self.extension_approval = prompt;
    }

    fn watch_extensions(&mut self, cx: &mut Context<Self>) {
        self.extension_poll = None;
        self.extension_dialog = None;
        self.set_extension_approval(None);
        if self.extension_stage.as_ref().is_none_or(|stage| stage.gate.is_none()) { return; }
        let badge_owner = self.badge_owner;
        self.extension_poll = Some(cx.spawn(async move |owner, cx| {
            let _badge = crate::extensions::computer::BadgeGuard(badge_owner);
            loop {
                cx.background_executor().timer(Duration::from_millis(125)).await;
                if !owner.update(cx, |state, cx| {
                    let Some(gate) = state.extension_stage.as_ref().and_then(|stage| stage.gate.as_ref()) else { return false; };
                    let dialog = gate.dialog();
                    let prompt = gate.pending();
                    let events = gate.take_events();
                    let operating = gate.operating();
                    crate::extensions::computer::badge(badge_owner, gate.operating_window());
                    let reused = prompt.as_ref().is_some_and(|p| state.present_tests(p, cx));
                    let prompt = prompt.filter(|_| !reused);
                    let tracked = state.track_mcp(prompt.as_ref().filter(|p| p.member_tests.is_none()), events) || reused;
                    if state.extension_dialog != dialog || state.extension_approval != prompt || tracked || state.computer_app != operating {
                        state.extension_dialog = dialog;
                        state.set_extension_approval(prompt);
                        state.computer_app = operating;
                        cx.notify();
                        cx.emit(SessionEvent::Updated);
                    }
                    true
                }).unwrap_or(false) { break; }
            }
        }));
    }

    pub(crate) fn extension_prompt(&self) -> Option<&crate::extensions::approval::Prompt> {
        self.extension_approval.as_ref()
    }

    /// How Dolina handled the MCP write behind this tool call, if it did.
    pub(crate) fn mcp_call(&self, call_id: &str) -> Option<&McpCall> {
        self.mcp_calls.get(call_id)
    }

    /// Whether the agent already asked the user about the tool call behind this request.
    pub(crate) fn mcp_prompt_asked_by_agent(&self, prompt: u64) -> bool {
        let Some((call_id, _)) = self.mcp_calls.iter().find(|(_, call)| call.state == McpState::Waiting(prompt)) else { return false };
        self.items.iter().any(|item| matches!(&item.kind, ItemKind::Tool(tool) if tool.call_id == *call_id && tool.approval.is_some()))
    }

    /// The tool call an MCP request belongs to: the newest untracked one in this turn that names the tool.
    /// A request still waiting needs a live call; a decided one may already have finished.
    fn mcp_candidate(&self, tool: &str, settled: bool) -> Option<String> {
        let normalize = |text: &str| -> String {
            text.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect()
        };
        let needle = normalize(tool);
        self.items.iter().rev()
            .take_while(|item| !matches!(item.kind, ItemKind::User { .. }))
            .find_map(|item| match &item.kind {
                ItemKind::Tool(call) if (settled || matches!(call.status, ToolStatus::Pending | ToolStatus::Running))
                    && !self.mcp_calls.contains_key(&call.call_id)
                    && (normalize(&call.name).ends_with(&needle) || call.input.get("tool").and_then(serde_json::Value::as_str) == Some(tool)) =>
                    Some(call.call_id.clone()),
                _ => None,
            })
    }

    fn track_mcp(&mut self, prompt: Option<&crate::extensions::approval::Prompt>, events: Vec<crate::extensions::approval::Event>) -> bool {
        let mut changed = false;
        if let Some(prompt) = prompt
            && !self.mcp_calls.values().any(|call| call.state == McpState::Waiting(prompt.id))
            && let Some(call_id) = self.mcp_candidate(&prompt.tool, false)
        {
            self.mcp_calls.insert(call_id, McpCall {
                source: prompt.source.clone(), server: prompt.server.clone(), tool: prompt.tool.clone(),
                project: prompt.project_rule.clone(), app: prompt.app.as_ref().map(|app| app.name.clone()),
                state: McpState::Waiting(prompt.id),
            });
            changed = true;
        }
        let mut queue = std::mem::take(&mut self.mcp_unmatched);
        queue.extend(events.into_iter().map(|event| (event, MCP_MATCH_POLLS)));
        for (event, polls) in queue {
            let waiting = self.mcp_calls.iter()
                .find(|(_, call)| matches!(call.state, McpState::Waiting(_)) && call.server == event.server && call.tool == event.tool)
                .map(|(id, _)| id.clone());
            let Some(call_id) = waiting.or_else(|| self.mcp_candidate(&event.tool, true)) else {
                if polls > 1 { self.mcp_unmatched.push((event, polls - 1)); }
                continue;
            };
            self.mcp_calls.insert(call_id, McpCall {
                source: event.source, server: event.server, tool: event.tool, project: event.project, app: event.app, state: McpState::Decided(event.outcome),
            });
            changed = true;
        }
        let live = prompt.map(|prompt| prompt.id);
        let before = self.mcp_calls.len();
        self.mcp_calls.retain(|_, call| !matches!(call.state, McpState::Waiting(id) if Some(id) != live));
        changed || before != self.mcp_calls.len()
    }

    /// The app the agent is operating on this Mac in the current turn.
    pub(crate) fn computer_app(&self) -> Option<&str> {
        self.computer_app.as_deref()
    }

    /// 「停止控制」: the agent loses every app at once until the next message.
    pub(crate) fn stop_computer(&mut self, cx: &mut Context<Self>) {
        let Some(gate) = self.extension_stage.as_ref().and_then(|stage| stage.gate.as_ref()) else { return; };
        gate.stop_computer();
        crate::extensions::computer::badge(self.badge_owner, None);
        self.computer_app = None;
        let prompt = gate.pending();
        self.set_extension_approval(prompt);
        cx.notify();
        cx.emit(SessionEvent::Updated);
    }

    pub(crate) fn decide_extension(&mut self, id: u64, allow: bool, cx: &mut Context<Self>) {
        let Some(gate) = self.extension_stage.as_ref().and_then(|stage| stage.gate.as_ref()) else { return; };
        if gate.decide(id, allow) {
            let prompt = gate.pending();
            if self.extension_prompt().is_some_and(|p| p.id == id && p.member_tests.is_some()) {
                self.test_receipt(id, Some(allow), cx);
            }
            self.set_extension_approval(prompt);
            cx.notify();
            cx.emit(SessionEvent::Updated);
        }
    }

    pub(crate) fn remember_session_extension(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(gate) = self.extension_stage.as_ref().and_then(|stage| stage.gate.as_ref()) else { return; };
        if gate.remember_session(id) {
            let prompt = gate.pending();
            self.set_extension_approval(prompt);
            cx.notify();
            cx.emit(SessionEvent::Updated);
        }
    }

    pub(crate) fn remember_extension(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(gate) = self.extension_stage.as_ref().and_then(|stage| stage.gate.as_ref()) else { return; };
        if gate.remember(id) {
            let prompt = gate.pending();
            self.set_extension_approval(prompt);
            cx.notify();
            cx.emit(SessionEvent::Updated);
        }
    }

    pub(crate) fn model_picker_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.model_picker_active = active;
        self.schedule_model_feedback(cx);
    }

    fn note_confirmed_model(&mut self, cx: &mut Context<Self>) {
        let confirmed = (self.model(cx), self.effort(cx));
        if let Some(feedback) = &mut self.model_feedback {
            feedback.confirmed = Some(confirmed);
            self.schedule_model_feedback(cx);
        }
    }

    fn schedule_model_feedback(&mut self, cx: &mut Context<Self>) {
        self.model_feedback_task = None;
        if self.model_picker_active || self.model_feedback.as_ref().is_none_or(|batch| batch.confirmed.is_none()) { return; }
        self.model_feedback_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(650)).await;
            this.update(cx, |this, cx| {
                if let Some(batch) = this.model_feedback.take()
                    && let Some(text) = batch.confirmed.as_ref().and_then(|after| model_change_text(&batch.before, after))
                {
                    this.runner.note(Level::Info, text);
                    this.sync(cx);
                }
            }).ok();
        }));
    }

    fn sync_metadata(&mut self, cx: &mut Context<Self>) {
        if self.persistence != agent_core::SessionPersistence::Ephemeral
            && (self.state().session_ref.is_some() || self.state().provider_session_id.is_some()) && self.state().native_confirmed
            && self.recovery_error.is_none() && (self.has_history() || self.awaiting_fork)
        {
            let path = self.state().session_ref.as_ref().map(|file| {
                let path = self.cwd.join(file);
                path.canonicalize().unwrap_or(path)
            });
            let incoming = match (self.state().provider_session_id.clone(), path) {
                (Some(id), path) => NativeResume::Provider {
                    path: path.or_else(|| self.resume.as_ref().filter(|old| matches!(old,
                        NativeResume::Provider { id: old_id, .. } if old_id == &id))
                        .and_then(NativeResume::path).map(Path::to_path_buf)),
                    id,
                },
                (None, Some(path)) if self.resume.as_ref().is_some_and(|old| old.path() == Some(&path)) => {
                    self.resume.clone().unwrap()
                }
                (None, Some(path)) => NativeResume::File { path },
                (None, None) => unreachable!("native session must include an ID or path"),
            };
            let switched = self.resume.as_ref().is_some_and(|old| !old.same_session(&incoming));
            if self.awaiting_fork && switched {
                if self.agent.adapter().resume_argument(&incoming).is_err() { return; }
                let at = SystemTime::now();
                let source = self.summary();
                let mut fork = ConversationMeta::new(self.title().to_string(), self.project().to_path_buf(),
                    self.cwd.clone(), self.descriptor().id.into(), store::unix_ms(at));
                fork.resume = Some(incoming.clone());
                fork.opencode_runtime = self.record.as_ref().is_some_and(|r| r.opencode_runtime);
                fork.fork_origin = Some(agent_core::ForkOrigin {
                    source: source.as_ref().and_then(store::SessionSummary::id),
                    title: source.as_ref().map_or_else(|| self.title().to_string(), |summary| summary.title.clone()),
                    inherited_turns: self.turns(),
                    from_message: false,
                });
                match store::conversation_store().create(&fork) {
                    Ok(()) => {
                        if let Err(error) = crate::extensions::base_prompt::inherit(&crate::extensions::root(), &fork) {
                            cx.emit(SessionEvent::Notify(format!("未能继承指令快照：{error}").into()));
                        }
                        self.record = Some(fork);
                        #[cfg(target_os = "macos")]
                        { self.isolated = None; }
                        if let Err(error) = self.save_extension_overrides() {
                            cx.emit(SessionEvent::Notify(error.into()));
                        }
                        self.resume = Some(incoming);
                        self.native_observed = true;
                        self.modified = Some(at);
                        self.awaiting_fork = false;
                        self.wrote_conversation = false;
                        if let Some(dir) = stage_dir() { self.runner.use_log_directory(dir); }
                        if let Some(source) = source {
                            cx.emit(SessionEvent::Cloned { source });
                        }
                    }
                    Err(error) => {
                        self.awaiting_fork = false;
                        self.recovery_error = Some(format!("无法登记会话副本：{error}"));
                        self.runner.note(Level::Error, self.recovery_error.clone().unwrap());
                    }
                }
                cx.emit(SessionEvent::Updated);
                return;
            }
            if switched {
                let error = "智能体没有恢复索引所指的原会话".to_string();
                self.recovery_error = Some(error.clone());
                self.runner.note(Level::Error, error);
                return;
            }
            if !self.awaiting_fork {
                if !self.native_observed {
                    self.native_observed = self.agent.adapter().resume_argument(&incoming).is_ok();
                }
                self.resume = Some(incoming);
            }
        }
        if !self.wrote_conversation || self.awaiting_fork || self.recovery_error.is_some() {
            return;
        }
        let Some(old) = &self.record else { return };
        let mut updated = old.clone();
        updated.resume.clone_from(&self.resume);
        if updated.awaiting_first_prompt && self.open_code_stream.as_ref().is_some_and(agent_acp::OpenCodeStream::runtime_enabled) {
            updated.opencode_runtime = true;
        }
        if updated.resume.is_some() { updated.awaiting_first_prompt = false; }
        updated.title = self.title().to_string();
        if let Some(modified) = self.modified {
            updated.updated_at = updated.updated_at.max(store::unix_ms(modified));
        }
        if updated != *old {
            match store::conversation_store().update(&updated) {
                Ok(()) => {
                    self.record = Some(updated);
                    cx.emit(SessionEvent::Updated);
                }
                Err(error) => log::warn!("could not update conversation {}: {error}", old.id),
            }
        }
    }

    fn shown(&self) -> Shown {
        let state = self.state();
        let activity = self.runner.driver().activity();
        Shown {
            title: state.title.clone(),
            file: state.session_ref.clone(),
            activity,
            pending: (activity == Activity::Waiting).then(|| self.pending()).flatten().map(|pending| match pending {
                Pending::Approval { item_id, .. } | Pending::Dialog { item_id, .. } => item_id,
            }),
            running: state.running,
            has_process: self.runner.has_process(),
            model: state.model.as_ref().map(|model| format!("{}/{}", model.provider, model.id)),
            reading: self.reading_state,
        }
    }

    /// `born` is when new rows appeared, or None for history.
    fn sync_rows(&mut self, born: Option<Instant>, cx: &mut Context<Self>) {
        let first_added = self.items.len();
        for change in self.runner.driver_mut().take_changes() {
            match change {
                ItemChange::Added(id) => self.add_row(id, born, cx),
                ItemChange::Updated(id) => self.update_row(id, born.is_some(), cx),
            }
        }
        // Splice already measures the whole new suffix. During history
        // replay only its boundary with existing rows needs remeasurement.
        if first_added > 0 && self.items.len() > first_added {
            self.mark_step_group(first_added - 1);
            self.mark_step_group(first_added);
        }
        if !self.is_running() {
            self.archive_plan(born);
        }
        let note_row = self.fork_origin().and_then(|origin| {
            if origin.inherited_turns == 0 {
                return (!self.items.is_empty()).then_some(0);
            }
            self.items.iter().enumerate().filter(|(_, item)| matches!(item.kind, ItemKind::User { .. }))
                .nth(origin.inherited_turns).map_or(self.items.len(), |(index, _)| index).checked_sub(1)
        });
        if note_row != self.fork_note_row {
            self.changed_rows.extend(self.fork_note_row);
            self.changed_rows.extend(note_row);
            self.fork_note_row = note_row;
        }
        self.mark_turn_rows();
        self.finish_frame(cx);
        self.bind_delegates(cx);
    }

    fn archive_plan(&mut self, born: Option<Instant>) {
        if let Some(id) = self.pending_plan.take()
            && let Some(chat) = self.runner.driver().item(id)
            && let ItemKind::Todos(mut todos) = chat.kind.clone()
            && !todos.is_empty()
        {
            for todo in &mut todos {
                if todo.status == TodoStatus::InProgress { todo.status = TodoStatus::Pending; }
            }
            self.append_row(Item { id, sent_at: None, kind: ItemKind::Todos(todos), attachments: Vec::new(), markdown: None, expanded: false,
                fresh_lines: None, watch: None, deadline: None, approval_since: None, born, toggled: None, images_panel: None });
        }
        if let Some(plan) = &mut self.plan && plan.leaving.is_none() {
            plan.leaving = born;
        }
    }

    fn append_row(&mut self, item: Item) {
        self.rows.insert(item.id, self.items.len());
        if matches!(item.kind, ItemKind::Tool(_) | ItemKind::User { .. }) {
            self.card_cache.get_mut().clear();
        }
        self.items.push(item);
        self.appended_rows += 1;
    }

    fn sync_plan(&mut self, id: u64, todos: Vec<Todo>, born: Option<Instant>) {
        self.pending_plan = Some(id);
        let Some(now) = born else { return; };
        if todos.is_empty() {
            self.plan = None;
            return;
        }
        if let Some(plan) = &mut self.plan && plan.id == id {
            if plan.todos != todos {
                plan.previous_count = plan.todos.iter().filter(|todo| todo.status == TodoStatus::Done).count();
                plan.changed_rows = todos.iter().enumerate().filter_map(|(index, todo)| {
                    (plan.todos.get(index) != Some(todo)).then_some(index)
                }).collect();
                plan.todos = todos;
                plan.changed = Some(now);
            }
        } else {
            self.plan = Some(PlanBar { id, todos, opened: false, shown: now, leaving: None, toggled: None,
                previous_count: 0, changed: Some(now), changed_rows: Vec::new() });
        }
    }

    fn add_row(&mut self, id: u64, born: Option<Instant>, cx: &mut Context<Self>) {
        let Some((mut kind, sent_at)) = self.runner.driver().item(id).map(|item| (item.kind.clone(), item.sent_at)) else {
            return;
        };
        if let ItemKind::Todos(todos) = kind {
            self.sync_plan(id, todos, born);
            return;
        }
        if matches!(kind, ItemKind::User { .. }) {
            self.archive_plan(born);
        }
        // The message shown while the agent started becomes this row without entering again.
        let born = if matches!(kind, ItemKind::User { .. }) && self.launch_row && self.pending_launch.is_none() {
            self.launch_since.or(born)
        } else { born };
        let markdown = match &kind {
            ItemKind::Assistant { text, .. } => {
                let state = markdown(cx);
                // Live replies light up as they stream in. History shows at once.
                state.update(cx, |state, cx| if born.is_some() { state.push_str(text, cx) } else { state.set_text(text, cx) });
                // Markdown parses in the background, so its row height changes later.
                let subscription = cx.observe(&state, move |this, _, cx| {
                    if let Some(index) = this.index_of(id) {
                        this.scroller.update(cx, |scroller, cx| scroller.remeasure_items(index..index + 1, cx));
                    }
                });
                self._subscriptions.push(subscription);
                Some(state)
            }
            _ => None,
        };
        let deadline = match &kind {
            ItemKind::Question(question) => question.timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms)),
            _ => None,
        };
        let is_tool = matches!(kind, ItemKind::Tool(_));
        if born.is_some() && active_native_member(&kind) {
            self.member_started();
        }
        let approval_since = is_awaiting_approval(&kind).then(Instant::now);
        let attachments = extract_attachments(&mut kind);
        self.append_row(Item { id, sent_at, kind, attachments, markdown, expanded: false, fresh_lines: None, watch: None, deadline, approval_since, born, toggled: None, images_panel: None });
        if is_tool {
            self.sync_command(self.items.len() - 1, born.is_some(), true, cx);
        }
    }

    fn update_row(&mut self, id: u64, live: bool, cx: &mut Context<Self>) {
        if self.pending_plan == Some(id) && let Some(chat) = self.runner.driver().item(id)
            && let ItemKind::Todos(todos) = &chat.kind
        {
            self.sync_plan(id, todos.clone(), self.plan.as_ref().map(|_| Instant::now()));
            return;
        }
        let (Some(index), Some(chat)) = (self.index_of(id), self.runner.driver().item(id)) else {
            return;
        };
        if live && active_native_member(&chat.kind) && !active_native_member(&self.items[index].kind) {
            self.member_started();
        }
        // A later delta can identify the child without changing the tool name.
        if matches!((&self.items[index].kind, &chat.kind), (ItemKind::Tool(a), ItemKind::Tool(b))
            if a.name != b.name || native_member_name(a).is_some() != native_member_name(b).is_some()) {
            self.changed_rows.insert(self.drawn_row(index));
        }
        let item = &mut self.items[index];
        let output_changed = matches!((&item.kind, &chat.kind), (ItemKind::Tool(a), ItemKind::Tool(b)) if a.output != b.output);
        match (&item.kind, &chat.kind) {
            (_, ItemKind::Assistant { text, .. }) => {
                if let Some(state) = &item.markdown {
                    // An extension of the shown text streams in; anything else replaces it.
                    state.update(cx, |state, cx| state.set_text(text, cx));
                }
            }
            (ItemKind::Tool(old), ItemKind::Tool(new)) if matches!(new.status, ToolStatus::Pending | ToolStatus::Running) => {
                let added = new.output.strip_prefix(old.output.as_str()).map_or(0, |delta| delta.matches('\n').count());
                if added > 0 {
                    item.fresh_lines = Some((added, Instant::now()));
                }
            }
            _ => {}
        }
        if is_awaiting_approval(&chat.kind) {
            item.approval_since.get_or_insert_with(Instant::now);
        } else {
            item.approval_since = None;
        }
        if matches!(item.kind, ItemKind::Tool(_) | ItemKind::User { .. })
            || matches!(chat.kind, ItemKind::Tool(_) | ItemKind::User { .. })
        {
            self.card_cache.get_mut().clear();
        }
        item.kind = chat.kind.clone();
        if matches!(item.kind, ItemKind::User { .. }) {
            item.attachments = extract_attachments(&mut item.kind);
        }
        self.changed_rows.insert(index);
        if matches!(item.kind, ItemKind::Tool(_)) {
            self.sync_command(index, live, output_changed, cx);
        }
        self.mark_step_group(index);
    }

    /// Tell the virtual list what changed.
    fn finish_frame(&mut self, cx: &mut Context<Self>) {
        let appended = std::mem::take(&mut self.appended_rows);
        let first_new_row = self.items.len() - appended;
        let changed: Vec<usize> =
            std::mem::take(&mut self.changed_rows).into_iter().filter(|&row| row < first_new_row).collect();
        let progress = self.group.is_none() && self.state().compacting;
        let old_progress = std::mem::replace(&mut self.context_progress, progress);
        let launching = self.group.is_none() && self.pending_launch.is_some();
        let old_launch = std::mem::replace(&mut self.launch_row, launching);
        if launching && !old_launch { self.launch_since = Some(Instant::now()); }
        if !launching { self.launch_since = None; }
        let old_gate = usize::from(self.gate);
        self.scroller.update(cx, |scroller, cx| {
            if appended > 0 || progress != old_progress || launching != old_launch {
                // Replace the trailing slots in one edit: gate, progress, then the starting message.
                // When the only new row is the result, its index stays the same.
                scroller.splice(
                    first_new_row..first_new_row + old_gate + usize::from(old_progress) + usize::from(old_launch),
                    appended + old_gate + usize::from(progress) + usize::from(launching),
                    cx,
                );
                if progress && !old_progress || launching && !old_launch { scroller.scroll_to_end(cx); }
            }
            if let (Some(&first), Some(&last)) = (changed.first(), changed.last()) {
                scroller.remeasure_items(first..last + 1, cx);
            }
            if self.gate {
                let end = first_new_row + appended;
                scroller.remeasure_items(end..end + 1, cx);
            }
        });
    }

    fn row(&self, item_id: u64) -> Option<&Item> {
        self.index_of(item_id).map(|index| &self.items[index])
    }

    pub fn index_of(&self, item_id: u64) -> Option<usize> {
        self.rows.get(&item_id).copied()
    }
}

fn is_shell_command(tool: &Tool) -> bool {
    tool.name == "bash" || tool.kind == Some(agent_core::ToolKind::Execute)
}

pub(crate) fn native_member_name(tool: &Tool) -> Option<&str> {
    tool.input["dolina_subagent"]["name"].as_str()
        .or_else(|| matches!(tool.name.as_str(), "Agent" | "Task")
            .then(|| tool.input["subagent_type"].as_str()).flatten())
}

fn active_native_member(kind: &ItemKind) -> bool {
    matches!(kind, ItemKind::Tool(tool)
        if matches!(tool.status, ToolStatus::Running | ToolStatus::Done)
            && native_member_name(tool).is_some())
}

#[test]
fn native_member_requires_a_recognized_call_and_an_actual_start() {
    let member = |name: &str, status| ItemKind::Tool(Tool {
        call_id: "task".into(), name: name.into(), status, input: serde_json::json!({"subagent_type":"check"}),
        output: String::new(), duration_ms: None, kind: None, locations: vec![], diffs: vec![],
        approval_request: None, approval_prompt: None, approval: None,
    });
    for name in ["Task", "Agent"] {
        assert!(active_native_member(&member(name, ToolStatus::Running)));
        assert!(active_native_member(&member(name, ToolStatus::Done)));
        for status in [ToolStatus::Pending, ToolStatus::AwaitingApproval, ToolStatus::Denied, ToolStatus::Failed] {
            assert!(!active_native_member(&member(name, status)));
        }
    }
    assert!(!active_native_member(&member("read", ToolStatus::Running)));
}

fn is_awaiting_approval(kind: &ItemKind) -> bool {
    matches!(kind, ItemKind::Tool(tool) if tool.status == ToolStatus::AwaitingApproval)
}

fn markdown(cx: &mut Context<Session>) -> Entity<TextViewState> {
    // Streamed replies light up character by character. Text set in one go shows at once.
    let motion = TextViewMotion::default()
        .with_stream_fade(Duration::from_millis(260))
        .with_stream_fade_stagger(Duration::from_millis(12));
    cx.new(|cx| TextViewState::markdown("", cx).motion(motion))
}
