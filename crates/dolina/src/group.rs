//! Group chats: one message goes to several members, each an Agent with its own
//! model. Members only read and cannot see each other; they may answer once more
//! after reading the others. The host only writes a structured summary. Acting on
//! a summary always happens in a separate single chat.
//!
//! Every member runs as a hidden `Session` in read-only mode, so its native
//! session continues across rounds and private messages. The room keeps the
//! rounds, summaries and private messages in `group.json` beside its record.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Instant;

use agent_core::{ApprovalChoice, ConversationId, Effort, ItemKind, ModelInfo, PermissionMode, QuestionAnswer};
use gpui_kit::component::text::TextViewState;
use gpui_kit::{App, AppContext as _, Context, Entity, Pixels, ScrollHandle, Subscription, px};
use serde::{Deserialize, Serialize};

use crate::agents::AgentKind;
use crate::host::AgentHost;
use crate::session::{Pending, Session, SessionEvent, Status, Submission};
use crate::store;

pub const GROUP_MAX: usize = 6; // five respondents and one host
pub const GROUP_MIN: usize = 3;
const FORMAT: u32 = 1;
const CONTEXT_OPEN: &str = "<dolina-group-context>\n";
const CONTEXT_CLOSE: &str = "\n</dolina-group-context>\n\n";

/// The group chat's record ahead of the first message of a single chat continued from it.
pub fn with_context(carry: &str, text: &str) -> String {
    format!("{CONTEXT_OPEN}{carry}{CONTEXT_CLOSE}{text}")
}

/// What the user typed, without the group chat's record sent ahead of it.
pub fn display_text(text: &str) -> &str {
    text.strip_prefix(CONTEXT_OPEN).and_then(|rest| rest.split_once(CONTEXT_CLOSE)).map_or(text, |(_, typed)| typed)
}

/// A title taken from the record a group chat or delegation sends ahead,
/// rather than from what the user typed. Titles keep only the first line, so
/// the closing marker is usually gone by the time one is read.
pub fn is_context_title(title: &str) -> bool {
    title.trim_start().starts_with(CONTEXT_OPEN.trim_end())
}

/// Members never change anything. Agents without a read-only mode plan instead,
/// and any approval they still ask for is declined on the user's behalf.
pub fn member_mode(agent: AgentKind) -> PermissionMode {
    let descriptor = agent.descriptor();
    descriptor.read_only_mode
        .or_else(|| descriptor.mode(PermissionMode::Plan).map(|entry| entry.mode))
        .unwrap_or(descriptor.default_mode)
}

// ---------------------------------------------------------------------------
// What is saved
// ---------------------------------------------------------------------------

/// A member: an Agent and the model it runs. The same Agent may join twice with different models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Who {
    pub agent: String,
    pub provider: String,
    pub model: String,
    /// The model's display name when the member joined.
    pub name: String,
    #[serde(default)]
    pub source: String,
}

impl Who {
    pub fn of(agent: AgentKind, model: Option<&ModelInfo>) -> Self {
        Who {
            agent: agent.descriptor().id.to_owned(),
            provider: model.map(|model| model.provider.clone()).unwrap_or_default(),
            model: model.map(|model| model.id.clone()).unwrap_or_default(),
            name: model.map_or_else(|| "默认模型".to_owned(), crate::pane::model_display_name),
            source: model.map(crate::pane::model_source).unwrap_or_default(),
        }
    }

    pub fn kind(&self) -> Option<AgentKind> {
        AgentKind::from_id(&self.agent)
    }

    pub fn key(&self) -> String {
        format!("{}|{}|{}", self.agent, self.provider, self.model)
    }

    pub fn agent_name(&self) -> &'static str {
        self.kind().map_or("Agent", |kind| kind.setup().name)
    }

    pub fn label(&self) -> String {
        format!("{} · {}", self.agent_name(), self.name)
    }

    /// The model name without its source or vendor prefix, for tabs and chips.
    pub fn short(&self) -> String {
        let name = self.name.split('（').next().unwrap_or(&self.name);
        name.strip_prefix("Claude ").or_else(|| name.strip_prefix("Gemini ")).unwrap_or(name).trim().to_owned()
    }

    /// One Agent with the same model only joins once.
    pub fn same_seat(&self, other: &Who) -> bool {
        self.agent == other.agent && (self.model == other.model && self.provider == other.provider || self.name == other.name)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Seat {
    pub who: Who,
    #[serde(default)]
    pub effort: Option<Effort>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Queued,
    Running,
    Done,
    Failed,
    Skipped,
    Stopped,
}

impl State {
    pub fn settled(self) -> bool { !matches!(self, State::Queued | State::Running) }
    pub fn busy(self) -> bool { !self.settled() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stance {
    Add,
    Shift,
    Hold,
}

impl Stance {
    pub fn label(self) -> &'static str {
        match self { Stance::Add => "补充", Stance::Shift => "改变看法", Stance::Hold => "坚持" }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Answer {
    pub id: u64,
    pub who: Who,
    pub state: State,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(default)]
    pub took_ms: Option<u64>,
    #[serde(default)]
    pub tokens: Option<u64>,
    #[serde(default)]
    pub stance: Option<Stance>,
    #[serde(skip)]
    pub phase: String,
}

impl Answer {
    fn queued(id: u64, who: Who, phase: &str) -> Self {
        Answer { id, who, state: State::Queued, text: String::new(), error: String::new(), took_ms: None, tokens: None, stance: None, phase: phase.into() }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Split {
    pub point: String,
    pub sides: Vec<(Vec<usize>, String)>,
    pub call: String,
}

/// Fields saved by older versions. New summaries keep the actual reply instead.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryData {
    pub conclusion: String,
    pub agree: Vec<(String, Vec<usize>)>,
    pub split: Vec<Split>,
    pub steps: Vec<String>,
    pub ask: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteIcon {
    Refresh,
    Play,
    Users,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Entry {
    User { id: u64, text: String, count: usize },
    Round { id: u64, n: usize, debate: bool, answers: Vec<Answer> },
    Summary {
        id: u64,
        v: usize,
        basis: String,
        count: usize,
        host: Who,
        people: Vec<Who>,
        #[serde(default)]
        missing: Vec<usize>,
        state: State,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        markdown: String,
        #[serde(rename = "data", default, skip_serializing_if = "Option::is_none")]
        legacy: Option<SummaryData>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        error: String,
    },
    Note { id: u64, icon: NoteIcon, text: String },
}

impl Entry {
    pub fn id(&self) -> u64 {
        match self {
            Entry::User { id, .. } | Entry::Round { id, .. } | Entry::Summary { id, .. } | Entry::Note { id, .. } => *id,
        }
    }

    /// The host's reply, or a text presentation of every saved legacy field.
    pub fn summary_markdown(&self) -> Option<Cow<'_, str>> {
        let Self::Summary { markdown, legacy, people, .. } = self else { return None };
        Some(match legacy {
            Some(data) if markdown.is_empty() => Cow::Owned(legacy_summary_markdown(data, people)),
            _ => Cow::Borrowed(markdown),
        })
    }
}

/// A private line with one member. Replies only enter a summary when the user asks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dm {
    pub id: u64,
    pub key: String,
    pub mine: bool,
    pub text: String,
    pub state: State,
    /// How many thread entries existed when it was sent, to order it in the member's feed.
    pub at: usize,
    #[serde(default)]
    pub merged: bool,
    #[serde(default)]
    pub took_ms: Option<u64>,
    #[serde(default)]
    pub tokens: Option<u64>,
    #[serde(skip)]
    pub phase: String,
    #[serde(skip)]
    pub unseen: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Saved {
    version: u32,
    pub seats: Vec<Seat>,
    pub host: usize,
    #[serde(default)]
    pub debate: bool,
    #[serde(default)]
    pub entries: Vec<Entry>,
    #[serde(default)]
    pub dms: Vec<Dm>,
    /// Each member's own conversation, by member key; the host's summaries use `scribe|` keys.
    #[serde(default)]
    pub conversations: BTreeMap<String, ConversationId>,
    #[serde(default)]
    next_id: u64,
}

pub fn load(path: &Path) -> std::io::Result<Saved> {
    let saved: Saved = serde_json::from_slice(&std::fs::read(path)?)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if saved.version != FORMAT {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("unsupported group format {}", saved.version)));
    }
    Ok(saved)
}

fn save(path: &Path, saved: &Saved) -> std::io::Result<()> {
    use std::io::Write as _;
    let directory = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(directory)?;
    let mut temp = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer_pretty(&mut temp, saved)?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Running state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Answer { entry: u64, index: usize },
    Dm { id: u64 },
    Summary { entry: u64 },
}

struct Job {
    target: Target,
    prompt: String,
}

struct Active {
    target: Target,
    users_before: usize,
    started: Instant,
    seen_busy: bool,
}

/// One hidden session: a member, or the host writing summaries.
struct Runner {
    key: String,
    session: Entity<Session>,
    queue: VecDeque<Job>,
    active: Option<Active>,
    notice: Option<String>,
    _subscriptions: [Subscription; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Answering { round: u64 },
    Summarizing { entry: u64 },
}

struct Run {
    stage: Stage,
    then_debate: bool,
    summarize: bool,
    rounds: Vec<u64>,
}

/// Runtime-only reading state, kept by answer ID rather than by virtual row or column.
#[derive(Clone, Default)]
pub(crate) struct AnswerScroll {
    pub handle: ScrollHandle,
    pub streaming: std::rc::Rc<Cell<bool>>,
    pub last_extent: std::rc::Rc<Cell<Pixels>>,
}

impl AnswerScroll {
    pub fn at_end(&self) -> bool { self.handle.max_offset().y + self.handle.offset().y <= px(8.) }
    pub fn paused(&self) -> bool { self.streaming.get() && !self.at_end() }
}

pub struct Group {
    pub seats: Vec<Seat>,
    pub host: usize,
    pub debate: bool,
    pub entries: Vec<Entry>,
    pub dms: Vec<Dm>,
    conversations: BTreeMap<String, ConversationId>,
    next_id: u64,
    runners: Vec<Runner>,
    run: Option<Run>,
    pub(crate) extension_snapshot: crate::extensions::Overrides,
    queued: VecDeque<String>,
    /// The member open beside the thread, by key.
    pub side: Option<String>,
    pub side_opened: Option<Instant>,
    pub side_closed: Option<Instant>,
    pub side_swapped: Option<Instant>,
    /// The round answer to bring into view when the side panel opens.
    pub side_focus: Option<(u64, Instant)>,
    pub drafts: HashMap<String, String>,
    pub board_flash: Option<Instant>,
    pub seat_entered: Option<(usize, Instant)>,
    pub mode_switched: Option<Instant>,
    pub born: HashMap<u64, Instant>,
    /// Superseded summaries the user expanded again.
    pub open_old: HashSet<u64>,
    views: HashMap<u64, (Entity<TextViewState>, String)>,
    answer_views: HashMap<u64, (Entity<TextViewState>, String)>,
    answer_scrolls: RefCell<HashMap<u64, AnswerScroll>>,
    dirty: bool,
}

impl Group {
    pub fn empty() -> Self {
        Group {
            seats: Vec::new(), host: 0, debate: false, entries: Vec::new(), dms: Vec::new(), conversations: BTreeMap::new(),
            next_id: 1, runners: Vec::new(), run: None, extension_snapshot: Default::default(), queued: VecDeque::new(), side: None, side_opened: None, side_closed: None,
            side_swapped: None, side_focus: None, drafts: HashMap::new(), board_flash: None, seat_entered: None, mode_switched: None,
            born: HashMap::new(), open_old: HashSet::new(), views: HashMap::new(),
            answer_views: HashMap::new(), answer_scrolls: RefCell::new(HashMap::new()), dirty: false,
        }
    }

    /// A saved room. Work cut off by quitting shows as stopped.
    pub fn restore(saved: Saved) -> Self {
        let mut group = Group::empty();
        group.seats = saved.seats;
        group.host = saved.host.min(group.seats.len().saturating_sub(1));
        group.debate = saved.debate;
        group.dms = saved.dms;
        group.conversations = saved.conversations;
        group.entries = saved.entries.into_iter().filter(|entry| !matches!(entry, Entry::Summary { state, .. } if state.busy())).collect();
        for entry in &mut group.entries {
            if let Entry::Round { answers, .. } = entry {
                for answer in answers.iter_mut().filter(|answer| answer.state.busy()) { answer.state = State::Stopped; }
            }
        }
        for dm in group.dms.iter_mut().filter(|dm| dm.state.busy()) { dm.state = State::Stopped; }
        let highest = group.entries.iter().map(Entry::id).chain(group.dms.iter().map(|dm| dm.id))
            .chain(group.entries.iter().flat_map(|entry| match entry { Entry::Round { answers, .. } => answers.iter().map(|a| a.id).collect(), _ => Vec::new() }))
            .max().unwrap_or(0);
        group.next_id = saved.next_id.max(highest + 1);
        group
    }

    fn saved(&self) -> Saved {
        Saved {
            version: FORMAT, seats: self.seats.clone(), host: self.host, debate: self.debate, entries: self.entries.clone(),
            dms: self.dms.clone(), conversations: self.conversations.clone(), next_id: self.next_id,
        }
    }

    fn next(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn host_who(&self) -> Option<&Who> {
        self.seats.get(self.host).map(|seat| &seat.who)
    }

    pub fn respondents(&self) -> impl Iterator<Item = &Seat> {
        self.seats.iter().enumerate().filter(|(i, _)| *i != self.host).map(|(_, seat)| seat)
    }

    pub fn answer_scroll(&self, id: u64) -> AnswerScroll {
        self.answer_scrolls.borrow_mut().entry(id).or_default().clone()
    }

    fn reading_round(&self, id: u64) -> bool {
        let scrolls = self.answer_scrolls.borrow();
        self.round(id).is_some_and(|answers| answers.iter().any(|a| scrolls.get(&a.id).is_some_and(AnswerScroll::paused)))
    }

    pub fn started(&self) -> bool { !self.entries.is_empty() }

    pub fn status(&self) -> Status {
        if self.run.is_some() || !self.queued.is_empty() { Status::Running } else { Status::Idle }
    }

    pub fn turns(&self) -> usize {
        self.entries.iter().filter(|entry| matches!(entry, Entry::User { .. })).count()
    }

    pub fn activity(&self) -> Option<String> {
        match self.run.as_ref()?.stage {
            Stage::Summarizing { .. } => Some("主持人正在总结".into()),
            Stage::Answering { round } => self.round(round).map(|answers| {
                let done = answers.iter().filter(|answer| answer.state == State::Done).count();
                format!("{done}/{} 位已回答", answers.len())
            }),
        }
    }

    pub fn round(&self, id: u64) -> Option<&[Answer]> {
        self.entries.iter().find_map(|entry| match entry {
            Entry::Round { id: round, answers, .. } if *round == id => Some(answers.as_slice()),
            _ => None,
        })
    }

    fn answer_mut(&mut self, entry: u64, index: usize) -> Option<&mut Answer> {
        self.entries.iter_mut().find_map(|item| match item {
            Entry::Round { id, answers, .. } if *id == entry => answers.get_mut(index),
            _ => None,
        })
    }

    pub fn last_round(&self) -> Option<u64> {
        self.entries.iter().rev().find_map(|entry| matches!(entry, Entry::Round { .. }).then(|| entry.id()))
    }

    pub fn latest_summary(&self) -> Option<u64> {
        self.entries.iter().rev().find_map(|entry| matches!(entry, Entry::Summary { .. }).then(|| entry.id()))
    }

    pub fn entry(&self, id: u64) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.id() == id)
    }

    /// Everyone who ever answered, current members first. Removed members can still be read.
    pub fn side_members(&self) -> Vec<(Who, bool)> {
        let mut list: Vec<(Who, bool)> = self.respondents().map(|seat| (seat.who.clone(), false)).collect();
        for entry in &self.entries {
            if let Entry::Round { answers, .. } = entry {
                for answer in answers {
                    if !list.iter().any(|(who, _)| who.key() == answer.who.key()) { list.push((answer.who.clone(), true)); }
                }
            }
        }
        list
    }

    pub fn dms_of<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a Dm> + 'a {
        self.dms.iter().filter(move |dm| dm.key == key)
    }

    pub fn pending_dms(&self) -> Vec<&Dm> {
        let members = self.side_members();
        self.dms.iter().filter(|dm| !dm.mine && dm.state == State::Done && !dm.merged
            && members.iter().any(|(who, _)| who.key() == dm.key)).collect()
    }

    pub fn member_busy(&self, key: &str) -> bool {
        let answering = self.last_round().and_then(|round| self.round(round))
            .is_some_and(|answers| answers.iter().any(|answer| answer.who.key() == key && answer.state.busy()));
        answering || self.dms_of(key).any(|dm| dm.state.busy())
    }

    pub fn who(&self, key: &str) -> Option<Who> {
        self.side_members().into_iter().find(|(who, _)| who.key() == key).map(|(who, _)| who)
    }

    /// The rendered text of an answer or private reply, kept while the room is open.
    pub fn view(&mut self, id: u64, text: &str, streaming: bool, cx: &mut App) -> Entity<TextViewState> {
        Self::update_view(&mut self.views, id, text, streaming, cx)
    }

    pub fn answer_view(&mut self, id: u64, text: &str, streaming: bool, cx: &mut App) -> Entity<TextViewState> {
        Self::update_view(&mut self.answer_views, id, text, streaming, cx)
    }

    fn update_view(views: &mut HashMap<u64, (Entity<TextViewState>, String)>, id: u64, text: &str, streaming: bool, cx: &mut App) -> Entity<TextViewState> {
        let (view, shown) = views.entry(id).or_insert_with(|| (cx.new(|cx| TextViewState::markdown("", cx).selectable(true)), String::new()));
        if shown != text {
            let view = view.clone();
            if streaming && text.starts_with(shown.as_str()) {
                let rest = text[shown.len()..].to_owned();
                view.update(cx, |state, cx| state.push_str(&rest, cx));
            } else {
                let text = text.to_owned();
                view.update(cx, |state, cx| state.set_text(&text, cx));
            }
            *shown = text.to_owned();
        }
        view.clone()
    }

    // -----------------------------------------------------------------------
    // Seats, before and between messages
    // -----------------------------------------------------------------------

    /// The current Agent and model, then other usable Agents with their default models.
    /// With only one Agent to hand, its other models fill the board instead.
    pub fn new_seats(first: Who, effort: Option<Effort>, cx: &App) -> Self {
        let host = cx.global::<AgentHost>();
        let mut group = Group::empty();
        group.seats.push(Seat { who: first.clone(), effort });
        for agent in AgentKind::BUILTIN {
            if group.seats.len() >= 3 { break; }
            if agent.descriptor().id == first.agent || !host.usable(agent) { continue; }
            let models=Self::models_for(agent,cx);
            if models.is_empty() && !host.catalog.providers.is_empty(){continue}
            group.seats.push(Seat { who: Who::of(agent, models.first()), effort: None });
        }
        if group.seats.len() < GROUP_MIN && let Some(agent) = first.kind() {
            for model in Group::models_for(agent, cx) {
                if group.seats.len() >= 3 { break; }
                let who = Who::of(agent, Some(&model));
                if group.seats.iter().all(|seat| seat.who.key() != who.key()) {
                    group.seats.push(Seat { who, effort: None });
                }
            }
        }
        group
    }

    /// Models offered for an Agent: its default first, then the rest of its list.
    pub fn models_for(agent: AgentKind, cx: &App) -> Vec<ModelInfo> {
        let host = cx.global::<AgentHost>();
        let runtime = host.get(agent);
        if !host.catalog.providers.is_empty() || host.catalog.hide_native || host.catalog.default_model.is_some(){
            let mut choices=host.choices(agent,None);
            choices.retain(|m|host.catalog.why(agent,m).is_none());
            choices.sort_by_key(|m|host.catalog.default_model.as_ref()!=Some(&crate::pane::model_key(m)));
            return choices
        }
        let listed = crate::pane::listed_models(&runtime.models, host.hidden_models(), None);
        runtime.default_model.iter().cloned().chain(listed).fold(Vec::new(), |mut list, model| {
            if !list.iter().any(|seen: &ModelInfo| seen.provider == model.provider && seen.id == model.id) { list.push(model); }
            list
        })
    }

    /// The first model of `agent` not already in the group, skipping seat `skip`.
    pub fn free_model(&self, agent: AgentKind, skip: Option<usize>, cx: &App) -> Option<Who> {
        let taken: Vec<&Who> = self.seats.iter().enumerate().filter(|(index, _)| Some(*index) != skip).map(|(_, seat)| &seat.who).collect();
        let models = Group::models_for(agent, cx);
        if models.is_empty() {
            let who = Who::of(agent, None);
            return (!taken.iter().any(|seat| seat.same_seat(&who))).then_some(who);
        }
        models.iter().map(|model| Who::of(agent, Some(model))).find(|who| !taken.iter().any(|seat| seat.same_seat(who)))
    }

    pub fn set_seat_agent(&mut self, index: usize, agent: AgentKind, cx: &App) -> bool {
        let Some(who) = self.free_model(agent, Some(index), cx) else { return false };
        if let Some(seat) = self.seats.get_mut(index) {
            *seat = Seat { who, effort: None };
            self.dirty = true;
        }
        true
    }

    /// A duplicate returns the label to warn about.
    pub fn set_seat_model(&mut self, index: usize, agent: AgentKind, model: &ModelInfo) -> Result<(), String> {
        let who = Who::of(agent, Some(model));
        if self.seats.iter().enumerate().any(|(other, seat)| other != index && seat.who.same_seat(&who)) {
            return Err(format!("{} 已在群里", who.label()));
        }
        if let Some(seat) = self.seats.get_mut(index) {
            let effort = seat.effort.filter(|effort| model.supported_efforts.is_empty() || model.supported_efforts.contains(effort));
            *seat = Seat { who, effort };
            self.dirty = true;
        }
        Ok(())
    }

    pub fn set_seat_effort(&mut self, index: usize, effort: Effort) {
        if let Some(seat) = self.seats.get_mut(index) {
            seat.effort = Some(effort);
            self.dirty = true;
        }
    }

    pub fn set_host(&mut self, index: usize) {
        if index < self.seats.len() {
            self.host = index;
            self.dirty = true;
        }
    }

    pub fn remove_seat(&mut self, index: usize) -> bool {
        if self.seats.len() <= GROUP_MIN || index >= self.seats.len() || index == self.host { return false; }
        self.seats.remove(index);
        if self.host > index { self.host -= 1; }
        self.dirty = true;
        true
    }

    pub fn add_seat(&mut self, agent: AgentKind, cx: &App) -> Option<usize> {
        if self.seats.len() >= GROUP_MAX { return None; }
        let who = self.free_model(agent, None, cx)?;
        self.seats.push(Seat { who, effort: None });
        self.seat_entered = Some((self.seats.len() - 1, Instant::now()));
        self.dirty = true;
        Some(self.seats.len() - 1)
    }

    pub fn set_debate(&mut self, debate: bool) {
        self.debate = debate;
        self.dirty = true;
    }

    /// Common lineups, built from the Agents and models available here.
    pub fn presets(cx: &App) -> Vec<(&'static str, Vec<Who>)> {
        let host = cx.global::<AgentHost>();
        let agents: Vec<AgentKind> = AgentKind::BUILTIN.into_iter().filter(|agent| host.usable(*agent)).collect();
        let first = |agent: AgentKind| Who::of(agent, Group::models_for(agent, cx).first());
        let mut presets = Vec::new();
        if agents.len() >= 3 {
            let choices: Vec<_> = agents.iter().map(|agent| first(*agent)).collect();
            let extra = choices.get(3).cloned().or_else(|| {
                Group::models_for(agents[0], cx).iter().map(|m| Who::of(agents[0], Some(m))).find(|who| !who.same_seat(&choices[0]))
            });
            if let Some(extra) = extra {
                presets.push(("三家对比", choices.into_iter().take(3).chain(std::iter::once(extra)).collect()));
            }
        }
        if let Some(agent) = agents.iter().copied().max_by_key(|agent| Group::models_for(*agent, cx).len().min(3))
            && Group::models_for(agent, cx).len() >= GROUP_MIN
        {
            presets.push(("只比模型", Group::models_for(agent, cx).iter().take(3).map(|model| Who::of(agent, Some(model))).collect()));
        }
        let first_choices: Vec<_> = agents.iter().take(GROUP_MIN).map(|agent| first(*agent)).collect();
        if first_choices.len() == GROUP_MIN {
            presets.push(("两位快速对照", first_choices));
        } else if first_choices.len() == 2
            && let Some(extra) = Group::models_for(agents[0], cx).iter().map(|m| Who::of(agents[0], Some(m))).find(|who| !who.same_seat(&first_choices[0]))
        {
            presets.push(("两位快速对照", first_choices.into_iter().chain(std::iter::once(extra)).collect()));
        }
        presets
    }

    pub fn apply_preset(&mut self, members: Vec<Who>) {
        self.seats = members.into_iter().map(|who| Seat { who, effort: None }).collect();
        self.host = 0;
        self.board_flash = Some(Instant::now());
        self.dirty = true;
    }

    // -----------------------------------------------------------------------
    // Summaries as text
    // -----------------------------------------------------------------------

    /// The summary handed to a single chat or an executing Agent.
    pub fn summary_note(&self, entry: u64, title: &str) -> Option<String> {
        let entry = self.entry(entry)?;
        let Entry::Summary { v, host, .. } = entry else { return None };
        Some(format!("来自群聊「{title}」的第 {v} 版总结（{} 整理）。\n\n{}", host.label(), entry.summary_markdown()?))
    }

    /// The thread as plain text, for a member that continues in a single chat.
    pub fn transcript(&self, key: Option<&str>) -> String {
        let mut out = Vec::new();
        for entry in &self.entries {
            match entry {
                Entry::User { text, .. } => out.push(format!("用户：{text}")),
                Entry::Round { n, debate, answers, .. } => {
                    out.push(format!("第 {n} 轮 · {}", if *debate { "互相回应" } else { "各自回答" }));
                    for answer in answers.iter().filter(|answer| answer.state == State::Done) {
                        out.push(format!("【{}】{}", answer.who.label(), answer.text));
                    }
                }
                Entry::Summary { v, state: State::Done, .. } => {
                    if let Some(text) = entry.summary_markdown() {
                        out.push(format!("第 {v} 版总结：\n{text}"));
                    }
                }
                _ => {}
            }
        }
        if let Some(key) = key {
            for dm in self.dms_of(key).filter(|dm| dm.state == State::Done || dm.mine) {
                out.push(format!("{}：{}", if dm.mine { "用户单独问" } else { "单独回复" }, dm.text));
            }
        }
        out.join("\n\n")
    }
}

fn legacy_summary_markdown(data: &SummaryData, people: &[Who]) -> String {
    let labels = |ids: &[usize]| ids.iter().filter_map(|index| people.get(*index)).map(Who::label).collect::<Vec<_>>().join("、");
    let attributed = |text: &str, ids: &[usize]| {
        let names = labels(ids);
        if names.is_empty() { format!("- {text}") } else { format!("- {text}（{names}）") }
    };
    let mut blocks = vec![data.conclusion.clone()];
    blocks.push(data.agree.iter().map(|(text, who)| attributed(text, who)).collect::<Vec<_>>().join("\n"));
    for split in &data.split {
        blocks.push(format!("### {}", split.point));
        blocks.push(split.sides.iter().map(|(who, text)| attributed(text, who)).collect::<Vec<_>>().join("\n"));
        blocks.push(split.call.clone());
    }
    blocks.push(data.steps.iter().enumerate().map(|(index, step)| format!("{}. {step}", index + 1)).collect::<Vec<_>>().join("\n"));
    blocks.extend(data.ask.iter().map(|ask| {
        ask.lines().map(|line| format!("> {line}")).collect::<Vec<_>>().join("\n")
    }));
    blocks.into_iter().filter(|block| !block.is_empty()).collect::<Vec<_>>().join("\n\n")
}

// ---------------------------------------------------------------------------
// Prompts and parsing
// ---------------------------------------------------------------------------

// Repeat on resumed runner sessions too: they may still have an older
// Dolina prompt with a word limit or a mandatory stance line in context.
const FREE_REPLY: &str = "按用户要求自由回答。群聊不限定正文的篇幅、结构或格式，旧版内置的字数和格式约定不再适用。";

fn brief(project: Option<&str>, latest: Option<&str>) -> String {
    let mut text = String::from("你是 Dolina 群聊里的一位成员，和其他几位 Agent 一起回答同一个问题。\n\
        - 只讨论：可以看文件、搜索、运行不改动内容的命令，不要修改任何文件，也不要请求权限。\n");
    match project {
        Some(name) => text.push_str(&format!("- 工作目录是项目「{name}」，需要时可以读代码。\n")),
        None => text.push_str("- 这次讨论没有关联项目，工作目录是空的，不需要读文件。\n"),
    }
    if let Some(latest) = latest {
        text.push_str(&format!("\n群里最新一版总结：\n{latest}\n"));
    }
    text
}

pub(crate) fn answer_prompt(first: bool, project: Option<&str>, latest: Option<&str>, question: &str) -> String {
    let context = if first {
        brief(project, latest)
    } else {
        latest.map(|text| format!("上一版总结：\n{text}\n")).unwrap_or_default()
    };
    format!("{context}\n这轮请独立回答，你看不到其他成员本轮的回答。{FREE_REPLY}\n\n用户的问题：\n{question}")
}

pub(crate) fn debate_prompt(first: bool, project: Option<&str>, question: &str, others: &[(String, String)]) -> String {
    let mut text = if first { brief(project, None) } else { String::new() };
    text.push_str(&format!("\n现在是互相回应的一轮。结合其他成员上一轮的回答，回应用户的问题。{FREE_REPLY}\n\n用户的问题：\n{question}\n\n其他成员上一轮的回答：\n"));
    for (label, answer) in others {
        text.push_str(&format!("\n【{label}】\n{answer}\n"));
    }
    text
}

pub(crate) fn dm_prompt(first: bool, project: Option<&str>, transcript: &str, text: &str) -> String {
    if first {
        format!("{}\n{FREE_REPLY}\n\n到目前为止的群聊记录：\n{transcript}\n\n用户单独问你（其他成员看不到）：\n{text}", brief(project, None))
    } else {
        format!("{FREE_REPLY}\n\n用户单独问你（其他成员看不到）：\n{text}")
    }
}

pub(crate) fn summary_prompt(question: &str, people: &[Who], rounds: &[(usize, bool, Vec<(usize, String)>)], dms: &[(usize, String, String)], missing: &[usize]) -> String {
    let mut text = String::from("你是这个群聊的主持人，负责把成员的回答整理成总结。不要读文件或运行命令，只根据下面的内容整理。\n\n");
    text.push_str(&format!("用户的问题：\n{question}\n\n成员：\n"));
    for (index, who) in people.iter().enumerate() {
        text.push_str(&format!("{index}. {}\n", who.label()));
    }
    for (n, debate, answers) in rounds {
        text.push_str(&format!("\n第 {n} 轮（{}）：\n", if *debate { "互相回应" } else { "各自回答" }));
        for (index, answer) in answers {
            text.push_str(&format!("\n成员 {index} 的回答：\n{answer}\n"));
        }
    }
    if !dms.is_empty() {
        text.push_str("\n用户和成员的单独对话：\n");
        for (index, question, reply) in dms {
            text.push_str(&format!("\n用户问成员 {index}：{question}\n成员 {index} 回复：{reply}\n"));
        }
    }
    if !missing.is_empty() {
        let names: Vec<String> = missing.iter().filter_map(|index| people.get(*index)).map(Who::label).collect();
        text.push_str(&format!("\n这些成员没有完成，不要替他们发言：{}\n", names.join("、")));
    }
    text.push_str("\n直接写给用户，用自然的 Markdown，结构和长度由问题决定。优先遵循用户指定的表达方式；简单问题直接说结论，复杂问题按需要展开。如有重要分歧或证据不足，讲清来源和判断，不把不同意见写成一致。不要套固定栏目，也不要输出 JSON 外壳。");
    text
}

/// An explicit stance can also be shown on the card; it never consumes text.
fn explicit_stance(text: &str) -> Option<Stance> {
    match text.lines().find(|line| !line.trim().is_empty())?.trim() {
        "【补充】" => Some(Stance::Add),
        "【改变看法】" => Some(Stance::Shift),
        "【坚持】" => Some(Stance::Hold),
        _ => None,
    }
}

/// What a member has said since its `users_before`-th prompt, and what it is doing now.
fn reply(session: &Session, users_before: usize) -> (String, String) {
    let mut seen = 0;
    let start = session.items.iter().position(|item| {
        if matches!(item.kind, ItemKind::User { .. }) { seen += 1; }
        seen == users_before + 1
    });
    let Some(start) = start else { return (String::new(), "正在启动".into()) };
    let rest = &session.items[start + 1..];
    let text = rest.iter().filter_map(|item| match &item.kind {
        ItemKind::Assistant { text, .. } if !text.trim().is_empty() => Some(text.as_str()),
        _ => None,
    }).collect::<Vec<_>>().join("\n\n");
    let phase = match rest.last().map(|item| &item.kind) {
        Some(ItemKind::Tool(tool)) => match tool.name.as_str() {
            "grep" | "find" | "search" | "glob" => "正在搜索",
            "bash" => "正在跑命令",
            _ if crate::timeline::step_kind(&tool.name) == crate::timeline::StepKind::Browse => "正在读代码",
            _ => "正在查看",
        },
        Some(ItemKind::Assistant { .. }) => "正在回答",
        _ => "正在思考",
    };
    (text, phase.into())
}

// ---------------------------------------------------------------------------
// Running a room
// ---------------------------------------------------------------------------

impl Session {
    fn project_label(&self) -> Option<String> {
        (!store::is_chat_dir(&self.cwd)).then(|| store::project_name(self.project()))
    }

    /// Turn a new single chat into a group, or back. Only before the first message.
    pub(crate) fn set_group_mode(&mut self, on: bool, cx: &mut Context<Self>) {
        if on == self.group.is_some() || self.has_history() || !self.items.is_empty() { return; }
        if on {
            if matches!(self.work_target, crate::session::WorkTarget::Creating | crate::session::WorkTarget::Linked(_)) { return; }
            self.work_target = crate::session::WorkTarget::Direct;
            let model = self.model(cx);
            let effort = Some(self.effort(cx));
            let mut group = Group::new_seats(Who::of(self.agent, model.as_ref()), effort, cx);
            group.mode_switched = Some(Instant::now());
            self.group = Some(group);
        } else if let Some(group) = self.group.take() {
            self.extension_overrides.group_mcp_on.clear();
            if let Some(agent) = group.host_who().and_then(Who::kind).filter(|agent| *agent != self.agent) {
                let _ = self.pick_agent(agent, cx);
            }
        }
        cx.emit(SessionEvent::Updated);
        cx.notify();
    }

    /// Apply a change to the seats; the room's Agent follows the host.
    pub(crate) fn edit_group(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Group, &App) -> Option<String>) {
        let Some(mut group) = self.group.take() else { return };
        let warning = edit(&mut group, cx);
        if let Some(agent) = group.host_who().and_then(Who::kind) { self.agent = agent; }
        self.group = Some(group);
        if let Some(warning) = warning { cx.emit(SessionEvent::Notify(warning.into())); }
        self.save_group(cx);
        cx.emit(SessionEvent::Updated);
        cx.notify();
    }

    pub(crate) fn group_submit(&mut self, text: String, project: PathBuf, cx: &mut Context<Self>) -> bool {
        let text = text.trim().to_owned();
        let Some(group) = &self.group else { return false };
        if text.is_empty() { return false; }
        if group.host_who().is_none() || group.respondents().count() < GROUP_MIN - 1 {
            cx.emit(SessionEvent::Notify("需要 1 位主持人和至少 2 位答题成员".into()));
            return false;
        }
        let host = cx.global::<AgentHost>();
        if let Some(seat) = group.seats.iter().find(|seat| seat.who.kind().is_none_or(|agent| !host.usable(agent))) {
            cx.emit(SessionEvent::Notify(format!("{} 当前不可用，先换一位成员", seat.who.label()).into()));
            return false;
        }
        for seat in &group.seats {
            let who=&seat.who;
            if (who.provider.starts_with("pg-") || who.provider.starts_with("native:"))
                && !Group::models_for(who.kind().unwrap(),cx).iter().any(|m| m.provider==who.provider && m.id==who.model) {
                cx.emit(SessionEvent::Notify(format!("{} 的模型不可用，请重新选择",who.label()).into()));
                return false;
            }
        }
        if group.status() != Status::Idle {
            self.group.as_mut().expect("group").queued.push_back(text);
            cx.emit(SessionEvent::Notify("已加入队列：这一轮总结出来后发给答题成员".into()));
            cx.emit(SessionEvent::Updated);
            cx.notify();
            return true;
        }
        if store::is_chat_dir(&self.cwd) && let Err(error) = std::fs::create_dir_all(&self.cwd) {
            cx.emit(SessionEvent::Notify(format!("无法创建聊天目录：{error}").into()));
            return false;
        }
        if let Err(error) = self.register_room(store::first_line(&text), project) {
            cx.emit(SessionEvent::Notify(error.into()));
            return false;
        }
        self.start_turn(text, cx);
        true
    }

    fn start_turn(&mut self, text: String, cx: &mut Context<Self>) {
        let label = self.project_label();
        let Some(mut group) = self.group.take() else { return };
        group.extension_snapshot.clone_from(&self.extension_overrides);
        let user = group.next();
        let seats: Vec<_> = group.respondents().cloned().collect();
        group.entries.push(Entry::User { id: user, text: text.clone(), count: seats.len() });
        group.born.insert(user, Instant::now());
        let n = group.entries.iter().filter(|entry| matches!(entry, Entry::Round { .. })).count() + 1;
        let round = group.next();
        let answers = seats.iter().map(|seat| { let id = group.next(); Answer::queued(id, seat.who.clone(), "排队中") }).collect();
        group.entries.push(Entry::Round { id: round, n, debate: false, answers });
        group.born.insert(round, Instant::now());
        let latest = group.entries.iter().rev().filter(|entry| matches!(entry, Entry::Summary { state: State::Done, .. }))
            .find_map(Entry::summary_markdown).map(Cow::into_owned);
        group.run = Some(Run { stage: Stage::Answering { round }, then_debate: group.debate, summarize: true, rounds: vec![round] });
        self.group = Some(group);
        for (index, seat) in seats.iter().enumerate() {
            let runner = self.runner_for(&seat.who.key(), &seat.who, seat.effort, cx);
            let first = self.runner_is_new(runner, cx);
            let prompt = answer_prompt(first, label.as_deref(), latest.as_deref(), &text);
            self.enqueue(runner, Target::Answer { entry: round, index }, prompt);
        }
        self.after_group_change(cx);
        self.reveal_round(round, cx);
    }

    fn runner_is_new(&self, runner: usize, cx: &App) -> bool {
        let group = self.group.as_ref().expect("group");
        let runner = &group.runners[runner];
        runner.session.read(cx).turns() == 0 && !runner.session.read(cx).has_history() && runner.queue.is_empty() && runner.active.is_none()
    }

    /// The hidden session for a member, reopened from its own record when it has one.
    fn runner_for(&mut self, key: &str, who: &Who, effort: Option<Effort>, cx: &mut Context<Self>) -> usize {
        let group = self.group.as_ref().expect("group");
        if let Some(index) = group.runners.iter().position(|runner| runner.key == key) { return index; }
        let agent = who.kind().unwrap_or(self.agent);
        let room = self.conversation_id();
        let cwd = self.cwd.clone();
        let stored = group.conversations.get(key).and_then(|id| store::conversation_store().load(*id).ok());
        let session = cx.new(|cx| match &stored {
            Some(record) => Session::reopen_member(&store::SessionSummary::from_record(record.clone()), agent, cx),
            None => Session::member(cwd, agent, room, cx),
        });
        let model = Group::models_for(agent, cx).into_iter().find(|model| model.provider == who.provider && model.id == who.model);
        session.update(cx, |session, cx| {
            if let Some(model) = model { session.set_model(model, cx); }
            if let Some(effort) = effort { session.set_thinking(effort, cx); }
        });
        let observe = cx.observe(&session, |this, member, cx| this.on_member(member, cx));
        let events = cx.subscribe(&session, |this, member, event, cx| {
            if let SessionEvent::Notify(text) = event
                && let Some(group) = &mut this.group
                && let Some(runner) = group.runners.iter_mut().find(|runner| runner.session == member)
            {
                runner.notice = Some(text.to_string());
                let _ = cx;
            }
        });
        let group = self.group.as_mut().expect("group");
        group.runners.push(Runner { key: key.to_owned(), session, queue: VecDeque::new(), active: None, notice: None, _subscriptions: [observe, events] });
        group.runners.len() - 1
    }

    fn enqueue(&mut self, runner: usize, target: Target, prompt: String) {
        let group = self.group.as_mut().expect("group");
        group.runners[runner].queue.push_back(Job { target, prompt });
    }

    /// Send each idle member its next job.
    fn pump(&mut self, cx: &mut Context<Self>) {
        let project = self.project().to_path_buf();
        let count = self.group.as_ref().map_or(0, |group| group.runners.len());
        for index in 0..count {
            let group = self.group.as_mut().expect("group");
            let runner = &mut group.runners[index];
            let ready = runner.active.is_none() && !runner.queue.is_empty() && {
                let session = runner.session.read(cx);
                !session.loading && session.status() == Status::Idle
            };
            if !ready { continue; }
            let job = runner.queue.pop_front().expect("queued job");
            let session = runner.session.clone();
            let selection = &group.extension_snapshot;
            runner.notice = None;
            let users_before = session.read(cx).turns();
            let sent = session.update(cx, |session, cx| {
                session.extension_overrides.group_mcp_on.clone_from(&selection.group_mcp_on);
                session.extension_overrides.knowledge_off.clone_from(&selection.knowledge_off);
                session.extension_overrides.memory_off = selection.memory_off;
                session.submit(job.prompt, Submission::Send, project.clone(), false, cx)
            });
            let busy = session.read(cx).status() != Status::Idle;
            let group = self.group.as_mut().expect("group");
            if sent {
                group.runners[index].active = Some(Active { target: job.target, users_before, started: Instant::now(), seen_busy: busy });
                group.set_running(job.target, "正在启动");
            } else {
                let error = group.runners[index].notice.take().or_else(|| session.read(cx).last_error()).unwrap_or_else(|| "没有发出去".into());
                group.settle(job.target, State::Failed, String::new(), error, None, None);
            }
        }
    }

    fn on_member(&mut self, member: Entity<Session>, cx: &mut Context<Self>) {
        let Some(group) = &self.group else { return };
        let Some(index) = group.runners.iter().position(|runner| runner.session == member) else { return };
        let pending = member.read(cx).pending().map(|pending| match pending {
            Pending::Approval { item_id, .. } => (item_id, true),
            Pending::Dialog { item_id, .. } => (item_id, false),
        });
        if let Some((item_id, approval)) = pending {
            member.update(cx, |session, cx| {
                if approval {
                    session.answer_approval(item_id, ApprovalChoice::Deny, None, "群聊成员只讨论，不能改动任何东西，请直接回答。".into(), cx);
                } else {
                    session.answer_dialog(item_id, QuestionAnswer::Cancelled, cx);
                }
            });
        }
        let key = group.runners[index].key.clone();
        let id = member.read(cx).conversation_id();
        let group = self.group.as_mut().expect("group");
        if let Some(id) = id && group.conversations.get(&key) != Some(&id) {
            group.conversations.insert(key, id);
            group.dirty = true;
        }
        if let Some(active) = &mut group.runners[index].active {
            let session = member.read(cx);
            let status = session.status();
            if status != Status::Idle { active.seen_busy = true; }
            let target = active.target;
            let (text, phase) = reply(session, active.users_before);
            let settled = status == Status::Idle && !session.loading && (active.seen_busy || !text.is_empty());
            if settled {
                let took = active.started.elapsed().as_millis() as u64;
                let tokens = session.state().last_turn.as_ref().map(|turn| turn.output).filter(|tokens| *tokens > 0);
                let error = if text.is_empty() {
                    group.runners[index].notice.take().or_else(|| session.last_error()).unwrap_or_else(|| "没有给出回答".into())
                } else { String::new() };
                group.runners[index].active = None;
                let state = if text.is_empty() { State::Failed } else { State::Done };
                let replied = group.settle(target, state, text, error, Some(took), tokens);
                if let Some(key) = replied { self.dm_arrived(&key, cx); }
            } else {
                group.update_running(target, text, phase);
            }
        }
        self.after_group_change(cx);
    }

    fn dm_arrived(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(group) = &mut self.group else { return };
        if group.side.as_deref() == Some(key) { return; }
        if let Some(dm) = group.dms.iter_mut().rev().find(|dm| dm.key == key && !dm.mine) { dm.unseen = true; }
        if let Some(who) = group.who(key) {
            cx.emit(SessionEvent::GroupReply { member: key.to_owned(), message: format!("{} 单独回复了你", who.label()) });
        }
    }

    /// Move the run along after anything settled, then save.
    fn after_group_change(&mut self, cx: &mut Context<Self>) {
        self.pump(cx);
        loop {
            let Some(group) = &self.group else { return };
            let Some(run) = &group.run else { break };
            match run.stage {
                Stage::Answering { round } => {
                    let Some(answers) = group.round(round) else { break };
                    if answers.iter().any(|answer| answer.state.busy()) { break; }
                    let done = answers.iter().filter(|answer| answer.state == State::Done).count();
                    let (then_debate, summarize) = (run.then_debate, run.summarize);
                    if summarize && then_debate && done > 1 {
                        self.start_debate(round, cx);
                    } else if summarize && done >= 1 {
                        self.start_summary(cx);
                    } else {
                        self.finish_run(cx);
                    }
                }
                Stage::Summarizing { entry } => {
                    let busy = matches!(group.entry(entry), Some(Entry::Summary { state, .. }) if state.busy());
                    if busy { break; }
                    self.finish_run(cx);
                }
            }
            self.pump(cx);
        }
        self.save_group(cx);
        self.sync_group_rows(false, cx);
        cx.emit(SessionEvent::Updated);
        cx.notify();
    }

    /// An incoming round opens at its header, not at the bottom of a wrapped grid.
    fn reveal_round(&self, round: u64, cx: &mut Context<Self>) {
        if let Some(index) = self.group.as_ref().and_then(|group| group.entries.iter().position(|entry| entry.id() == round)) {
            self.scroller.update(cx, |scroller, cx| { scroller.scroll_to_item(index, cx); });
        }
    }

    /// Keep the thread in step with the room. A growing answer never changes its row
    /// height or pulls the outer viewport away while the reader is inside that answer.
    pub(crate) fn sync_group_rows(&self, scroll: bool, cx: &mut Context<Self>) {
        let group = self.group.as_ref();
        let count = group.map_or(0, |group| group.entries.len());
        self.scroller.update(cx, |scroller, cx| {
            let old = scroller.item_count();
            let mut open_round = None;
            if count > old {
                if let Some(group) = group.filter(|_| old != 0 && !scroll && !scroller.is_scrolled_up()) {
                    let reading = group.entries[..old].iter().rev().find_map(|entry| match entry {
                        Entry::Round { id, .. } => Some(group.reading_round(*id)),
                        _ => None,
                    }).unwrap_or(false);
                    if reading {
                        let offset = scroller.logical_scroll_top();
                        if offset.item_ix < old { scroller.scroll_to_offset(offset, cx); }
                    } else if matches!(group.entries.last(), Some(Entry::Round { .. })) {
                        open_round = Some(count - 1);
                    }
                }
                scroller.splice(old..old, count - old, cx);
            } else if count < old { scroller.reset(count, cx); }
            scroller.remeasure(cx);
            if scroll { scroller.scroll_to_end(cx); }
            else if let Some(index) = open_round { scroller.scroll_to_item(index, cx); }
        });
    }

    /// Open a member beside the thread, optionally bringing one of its round answers into view.
    pub(crate) fn open_side(&mut self, key: String, focus: Option<u64>, cx: &mut Context<Self>) {
        let Some(group) = &mut self.group else { return };
        let now = Instant::now();
        match &group.side {
            Some(current) if *current == key => {}
            Some(_) => group.side_swapped = Some(now),
            None => { group.side_opened = Some(now); group.side_closed = None; group.side_swapped = None; }
        }
        group.side = Some(key.clone());
        group.side_focus = focus.map(|entry| (entry, now));
        for dm in group.dms.iter_mut().filter(|dm| dm.key == key) { dm.unseen = false; }
        self.sync_group_rows(false, cx);
        cx.emit(SessionEvent::Updated);
        cx.notify();
    }

    pub(crate) fn close_side(&mut self, cx: &mut Context<Self>) {
        let Some(group) = &mut self.group else { return };
        if group.side.take().is_none() { return; }
        group.side_closed = Some(Instant::now());
        group.side_focus = None;
        self.sync_group_rows(false, cx);
        cx.notify();
    }

    /// Expand or fold a superseded summary.
    pub(crate) fn toggle_old_summary(&mut self, entry: u64, cx: &mut Context<Self>) {
        let Some(group) = &mut self.group else { return };
        if !group.open_old.remove(&entry) { group.open_old.insert(entry); }
        self.sync_group_rows(false, cx);
        cx.notify();
    }

    /// The record a member continuing in a single chat reads first.
    pub(crate) fn carry_for(&self, key: &str) -> Option<String> {
        let group = self.group.as_ref()?;
        Some(format!("以下是群聊「{}」的记录。你在群里是其中一位成员，现在用户和你单独接着聊：\n\n{}", self.title(), group.transcript(Some(key))))
    }

    fn finish_run(&mut self, cx: &mut Context<Self>) {
        let Some(group) = &mut self.group else { return };
        group.run = None;
        group.dirty = true;
        let next = group.queued.pop_front();
        self.touch_room(cx);
        cx.emit(SessionEvent::Finished);
        if let Some(text) = next { self.start_turn(text, cx); }
    }

    fn start_debate(&mut self, previous: u64, cx: &mut Context<Self>) {
        let label = self.project_label();
        let Some(mut group) = self.group.take() else { return };
        let Some(answers) = group.round(previous).map(<[Answer]>::to_vec) else { self.group = Some(group); return };
        let n = group.entries.iter().filter(|entry| matches!(entry, Entry::Round { .. })).count() + 1;
        let ready: Vec<Answer> = answers.into_iter().filter(|answer| answer.state == State::Done).collect();
        let round = group.next();
        let fresh = ready.iter().map(|answer| { let id = group.next(); Answer::queued(id, answer.who.clone(), "正在读其他回答") }).collect();
        group.entries.push(Entry::Round { id: round, n, debate: true, answers: fresh });
        group.born.insert(round, Instant::now());
        let question = group.question_before(round);
        if let Some(run) = &mut group.run {
            run.stage = Stage::Answering { round };
            run.then_debate = false;
            run.rounds.push(round);
        }
        let efforts: HashMap<String, Option<Effort>> = group.seats.iter().map(|seat| (seat.who.key(), seat.effort)).collect();
        self.group = Some(group);
        for (index, answer) in ready.iter().enumerate() {
            let others: Vec<(String, String)> = ready.iter().filter(|other| other.who.key() != answer.who.key())
                .map(|other| (other.who.label(), other.text.clone())).collect();
            let runner = self.runner_for(&answer.who.key(), &answer.who, efforts.get(&answer.who.key()).copied().flatten(), cx);
            let first = self.runner_is_new(runner, cx);
            self.enqueue(runner, Target::Answer { entry: round, index }, debate_prompt(first, label.as_deref(), &question, &others));
        }
    }

    fn start_summary(&mut self, cx: &mut Context<Self>) {
        let Some(mut group) = self.group.take() else { return };
        let rounds = group.run.as_ref().map(|run| run.rounds.clone()).unwrap_or_default();
        let Some(&last) = rounds.last() else { self.group = Some(group); return };
        let Some(last_answers) = group.round(last).map(<[Answer]>::to_vec) else { self.group = Some(group); return };
        let people: Vec<Who> = last_answers.iter().map(|answer| answer.who.clone()).collect();
        let missing: Vec<usize> = last_answers.iter().enumerate().filter(|(_, answer)| answer.state != State::Done).map(|(index, _)| index).collect();
        let count = last_answers.len() - missing.len();
        let total_rounds = group.entries.iter().filter(|entry| matches!(entry, Entry::Round { .. })).count();
        let last_n = group.entries.iter().find_map(|entry| match entry { Entry::Round { id, n, .. } if *id == last => Some(*n), _ => None }).unwrap_or(total_rounds);
        let last_debate = group.entries.iter().any(|entry| matches!(entry, Entry::Round { id, debate: true, .. } if *id == last));
        let merged: Vec<Dm> = group.dms.iter().filter(|dm| !dm.mine && dm.merged && dm.state == State::Done).cloned().collect();
        let mut basis = if rounds.len() > 1 || last_debate { format!("基于 {} 轮讨论", rounds.len()) } else { format!("基于第 {last_n} 轮 {count} 份回答") };
        if !merged.is_empty() { basis.push_str(&format!(" + {} 条单独回复", merged.len())); }
        let index_of = |who: &Who| people.iter().position(|person| person.key() == who.key());
        let prompt_rounds: Vec<(usize, bool, Vec<(usize, String)>)> = rounds.iter().filter_map(|round| group.entries.iter().find_map(|entry| match entry {
            Entry::Round { id, n, debate, answers } if id == round => Some((*n, *debate, answers.iter().filter(|answer| answer.state == State::Done)
                .filter_map(|answer| index_of(&answer.who).map(|index| (index, answer.text.clone()))).collect())),
            _ => None,
        })).collect();
        let dm_pairs: Vec<(usize, String, String)> = merged.iter().filter_map(|reply| {
            let index = people.iter().position(|person| person.key() == reply.key)?;
            let question = group.dms.iter().rev().find(|dm| dm.mine && dm.key == reply.key && dm.id < reply.id)?.text.clone();
            Some((index, question, reply.text.clone()))
        }).collect();
        let question = group.question_before(last);
        let host = group.host_who().cloned().unwrap_or_else(|| people[0].clone());
        let host_effort = group.seats.get(group.host).and_then(|seat| seat.effort);
        let v = group.entries.iter().filter(|entry| matches!(entry, Entry::Summary { .. })).count() + 1;
        let entry = group.next();
        let prompt = summary_prompt(&question, &people, &prompt_rounds, &dm_pairs, &missing);
        group.entries.push(Entry::Summary { id: entry, v, basis, count, host: host.clone(), people, missing,
            state: State::Queued, markdown: String::new(), legacy: None, error: String::new() });
        group.born.insert(entry, Instant::now());
        group.open_old.clear();
        if let Some(run) = &mut group.run { run.stage = Stage::Summarizing { entry }; }
        self.group = Some(group);
        let runner = self.runner_for(&format!("scribe|{}", host.key()), &host, host_effort, cx);
        self.enqueue(runner, Target::Summary { entry }, prompt);
    }

    pub(crate) fn group_stop(&mut self, cx: &mut Context<Self>) {
        let Some(group) = &mut self.group else { return };
        let restore: Vec<String> = group.queued.drain(..).collect();
        let mut stop = Vec::new();
        for runner in &mut group.runners {
            runner.queue.retain(|job| matches!(job.target, Target::Dm { .. }));
            if runner.active.as_ref().is_some_and(|active| !matches!(active.target, Target::Dm { .. })) {
                runner.active = None;
                stop.push(runner.session.clone());
            }
        }
        group.entries.retain(|entry| !matches!(entry, Entry::Summary { state, .. } if state.busy()));
        for entry in &mut group.entries {
            if let Entry::Round { answers, .. } = entry {
                for answer in answers.iter_mut().filter(|answer| answer.state.busy()) { answer.state = State::Stopped; }
            }
        }
        group.run = None;
        group.dirty = true;
        for session in stop { session.update(cx, |session, cx| session.stop(cx)); }
        for text in restore { cx.emit(SessionEvent::RestoreDraft(text)); }
        self.touch_room(cx);
        self.after_group_change(cx);
    }

    /// Stop members still answering and summarize what is in.
    pub(crate) fn summarize_now(&mut self, round: u64, cx: &mut Context<Self>) {
        let Some(group) = &mut self.group else { return };
        let mut stop = Vec::new();
        for runner in &mut group.runners {
            runner.queue.retain(|job| !matches!(job.target, Target::Answer { entry, .. } if entry == round));
            if runner.active.as_ref().is_some_and(|active| matches!(active.target, Target::Answer { entry, .. } if entry == round)) {
                runner.active = None;
                stop.push(runner.session.clone());
            }
        }
        if let Some(Entry::Round { answers, .. }) = group.entries.iter_mut().find(|entry| entry.id() == round) {
            for answer in answers.iter_mut().filter(|answer| answer.state.busy()) {
                answer.state = State::Skipped;
                answer.text.clear();
            }
        }
        if let Some(run) = &mut group.run { run.then_debate = false; run.summarize = true; }
        for session in stop { session.update(cx, |session, cx| session.stop(cx)); }
        self.after_group_change(cx);
    }

    pub(crate) fn retry_answer(&mut self, round: u64, index: usize, cx: &mut Context<Self>) {
        let label = self.project_label();
        let Some(group) = &mut self.group else { return };
        let Some(answer) = group.answer_mut(round, index) else { return };
        if answer.state.busy() { return; }
        *answer = Answer::queued(answer.id, answer.who.clone(), "排队中");
        let who = answer.who.clone();
        let debate = matches!(group.entry(round), Some(Entry::Round { debate: true, .. }));
        let question = group.question_before(round);
        let others: Vec<(String, String)> = if debate {
            let previous = group.entries.iter().take_while(|entry| entry.id() != round).filter_map(|entry| match entry { Entry::Round { answers, .. } => Some(answers.clone()), _ => None }).last().unwrap_or_default();
            previous.into_iter().filter(|other| other.state == State::Done && other.who.key() != who.key()).map(|other| (other.who.label(), other.text)).collect()
        } else { Vec::new() };
        if group.run.is_none() {
            let summarized = group.entries.iter().skip_while(|entry| entry.id() != round).any(|entry| matches!(entry, Entry::Summary { .. }));
            group.extension_snapshot.clone_from(&self.extension_overrides);
            group.run = Some(Run { stage: Stage::Answering { round }, then_debate: false, summarize: !summarized, rounds: vec![round] });
        }
        let effort = group.seats.iter().find(|seat| seat.who.key() == who.key()).and_then(|seat| seat.effort);
        let runner = self.runner_for(&who.key(), &who, effort, cx);
        let first = self.runner_is_new(runner, cx);
        let prompt = if debate { debate_prompt(first, label.as_deref(), &question, &others) } else { answer_prompt(first, label.as_deref(), None, &question) };
        self.enqueue(runner, Target::Answer { entry: round, index }, prompt);
        self.after_group_change(cx);
    }

    /// Another round where everyone reads the others first.
    pub(crate) fn discuss_again(&mut self, cx: &mut Context<Self>) {
        let Some(group) = &mut self.group else { return };
        if group.status() != Status::Idle {
            cx.emit(SessionEvent::Notify("这一轮还没结束".into()));
            return;
        }
        let Some(previous) = group.last_round() else { return };
        let n = group.entries.iter().filter(|entry| matches!(entry, Entry::Round { .. })).count() + 1;
        let note = group.next();
        group.entries.push(Entry::Note { id: note, icon: NoteIcon::Refresh, text: format!("你发起了第 {n} 轮：每位成员先读其他人的回答，再回应") });
        group.born.insert(note, Instant::now());
        group.extension_snapshot.clone_from(&self.extension_overrides);
        group.run = Some(Run { stage: Stage::Answering { round: previous }, then_debate: true, summarize: true, rounds: vec![previous] });
        self.start_debate(previous, cx);
        self.after_group_change(cx);
        self.sync_group_rows(true, cx);
    }

    /// Merge private replies into a new summary version.
    pub(crate) fn merge_dms(&mut self, cx: &mut Context<Self>) {
        let Some(group) = &mut self.group else { return };
        if group.status() != Status::Idle {
            cx.emit(SessionEvent::Notify("这一轮还没结束".into()));
            return;
        }
        let pending: Vec<u64> = group.pending_dms().iter().map(|dm| dm.id).collect();
        for dm in group.dms.iter_mut().filter(|dm| pending.contains(&dm.id)) { dm.merged = true; }
        let since = group.entries.iter().rposition(|entry| matches!(entry, Entry::User { .. })).unwrap_or(0);
        let rounds: Vec<u64> = group.entries[since..].iter().filter(|entry| matches!(entry, Entry::Round { .. })).map(Entry::id).collect();
        if rounds.is_empty() { return; }
        group.extension_snapshot.clone_from(&self.extension_overrides);
        group.run = Some(Run { stage: Stage::Answering { round: *rounds.last().expect("round") }, then_debate: false, summarize: true, rounds });
        self.start_summary(cx);
        self.after_group_change(cx);
    }

    /// A line in the thread that records something the user did outside it.
    pub(crate) fn push_group_note(&mut self, icon: NoteIcon, text: String, cx: &mut Context<Self>) {
        let Some(group) = &mut self.group else { return };
        let id = group.next();
        group.entries.push(Entry::Note { id, icon, text });
        group.born.insert(id, Instant::now());
        group.dirty = true;
        self.save_group(cx);
        self.sync_group_rows(true, cx);
        cx.emit(SessionEvent::Updated);
        cx.notify();
    }

    pub(crate) fn send_dm(&mut self, key: &str, text: String, cx: &mut Context<Self>) {
        let text = text.trim().to_owned();
        let label = self.project_label();
        let Some(group) = &mut self.group else { return };
        let Some(who) = group.respondents().find(|seat| seat.who.key() == key).map(|seat| seat.who.clone()) else { return };
        if text.is_empty() { return; }
        if group.run.is_none() {
            group.extension_snapshot.clone_from(&self.extension_overrides);
        }
        let at = group.entries.len();
        let mine = group.next();
        group.dms.push(Dm { id: mine, key: key.to_owned(), mine: true, text: text.clone(), state: State::Done, at, merged: false, took_ms: None, tokens: None, phase: String::new(), unseen: false });
        let reply = group.next();
        group.dms.push(Dm { id: reply, key: key.to_owned(), mine: false, text: String::new(), state: State::Queued, at, merged: false, took_ms: None, tokens: None, phase: "正在读群聊记录".into(), unseen: false });
        group.drafts.remove(key);
        let transcript = group.transcript(Some(key));
        let effort = group.seats.iter().find(|seat| seat.who.key() == key).and_then(|seat| seat.effort);
        let runner = self.runner_for(key, &who, effort, cx);
        let first = self.runner_is_new(runner, cx);
        self.enqueue(runner, Target::Dm { id: reply }, dm_prompt(first, label.as_deref(), &transcript, &text));
        self.after_group_change(cx);
    }

    /// Release member processes once nothing needs them.
    pub(crate) fn group_release(&mut self, cx: &mut Context<Self>) {
        let Some(group) = &self.group else { return };
        let idle: Vec<Entity<Session>> = group.runners.iter().filter(|runner| runner.active.is_none() && runner.queue.is_empty())
            .map(|runner| runner.session.clone()).collect();
        for session in idle { session.update(cx, |session, cx| session.release_if_idle(cx)); }
    }

    pub(crate) fn save_group(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.conversation_id() else { return };
        let Some(group) = &mut self.group else { return };
        if !group.dirty { return; }
        group.dirty = false;
        let saved = group.saved();
        let path = store::conversation_store().group_file(id);
        if let Err(error) = save(&path, &saved) {
            cx.emit(SessionEvent::Notify(format!("无法保存群聊记录：{error}").into()));
        }
    }
}

impl Group {
    /// The latest user message before `entry`.
    fn question_before(&self, entry: u64) -> String {
        let end = self.entries.iter().position(|item| item.id() == entry).unwrap_or(self.entries.len());
        self.entries[..end].iter().rev().find_map(|item| match item { Entry::User { text, .. } => Some(text.clone()), _ => None }).unwrap_or_default()
    }

    fn set_running(&mut self, target: Target, phase: &str) {
        self.dirty = true;
        match target {
            Target::Answer { entry, index } => if let Some(answer) = self.answer_mut(entry, index) {
                answer.state = State::Running;
                if answer.phase.is_empty() || answer.phase == "排队中" { answer.phase = phase.into(); }
            },
            Target::Dm { id } => if let Some(dm) = self.dms.iter_mut().find(|dm| dm.id == id) { dm.state = State::Running; },
            Target::Summary { entry } => if let Some(Entry::Summary { state, .. }) = self.entries.iter_mut().find(|item| item.id() == entry) { *state = State::Running; },
        }
    }

    fn update_running(&mut self, target: Target, text: String, phase: String) {
        match target {
            Target::Answer { entry, index } => if let Some(answer) = self.answer_mut(entry, index) {
                answer.text = text;
                answer.phase = phase;
            },
            Target::Dm { id } => if let Some(dm) = self.dms.iter_mut().find(|dm| dm.id == id) {
                if !text.is_empty() { dm.phase = "正在回答".into(); } else if phase != "正在启动" { dm.phase = phase; }
                dm.text = text;
            },
            Target::Summary { entry } => {
                if let Some(Entry::Summary { markdown, .. }) = self.entries.iter_mut().find(|item| item.id() == entry) {
                    *markdown = text;
                }
            }
        }
    }

    /// Record a finished job. Returns the member key when a private reply arrived.
    fn settle(&mut self, target: Target, state: State, text: String, error: String, took: Option<u64>, tokens: Option<u64>) -> Option<String> {
        self.dirty = true;
        match target {
            Target::Answer { entry, index } => {
                let debate = matches!(self.entry(entry), Some(Entry::Round { debate: true, .. }));
                if let Some(answer) = self.answer_mut(entry, index) {
                    if answer.state == State::Skipped || answer.state == State::Stopped { return None; }
                    let stance = if debate { explicit_stance(&text) } else { None };
                    answer.state = state;
                    answer.text = text;
                    answer.stance = stance;
                    answer.error = error;
                    answer.took_ms = took;
                    answer.tokens = tokens;
                }
                None
            }
            Target::Dm { id } => {
                let dm = self.dms.iter_mut().find(|dm| dm.id == id)?;
                dm.state = state;
                dm.text = if state == State::Done { text } else { error };
                dm.took_ms = took;
                dm.tokens = tokens;
                Some(dm.key.clone())
            }
            Target::Summary { entry } => {
                if let Some(Entry::Summary { state: summary, markdown, error: failure, .. }) = self.entries.iter_mut().find(|item| item.id() == entry) {
                    *summary = state;
                    *failure = error;
                    *markdown = text;
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who(agent: &str, model: &str) -> Who {
        Who { agent: agent.into(), provider: "p".into(), model: model.into(), name: model.into(), source: String::new() }
    }

    #[test]
    fn host_prompt_does_not_require_sections_or_json() {
        let model = who("codex", "member");
        let prompt = summary_prompt("只要一段话", &[model], &[(1, false, vec![(0, "观点 A".into())])], &[], &[]);
        assert!(prompt.contains("只要一段话") && prompt.contains("观点 A") && prompt.contains("自然的 Markdown"));
        assert!(!prompt.contains(r#""conclusion":"#));
    }

    #[test]
    fn context_titles_are_recognised_with_or_without_the_closing_marker() {
        let carry = "成员结果";
        let full = with_context(carry, "请继续");
        assert_eq!(display_text(&full), "请继续");
        assert!(is_context_title(&full));
        assert!(is_context_title("<dolina-group-context>"));
        assert!(!is_context_title("请继续"));
        assert!(!is_context_title("dolina-group-context 是什么"));
    }

    #[test]
    fn member_prompts_allow_freeform_replies_even_when_a_runner_resumes() {
        let question = "直接给一张日程表，不要开场白。";
        for first in [true, false] {
            let independent = answer_prompt(first, None, None, question);
            let debate = debate_prompt(first, None, question, &[("另一位成员".into(), "我的意见".into())]);
            let private = dm_prompt(first, None, "讨论经过", question);
            assert!(independent.contains("独立回答"));
            assert!(debate.contains("我的意见"));
            assert!(private.contains("用户单独问你"));
            for prompt in [independent, debate, private] {
                assert!(prompt.contains(question) && prompt.contains(FREE_REPLY));
                for removed in ["先给结论", "400 字", "300 字", "第一行只写"] {
                    assert!(!prompt.contains(removed));
                }
            }
        }
    }

    #[test]
    fn debate_keeps_long_markdown_and_never_strips_the_first_line() {
        let mut group = Group::empty();
        group.entries.push(Entry::Round { id: 3, n: 2, debate: true,
            answers: vec![Answer::queued(4, who("pi", "member"), "排队中")] });
        let reply = format!("【改变看法】\n\n**换个角度看**\n\n{}\n    保留缩进\n", "这是一段需要完整保留的内容。\n".repeat(80));
        let target = Target::Answer { entry: 3, index: 0 };
        assert!(reply.chars().count() > 400);
        group.update_running(target, reply.clone(), "正在回答".into());
        assert_eq!(group.round(3).unwrap()[0].text, reply);
        group.settle(target, State::Done, reply.clone(), String::new(), None, None);
        let answer = &group.round(3).unwrap()[0];
        assert_eq!(answer.stance, Some(Stance::Shift));
        assert_eq!(answer.text, reply);
        assert_eq!(explicit_stance("补充说明：测试范围要扩大"), None);
        assert!(group.transcript(None).contains(&reply));
    }

    #[test]
    fn saved_rooms_reload_with_interrupted_work_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("group.json");
        let mut group = Group::empty();
        group.seats = vec![Seat { who: who("pi", "a"), effort: Some(Effort::High) }, Seat { who: who("codex", "b"), effort: None }];
        group.host = 1;
        group.entries.push(Entry::User { id: 1, text: "问题".into(), count: 2 });
        let mut running = Answer::queued(3, who("pi", "a"), "正在思考");
        running.state = State::Running;
        let mut done = Answer::queued(4, who("codex", "b"), "");
        done.state = State::Done;
        done.text = "回答".into();
        group.entries.push(Entry::Round { id: 2, n: 1, debate: false, answers: vec![running, done] });
        group.entries.push(Entry::Summary { id: 5, v: 1, basis: String::new(), count: 1, host: who("codex", "b"), people: vec![], missing: vec![], state: State::Running, markdown: String::new(), legacy: None, error: String::new() });
        group.next_id = 6;
        save(&path, &group.saved()).unwrap();
        let restored = Group::restore(load(&path).unwrap());
        assert_eq!(restored.host, 1);
        assert_eq!(restored.seats[0].effort, Some(Effort::High));
        assert_eq!(restored.entries.len(), 2);
        let Some(Entry::Round { answers, .. }) = restored.entries.get(1) else { panic!("round") };
        assert_eq!(answers[0].state, State::Stopped);
        assert_eq!(answers[1].text, "回答");
        assert_eq!(restored.respondents().map(|seat| seat.who.model.as_str()).collect::<Vec<_>>(), ["a"]);
        assert!(restored.side_members().iter().any(|(who, prior)| who.model == "b" && *prior));
        assert_eq!(restored.next_id, 6);
    }

    #[test]
    fn one_agent_joins_once_per_model_and_the_minimum_holds() {
        let mut group = Group::empty();
        group.seats = vec![Seat { who: who("pi", "a"), effort: None }, Seat { who: who("pi", "b"), effort: None }];
        let model = ModelInfo { provider: "p".into(), id: "a".into(), name: "a".into(), ..Default::default() };
        assert_eq!(group.set_seat_model(1, AgentKind::Pi, &model).unwrap_err(), "pi · a 已在群里");
        assert!(!group.remove_seat(0));
        group.seats.push(Seat { who: who("codex", "c"), effort: None });
        group.seats.push(Seat { who: who("opencode", "d"), effort: None });
        group.host = 2;
        assert!(!group.remove_seat(2));
        assert!(group.remove_seat(0));
        assert_eq!(group.host, 1);
        assert_eq!(group.respondents().map(|seat| seat.who.model.as_str()).collect::<Vec<_>>(), ["b", "d"]);
        group.set_host(2);
        assert_eq!(group.host_who().unwrap().model, "d");
        assert_eq!(group.respondents().map(|seat| seat.who.model.as_str()).collect::<Vec<_>>(), ["b", "c"]);
    }

    #[test]
    fn summary_stream_storage_context_and_handoff_keep_the_full_reply() {
        let mut group = Group::empty();
        group.entries.push(Entry::Summary { id: 1, v: 2, basis: String::new(), count: 2, host: who("codex", "b"),
            people: vec![], missing: vec![], state: State::Running, markdown: String::new(), legacy: None, error: String::new() });
        let target = Target::Summary { entry: 1 };
        let start = "  ## 原样保留  \n";
        group.update_running(target, start.into(), String::new());
        assert_eq!(group.entry(1).unwrap().summary_markdown().unwrap(), start);

        let full = concat!("  ## 原样保留  \n\n", "| 对象 | 建议 |\n| --- | --- |\n| 导出 | 修复 |\n\n", "~~~~json\n  {\"conclusion\": \"这不是总结模板\"}\n~~~~\n");
        group.settle(target, State::Done, full.into(), String::new(), None, None);
        let snapshot = serde_json::to_value(group.saved()).unwrap();
        assert_eq!(snapshot["entries"][0]["markdown"], full);
        assert!(snapshot["entries"][0].get("data").is_none());
        let restored = Group::restore(serde_json::from_value(snapshot).unwrap());
        assert_eq!(restored.entry(1).unwrap().summary_markdown().unwrap(), full);
        let note = restored.summary_note(1, "导出少行").unwrap();
        assert!(note.starts_with("来自群聊「导出少行」的第 2 版总结（"));
        assert!(note.ends_with(full));
        assert!(restored.transcript(None).ends_with(full));
        assert!(answer_prompt(false, None, Some(full), "下一步？").contains(full));
    }

    #[test]
    fn old_structured_summary_keeps_all_saved_details_and_attribution() {
        let entry = serde_json::json!({
            "type": "summary", "id": 1, "v": 1, "basis": "基于 2 份回答", "count": 2, "state": "done",
            "host": who("pi", "host"), "people": [who("pi", "a"), who("codex", "b")], "data": {
                "conclusion": "先修",
                "agree": [["显式刷写", [0,1]]],
                "split": [{"point":"取消算不算原因？","sides":[[[1],"算"]],"call":"一起修"}],
                "steps": ["补测试"],
                "ask": ["是否保留部分文件？"]
            }
        });
        let stored: Entry = serde_json::from_value(entry.clone()).unwrap();
        let output = stored.summary_markdown().unwrap();
        for expected in ["先修","显式刷写","pi · a","Codex · b","取消算不算原因？","- 算","一起修","1. 补测试","> 是否保留部分文件？"] {
            assert!(output.contains(expected), "missing {expected} in {output}");
        }
        let saved = serde_json::to_value(stored).unwrap();
        assert_eq!(saved["data"], entry["data"]);
        assert!(!saved.as_object().unwrap().contains_key("markdown"));
    }
}
