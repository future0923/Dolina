//! Memory: what the agents know from earlier conversations, kept once for all
//! of them, the way Magpie keeps it. Each memory is one short fact with where
//! it holds (everywhere, a project, an agent), its kind, the user's tags, why
//! it holds and where it came from. Agents read and add to it through the
//! dolina-memory MCP server, new conversations open with a digest of it,
//! and the memory page lists and edits it.
//!
//! Each memory is a Markdown file under `memory/`, its fields as JSON between
//! two `---` lines. One writer at a time across processes (`edit.lock`), and a
//! file that can't be read is never written over nor removed.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::embedding::Mode;
use super::memory_stats::{self, BY_AGENT, BY_EXPIRY, BY_TIDY, BY_YOU, Day};
use super::{Library, Result, err, knowledge, read_json, valid_id, write_json, write_private};

/// The kinds of memory, in the order a digest gives them.
pub(crate) const KINDS: [&str; 7] =
    ["profile", "preference", "rule", "reference", "fact", "procedure", "episode"];
/// The MCP service name a third-party backend uses to take over memory.
pub(crate) const SERVICE: &str = "memory";
/// The kinds a new memory with no scope given holds everywhere: who the user
/// is and how they want things. The others hold in their project.
pub(crate) const GLOBAL_KINDS: [&str; 3] = ["profile", "preference", "rule"];

/// What the dolina-memory server tells an agent when it connects.
pub(crate) const INSTRUCTIONS: &str = "Memory shared by every agent the user works with. Answer general capability questions without searching history. Search when relevant to a concrete task or before asking for information the user may have provided. Save what they ask to be remembered, and preferences, rules and corrections they state; forget what they say no longer holds.";

pub(crate) const FROM_USER: &str = "user";
pub(crate) const FROM_AGENT: &str = "agent";
pub(crate) const FROM_INFERRED: &str = "inferred";

const MAX_TEXT: usize = 2000;
/// How many conversations must propose a distilled memory for it to be in use
/// without the user keeping it.
const CONFIRMS: usize = 2;
const KEEP_SOURCES: usize = 20;
const KEEP_REINFORCED: usize = 60;
/// Days until a day a memory was reinforced counts half.
const HALF_LIFE: f64 = 30.;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// How long a candidate waits to be reviewed, and how long an archived or
/// superseded memory is kept, before retention moves it on.
const KEEP_MS: u64 = 30 * DAY_MS;
/// How often searches return a procedure before it is suggested as a skill.
const SKILL_USES: u64 = 5;
/// Two project memories share this much of their words (Jaccard), each with
/// at least ALIKE_WORDS words, to count as the same thing said twice.
const ALIKE: f64 = 0.6;
const ALIKE_WORDS: usize = 6;
const MAX_DISMISSED: usize = 1000;
const MAX_DECLINED: usize = 500;
/// Reciprocal-rank fusion's constant for the word and meaning rankings.
pub(crate) const RRF_K: f64 = 20.;
/// A memory counts as meaning what was searched for at a cosine of `near`
/// or more, and WITHIN of the nearest.
pub(crate) const WITHIN: f64 = 0.15;

/// The cosine a memory must reach to count as near in meaning: Magpie's 0.30
/// for MiniLM and embedding APIs. bge-small-zh puts unrelated Chinese text
/// higher, so it needs 0.45.
pub(crate) fn near(mode: &Mode) -> f64 {
    if matches!(mode, Mode::Local) { 0.45 } else { 0.30 }
}

fn zero(value: &u64) -> bool {
    *value == 0
}

fn now() -> u64 {
    agent_core::now_ms()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MemoryStatus {
    Active,
    /// Waiting for the user to keep or drop it.
    Candidate,
    /// Set aside: out of searches and digests, kept.
    #[serde(alias = "forgotten")]
    Archived,
    /// Replaced by `superseded_by`.
    Superseded,
}

impl MemoryStatus {
    pub(crate) fn live(self) -> bool {
        matches!(self, Self::Active | Self::Candidate)
    }
}

/// Where a memory holds. Written as the library's project scopes are, so
/// memories saved before agents had their own read as they were.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum MemoryScope {
    #[default]
    All,
    Project { root: PathBuf },
    Agent { id: String },
}

impl MemoryScope {
    pub(crate) fn project(root: &Path) -> Self {
        Self::Project { root: super::canonical(root) }
    }

    /// Whether a conversation in `project` with `agent` is given memories
    /// held here.
    pub(crate) fn reaches(&self, project: Option<&Path>, agent: Option<&str>) -> bool {
        match self {
            Self::All => true,
            Self::Project { root } => project == Some(root.as_path()),
            Self::Agent { id } => agent == Some(id.as_str()),
        }
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Self::All => "所有地方".into(),
            Self::Project { root } => root
                .file_name()
                .map_or_else(|| root.display().to_string(), |name| name.to_string_lossy().into_owned()),
            Self::Agent { id } => format!("只给 {}", agent_name(id)),
        }
    }
}

/// An agent's name as the user knows it.
pub(crate) fn agent_name(id: &str) -> String {
    crate::agents::AgentKind::from_id(id)
        .map_or_else(|| id.to_owned(), |agent| agent.descriptor().label.to_owned())
}

/// Where a memory was said or found.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Source {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub environment: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub agent: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub session: String,
    /// The folder the agent worked in.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub dir: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub quote: String,
    pub at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Memory {
    pub id: String,
    pub kind: String,
    pub scope: MemoryScope,
    pub status: MemoryStatus,
    pub created: u64,
    pub updated: u64,
    pub origin: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// The reason behind a rule or preference, when one was given.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<Source>,
    /// When the user last changed it.
    #[serde(default, skip_serializing_if = "zero")]
    pub edited: u64,
    /// When a search last returned it, and how many times one did.
    #[serde(default, skip_serializing_if = "zero")]
    pub used: u64,
    #[serde(default, skip_serializing_if = "zero")]
    pub uses: u64,
    /// The local days something confirmed it: a search returned it, the same
    /// text was saved again, another conversation said it, the tidy kept it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reinforced: Vec<String>,
    /// The count it started from when days were first kept, as of `prior_at`.
    #[serde(default, skip_serializing_if = "zero")]
    pub prior: u64,
    #[serde(default, skip_serializing_if = "zero")]
    pub prior_at: u64,
    /// The library skill this procedure was made into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// Set when the user marked a recalled memory wrong in a conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recall_feedback: Option<String>,
    /// A distilled memory's quote, as kept before memories had sources.
    #[serde(default, skip_serializing)]
    quote: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
}

/// A memory the tidy never changes: the user's own, or pinned.
pub(crate) fn fixed(memory: &Memory) -> bool {
    memory.pinned || memory.origin == FROM_USER
}

pub(crate) fn kind_name(kind: &str) -> &'static str {
    match kind {
        "preference" => "偏好",
        "rule" => "规则",
        "reference" => "参考",
        "procedure" => "流程",
        "episode" => "经历",
        "profile" => "画像",
        _ => "事实",
    }
}

fn kind_rank(kind: &str) -> usize {
    KINDS.iter().position(|item| *item == kind).unwrap_or(KINDS.len())
}

/// Every memory, in every state, newest change first. A file that can't be
/// read is left out.
pub(crate) fn memories(root: &Path) -> Result<Vec<Memory>> {
    let entries = match fs::read_dir(root.join("memory")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(err(error)),
    };
    let mut items = Vec::new();
    for entry in entries.filter_map(std::result::Result::ok).take(20_000) {
        if !entry.file_type().is_ok_and(|kind| kind.is_file())
            || entry.path().extension().is_none_or(|ext| ext != "md")
            || !entry.metadata().is_ok_and(|data| data.len() <= 64 * 1024)
        {
            continue;
        }
        if let Some(item) = read_memory_file(&entry.path()) {
            items.push(item);
        }
    }
    items.sort_by(|first, second| second.updated.cmp(&first.updated).then(first.id.cmp(&second.id)));
    Ok(items)
}

// Conversation history already names the recalled records. Do not enumerate
// and parse the entire memory directory for every visible turn on every frame.
pub(crate) fn recalled(root: &Path, id: &str) -> Option<Memory> {
    if !valid_id(id) { return None; }
    let path = root.join("memory").join(format!("{id}.md"));
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 64 * 1024 { return None; }
    read_memory_file(&path)
}

fn read_memory_file(path: &Path) -> Option<Memory> {
    let contents = fs::read_to_string(path).ok()?;
    let (header, body) = contents.strip_prefix("---\n")?.split_once("\n---\n")?;
    let mut item = serde_json::from_str::<Memory>(header).ok()?;
    if path.file_stem()?.to_str()? != item.id { return None; }
    item.text = body.trim().to_owned();
    if let Some(quote) = item.quote.take() && item.sources.is_empty() {
        item.sources.push(Source { quote, at: item.created, ..Source::default() });
    }
    Some(item)
}

fn file_text(item: &Memory) -> Result<String> {
    let mut header = item.clone();
    let text = std::mem::take(&mut header.text);
    Ok(format!("---\n{}\n---\n{text}\n", serde_json::to_string(&header).map_err(err)?))
}

/// What memory keeps beside the memories themselves.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Meta {
    /// The texts (norm) of distilled memories the user deleted or archived:
    /// never proposed again.
    dismissed: Vec<String>,
    /// The suggestions the user turned down, by key.
    declined: Vec<String>,
    /// The day retention last ran.
    pruned: String,
}

struct Store {
    items: Vec<Memory>,
    meta: Meta,
    counts: Day,
}

impl Store {
    fn index(&self, id: &str) -> Option<usize> {
        self.items.iter().position(|item| item.id == id)
    }

    /// Counts a memory leaving use, by who, when it was in use.
    fn leaves(&mut self, status: MemoryStatus, by: &str) {
        if status.live() {
            self.counts.cleaned(by);
        }
    }

    /// Notes that the user threw a distilled memory away: the same text isn't
    /// proposed again.
    fn dismiss(&mut self, index: usize) {
        let item = &self.items[index];
        let text = if item.origin == FROM_INFERRED {
            norm(&item.text)
        } else if item.tags.iter().any(|tag| tag == "project-lesson") {
            lesson_key(item)
        } else {
            return;
        };
        if !self.meta.dismissed.contains(&text) {
            self.meta.dismissed.push(text);
            let excess = self.meta.dismissed.len().saturating_sub(MAX_DISMISSED);
            self.meta.dismissed.drain(..excess);
        }
    }
}

/// Runs `edit` on every memory, one writer at a time across processes, and
/// writes what it changed. An error writes nothing.
fn change<T>(root: &Path, edit: impl FnOnce(&mut Store, u64) -> Result<T>) -> Result<T> {
    let dir = root.join("memory");
    fs::create_dir_all(&dir).map_err(err)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("edit.lock"))
        .map_err(err)?;
    lock.lock().map_err(err)?;
    let items = memories(root)?;
    let before = items
        .iter()
        .map(|item| Ok((item.id.clone(), file_text(item)?)))
        .collect::<Result<HashMap<_, _>>>()?;
    let meta_path = dir.join("meta.json");
    let meta = read_json::<Meta>(&meta_path)?.unwrap_or_default();
    let mut store = Store { items, meta: meta.clone(), counts: Day::default() };
    let result = edit(&mut store, now())?;
    for item in &store.items {
        if !valid_id(&item.id) {
            return Err("无效记忆 ID".into());
        }
        let text = file_text(item)?;
        if before.get(&item.id) != Some(&text) {
            write_private(&dir.join(format!("{}.md", item.id)), text.as_bytes())?;
        }
    }
    for id in before.keys() {
        if !store.items.iter().any(|item| &item.id == id) {
            let _ = fs::remove_file(dir.join(format!("{id}.md")));
        }
    }
    if store.meta != meta {
        write_json(&meta_path, &store.meta)?;
    }
    memory_stats::count(root, &store.counts);
    Ok(result)
}

fn new_id() -> String {
    let mut hash = DefaultHasher::new();
    (now(), std::process::id(), std::thread::current().id(), rand_seed()).hash(&mut hash);
    format!("m_{:012x}", hash.finish() & 0xffff_ffff_ffff)
}

fn rand_seed() -> u64 {
    let mut seed = [0u8; 8];
    let _ = getrandom::fill(&mut seed);
    u64::from_le_bytes(seed)
}

/// A memory as a caller gives it: to save a new one, or to edit one, where a
/// field left out is left as it is.
#[derive(Clone, Debug, Default)]
pub(crate) struct Input {
    pub text: Option<String>,
    pub kind: Option<String>,
    pub scope: Option<MemoryScope>,
    pub tags: Option<Vec<String>>,
    pub why: Option<String>,
    pub status: Option<MemoryStatus>,
    pub pinned: Option<bool>,
}

/// Tags as kept: trimmed, lower case, no "#", each once, in the order given.
pub(crate) fn clean_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::<String>::new();
    for tag in tags {
        let tag = tag.trim().trim_start_matches('#').trim().to_lowercase();
        let tag = tag.split_whitespace().collect::<Vec<_>>().join("-");
        if !tag.is_empty() && tag.chars().count() <= 40 && !out.contains(&tag) {
            out.push(tag);
        }
    }
    out
}

fn apply(item: &mut Memory, input: &Input) {
    if let Some(text) = &input.text {
        item.text = text.trim().to_owned();
    }
    if let Some(kind) = &input.kind {
        item.kind = kind.trim().to_lowercase();
    }
    if let Some(scope) = &input.scope {
        item.scope = scope.clone();
    }
    if let Some(tags) = &input.tags {
        item.tags = clean_tags(tags);
    }
    if let Some(why) = &input.why {
        item.why = why.trim().to_owned();
    }
    if let Some(status) = input.status {
        item.status = status;
        if status != MemoryStatus::Superseded {
            item.superseded_by = None;
        }
        if status == MemoryStatus::Active {
            item.recall_feedback = None;
        }
    }
    if let Some(pinned) = input.pinned {
        item.pinned = pinned;
    }
}

fn check(item: &Memory) -> Result<()> {
    let length = item.text.chars().count();
    if item.text.trim().is_empty() {
        return Err("记忆需要内容".into());
    }
    if length > MAX_TEXT {
        return Err(format!("一条记忆只写一件事，最多 {MAX_TEXT} 个字，这条有 {length} 个字"));
    }
    if !KINDS.contains(&item.kind.as_str()) {
        return Err(format!("类型「{}」不是 {} 之一", item.kind, KINDS.join("、")));
    }
    match &item.scope {
        MemoryScope::Project { root } if root.as_os_str().is_empty() => Err("项目范围缺少目录".into()),
        MemoryScope::Agent { id } if id.trim().is_empty() => Err("Agent 范围缺少 Agent".into()),
        _ => Ok(()),
    }
}

/// A text as compared for sameness: case, spaces and the full stop at its
/// end left out.
pub(crate) fn norm(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    text.trim_end_matches(['.', '。', '!', '！', ' ']).to_owned()
}

/// Where a new memory of `kind` goes when no scope is given: everywhere for
/// who the user is and how they want things, else the project.
pub(crate) fn default_scope(kind: &str, project: Option<&Path>) -> MemoryScope {
    match project {
        Some(project) if !GLOBAL_KINDS.contains(&kind) => MemoryScope::project(project),
        _ => MemoryScope::All,
    }
}

/// What a save did.
pub(crate) enum Saved {
    Added(Memory),
    /// The same text was there already: it took the source, the tags it
    /// lacked and the newer kind and why.
    Merged(Memory),
    /// A distilled memory the user threw away or set aside before.
    Skipped,
}

/// Saves a memory from `origin`. A memory with the same text in the same
/// scope, not archived, is not added again. One distilled from a conversation
/// is in use once CONFIRMS conversations proposed it.
pub(crate) fn save(root: &Path, input: Input, origin: &str, source: Option<Source>) -> Result<Saved> {
    save_guarded(root, input, origin, source, || true)
}

fn lesson_key(item: &Memory) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(&item.scope).unwrap_or_default());
    hash.update([0]);
    hash.update(norm(&item.text));
    format!("lesson:{:x}", hash.finalize())
}

pub(super) fn save_guarded(root: &Path, input: Input, origin: &str, source: Option<Source>, active: impl FnOnce() -> bool) -> Result<Saved> {
    let at = now();
    let mut new = Memory {
        id: String::new(),
        kind: "fact".into(),
        scope: MemoryScope::All,
        status: MemoryStatus::Active,
        created: at,
        updated: at,
        origin: origin.into(),
        tags: vec![],
        why: String::new(),
        pinned: false,
        sources: vec![],
        edited: if origin == FROM_USER { at } else { 0 },
        used: 0,
        uses: 0,
        reinforced: vec![],
        prior: 0,
        prior_at: 0,
        skill: None,
        superseded_by: None,
        recall_feedback: None,
        quote: None,
        text: String::new(),
    };
    apply(&mut new, &input);
    check(&new)?;
    if let Some(mut source) = source {
        if source.at == 0 {
            source.at = at;
        }
        new.sources.push(source);
    }
    change(root, |store, at| {
        if !active() { return Err("本轮任务已结束".into()); }
        let text = norm(&new.text);
        let lesson = new.tags.iter().any(|t| t == "project-lesson");
        if (origin == FROM_INFERRED || lesson)
            && ((origin == FROM_INFERRED && store.meta.dismissed.contains(&text))
                || (lesson && store.meta.dismissed.contains(&lesson_key(&new)))
                || store.items.iter().any(|item| {
                    item.scope == new.scope
                        && matches!(item.status, MemoryStatus::Archived | MemoryStatus::Superseded)
                        && norm(&item.text) == text
                }))
        {
            return Ok(Saved::Skipped);
        }
        let same = store.items.iter().position(|item| {
            item.scope == new.scope && item.status.live() && norm(&item.text) == text
        });
        let Some(index) = same else {
            new.id = new_id();
            while store.index(&new.id).is_some() {
                new.id = new_id();
            }
            store.counts.created(origin);
            store.items.push(new.clone());
            return Ok(Saved::Added(new));
        };
        let old = &mut store.items[index];
        for tag in &new.tags {
            if !old.tags.contains(tag) {
                old.tags.push(tag.clone());
            }
        }
        if !old.pinned && old.origin != FROM_USER {
            old.kind = new.kind.clone();
            if !new.why.is_empty() {
                old.why = new.why.clone();
            }
        }
        if old.status == MemoryStatus::Candidate && new.status == MemoryStatus::Active {
            old.status = MemoryStatus::Active;
        }
        let mut again = false;
        if origin == FROM_INFERRED && old.origin == FROM_INFERRED {
            // A conversation read again proposes what it did before: one
            // source a conversation, so it confirms nothing by itself.
            let had = new.sources.len();
            new.sources.retain(|source| !from_session(&old.sources, source));
            again = had > 0 && new.sources.is_empty();
        }
        if !again {
            reinforce(old, at);
        }
        old.sources.extend(new.sources.drain(..));
        let excess = old.sources.len().saturating_sub(KEEP_SOURCES);
        old.sources.drain(..excess);
        if origin == FROM_INFERRED
            && old.origin == FROM_INFERRED
            && old.status == MemoryStatus::Candidate
            && sessions(&old.sources) >= CONFIRMS
        {
            old.status = MemoryStatus::Active;
        }
        old.updated = at;
        if origin == FROM_USER {
            old.edited = at;
        }
        let merged = old.clone();
        store.counts.updated += 1;
        Ok(Saved::Merged(merged))
    })
}

fn from_session(sources: &[Source], source: &Source) -> bool {
    !source.session.is_empty()
        && sources.iter().any(|other| other.agent == source.agent && other.session == source.session)
}

fn sessions(sources: &[Source]) -> usize {
    sources
        .iter()
        .filter(|source| !source.session.is_empty())
        .map(|source| (&source.agent, &source.session))
        .collect::<BTreeSet<_>>()
        .len()
}

/// Changes the memory with `id`. A change by the user makes it the user's:
/// what is distilled or saved later never changes it.
pub(crate) fn edit(root: &Path, id: &str, input: Input, by_user: bool) -> Result<Memory> {
    change(root, |store, at| {
        let index = store.index(id).ok_or("这条记忆已不存在")?;
        edit_in(store, index, &input, by_user, at)?;
        Ok(store.items[index].clone())
    })
}

fn edit_in(store: &mut Store, index: usize, input: &Input, by_user: bool, at: u64) -> Result<()> {
    let old = store.items[index].clone();
    let mut new = old.clone();
    apply(&mut new, input);
    check(&new)?;
    if by_user && new.status == MemoryStatus::Archived && old.status != MemoryStatus::Archived {
        store.dismiss(index);
    }
    if by_user && (input.text.is_some() || input.kind.is_some() || input.scope.is_some() || input.why.is_some()) {
        new.origin = FROM_USER.into();
    }
    if !new.status.live() {
        store.leaves(old.status, if by_user { BY_YOU } else { BY_AGENT });
    }
    if new.text != old.text
        || new.kind != old.kind
        || new.scope != old.scope
        || new.why != old.why
        || new.pinned != old.pinned
        || new.tags != old.tags
    {
        store.counts.updated += 1;
    }
    new.updated = at;
    if by_user {
        new.edited = at;
    }
    store.items[index] = new;
    Ok(())
}

/// Gives the user's status to the memories with `ids` in one write, as
/// editing them one by one would. Returns how many changed.
pub(crate) fn set_status(root: &Path, status: MemoryStatus, ids: &[String]) -> Result<usize> {
    let picked = ids.iter().collect::<BTreeSet<_>>();
    change(root, |store, at| {
        let mut changed = 0;
        for index in 0..store.items.len() {
            if picked.contains(&store.items[index].id) {
                edit_in(store, index, &Input { status: Some(status), ..Input::default() }, true, at)?;
                changed += 1;
            }
        }
        if changed == 0 {
            return Err("这些记忆已不存在".into());
        }
        Ok(changed)
    })
}

/// Deletes the memories with `ids` for good.
pub(crate) fn remove(root: &Path, ids: &[String]) -> Result<()> {
    let picked = ids.iter().collect::<BTreeSet<_>>();
    change(root, |store, _| {
        let mut index = 0;
        let mut removed = 0;
        while index < store.items.len() {
            if picked.contains(&store.items[index].id) {
                let status = store.items[index].status;
                store.leaves(status, BY_YOU);
                store.dismiss(index);
                store.items.remove(index);
                removed += 1;
            } else {
                index += 1;
            }
        }
        if removed == 0 {
            return Err("这些记忆已不存在".into());
        }
        Ok(())
    })
}

/// Sets the memory with `id` aside for an agent: out of searches and
/// digests, kept for the user to look at.
pub(crate) fn forget(root: &Path, id: &str) -> Result<Memory> {
    edit(root, id, Input { status: Some(MemoryStatus::Archived), ..Input::default() }, false)
}

/// Marks a memory a conversation recalled as wrong: it waits for the user to
/// review it again.
pub(crate) fn flag_recall(root: &Path, project: &Path, recalled: &Memory) -> Result<()> {
    change(root, |store, at| {
        let index = store
            .items
            .iter()
            .position(|item| {
                item.id == recalled.id
                    && item.text == recalled.text
                    && item.status.live()
                    && item.scope.reaches(Some(project), item_agent(&item.scope))
            })
            .ok_or("这条记忆已变更，请到记忆设置查看")?;
        if store.items[index].recall_feedback.is_some() {
            return Ok(());
        }
        let status = store.items[index].status;
        store.leaves(status, BY_YOU);
        let item = &mut store.items[index];
        item.status = MemoryStatus::Candidate;
        item.updated = at;
        item.recall_feedback = Some("用户在对话引用中标为不对".into());
        store.counts.updated += 1;
        Ok(())
    })
}

fn item_agent(scope: &MemoryScope) -> Option<&str> {
    match scope {
        MemoryScope::Agent { id } => Some(id),
        _ => None,
    }
}

fn local_day(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|at| at.with_timezone(&chrono::Local).date_naive().to_string())
        .unwrap_or_default()
}

/// Notes that a memory was confirmed at `at`: its day joins `reinforced`
/// once. One returned by searches before days were kept starts from that
/// count.
fn reinforce(item: &mut Memory, at: u64) {
    if item.reinforced.is_empty() && item.prior == 0 && item.uses > 0 {
        item.prior = item.uses.min(KEEP_REINFORCED as u64);
        item.prior_at = item.used;
    }
    add_days(&mut item.reinforced, [local_day(at)]);
}

fn add_days(days: &mut Vec<String>, more: impl IntoIterator<Item = String>) {
    for day in more {
        if !day.is_empty() && !days.contains(&day) {
            days.push(day);
        }
    }
    days.sort();
    let excess = days.len().saturating_sub(KEEP_REINFORCED);
    days.drain(..excess);
}

fn prior_of(item: &Memory) -> (u64, u64) {
    if item.reinforced.is_empty() && item.prior == 0 {
        (item.uses.min(KEEP_REINFORCED as u64), item.used)
    } else {
        (item.prior, item.prior_at)
    }
}

/// Gives `into` what `from` was reinforced and used, as a merge or a
/// promotion keeps one memory for several.
fn pass_on(into: &mut Memory, from: &Memory) {
    let (into_prior, into_at) = prior_of(into);
    let (from_prior, from_at) = prior_of(from);
    into.prior = (into_prior + from_prior).min(KEEP_REINFORCED as u64);
    into.prior_at = if into.prior == 0 { 0 } else { into_at.max(from_at) };
    add_days(&mut into.reinforced, from.reinforced.iter().cloned());
    into.used = into.used.max(from.used);
    into.uses += from.uses;
}

/// What a day reinforced counts at `at`: 1 that day, half after HALF_LIFE days.
fn weigh(day_ms: u64, at: u64) -> f64 {
    let age = at.saturating_sub(day_ms) as f64 / DAY_MS as f64;
    (-age / HALF_LIFE).exp2()
}

/// How strongly a memory is held at `at`: each day it was reinforced, and
/// the day it last changed, plus the count it started from.
pub(crate) fn strength(item: &Memory, at: u64) -> f64 {
    let changed = local_day(item.updated);
    let mut total = 0.;
    let mut seen = false;
    for day in &item.reinforced {
        let Some(start) = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d")
            .ok()
            .and_then(|date| date.and_hms_opt(0, 0, 0))
            .and_then(|time| time.and_local_timezone(chrono::Local).earliest())
        else {
            continue;
        };
        total += weigh(start.timestamp_millis() as u64, at);
        seen = seen || *day == changed;
    }
    if !seen && item.updated > 0 {
        total += weigh(item.updated, at);
    }
    let (prior, prior_at) = prior_of(item);
    if prior > 0 {
        total += prior as f64 * weigh(prior_at, at);
    }
    total
}

/// Notes that a search returned the memories with `ids`, at most once a
/// minute each so a busy agent doesn't rewrite them on every search.
fn touch(root: &Path, ids: &[String]) {
    let at = now();
    let stale = |item: &Memory| ids.contains(&item.id) && at.saturating_sub(item.used) > 60_000;
    if !memories(root).is_ok_and(|items| items.iter().any(stale)) {
        return;
    }
    let _ = change(root, |store, at| {
        for item in store.items.iter_mut().filter(|item| stale(item)) {
            reinforce(item, at);
            item.used = at;
            item.uses += 1;
        }
        Ok(())
    });
}

fn cjk(ch: char) -> bool {
    matches!(ch,
        '\u{3005}' | '\u{3007}' | '\u{3021}'..='\u{3029}' | '\u{3038}'..='\u{303b}'
        | '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{1100}'..='\u{11ff}'
        | '\u{3130}'..='\u{318f}' | '\u{ac00}'..='\u{d7af}' | '\u{20000}'..='\u{3134f}')
}

/// The words of a text as searched: letters and digits in lower case, and a
/// run of Chinese, Japanese or Korean characters as each character and each
/// pair of them, since those are written without spaces.
pub(crate) fn words(text: &str) -> Vec<String> {
    fn flush_cjk(run: &mut Vec<char>, out: &mut Vec<String>) {
        for index in 0..run.len() {
            out.push(run[index].to_string());
            if index + 1 < run.len() {
                out.push(run[index..index + 2].iter().collect());
            }
        }
        run.clear();
    }
    let mut out = Vec::new();
    let mut word = String::new();
    let mut run = Vec::new();
    for ch in text.chars() {
        if cjk(ch) {
            if !word.is_empty() {
                out.push(std::mem::take(&mut word));
            }
            run.push(ch);
        } else if ch.is_alphanumeric() {
            flush_cjk(&mut run, &mut out);
            word.extend(ch.to_lowercase());
        } else {
            if !word.is_empty() {
                out.push(std::mem::take(&mut word));
            }
            flush_cjk(&mut run, &mut out);
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    flush_cjk(&mut run, &mut out);
    out
}

/// Scores each document holding words of `query`, best first: every word
/// counted by how rare it is among the documents, times the share of the
/// query's words it holds, and 2 more for a document holding the whole query.
pub(crate) fn word_scores(documents: &[(Vec<String>, String)], query: &str) -> Vec<(usize, f64)> {
    let wanted = words(query);
    if wanted.is_empty() {
        return vec![];
    }
    let mut df = HashMap::<&str, usize>::new();
    let sets = documents
        .iter()
        .map(|(words, _)| words.iter().map(String::as_str).collect::<BTreeSet<_>>())
        .collect::<Vec<_>>();
    for set in &sets {
        for word in set {
            *df.entry(word).or_default() += 1;
        }
    }
    let whole = norm(query);
    let count = documents.len() as f64;
    sets.iter()
        .enumerate()
        .filter_map(|(index, set)| {
            let mut score = 0.;
            let mut matched = 0;
            for word in &wanted {
                if set.contains(word.as_str()) {
                    matched += 1;
                    score += 1. + ((count + 1.) / (df[word.as_str()] as f64 + 1.)).ln();
                }
            }
            if matched == 0 {
                return None;
            }
            // most of the words, not one common one, make a match
            score *= matched as f64 / wanted.len() as f64;
            if norm(&documents[index].1).contains(&whole) {
                score += 2.;
            }
            Some((index, score))
        })
        .collect()
}

/// A memory a search found, with how well it matched.
#[derive(Clone)]
pub(crate) struct Hit {
    pub memory: Memory,
    pub score: f64,
}

fn boost(item: &Memory, score: f64) -> f64 {
    let pinned = if item.pinned { 1.2 } else { 1. };
    let own = if item.scope == MemoryScope::All { 1. } else { 1.1 };
    score * pinned * own
}

fn listed(mut pool: Vec<Memory>) -> Vec<Hit> {
    pool.sort_by(|first, second| {
        second
            .pinned
            .cmp(&first.pinned)
            .then(kind_rank(&first.kind).cmp(&kind_rank(&second.kind)))
            .then(second.updated.cmp(&first.updated))
    });
    pool.into_iter().map(|memory| Hit { memory, score: 0. }).collect()
}

/// The memories of `pool` matching `text`, best first: by their words, and
/// with `sims` (each memory's cosine to the text, when search by meaning is
/// on) those near in meaning too, the two rankings fused. With no text, the
/// pool listed by pin, kind and newest change.
pub(crate) fn rank(pool: Vec<Memory>, text: &str, sims: Option<(&[f64], f64)>) -> Vec<Hit> {
    if text.trim().is_empty() {
        return listed(pool);
    }
    let documents = pool
        .iter()
        .map(|item| {
            let haystack = format!("{} {} {} {}", item.text, item.why, item.tags.join(" "), item.kind);
            (words(&haystack), item.text.clone())
        })
        .collect::<Vec<_>>();
    let mut by_words = word_scores(&documents, text)
        .into_iter()
        .map(|(index, score)| (index, (boost(&pool[index], score) * 100.).round() / 100.))
        .collect::<Vec<_>>();
    by_words.sort_by(|first, second| {
        second.1.total_cmp(&first.1).then(pool[second.0].updated.cmp(&pool[first.0].updated))
    });
    let Some((sims, near)) = sims else {
        return by_words
            .into_iter()
            .map(|(index, score)| Hit { memory: pool[index].clone(), score })
            .collect();
    };
    let bar = sims.iter().fold(near, |bar, sim| bar.max(sim - WITHIN));
    let mut by_meaning = (0..pool.len()).filter(|index| sims[*index] >= bar).collect::<Vec<_>>();
    by_meaning.sort_by(|first, second| {
        sims[*second].total_cmp(&sims[*first]).then(pool[*second].updated.cmp(&pool[*first].updated))
    });
    let mut scores = BTreeMap::<usize, f64>::new();
    for (rank, (index, _)) in by_words.iter().enumerate() {
        *scores.entry(*index).or_default() += 1. / (RRF_K + rank as f64 + 1.);
    }
    for (rank, index) in by_meaning.iter().enumerate() {
        *scores.entry(*index).or_default() += 1. / (RRF_K + rank as f64 + 1.);
    }
    let mut fused = scores
        .into_iter()
        .map(|(index, score)| (index, (boost(&pool[index], score) * RRF_K * 100.).round() / 100.))
        .collect::<Vec<_>>();
    fused.sort_by(|first, second| {
        second
            .1
            .total_cmp(&first.1)
            .then(sims[second.0].total_cmp(&sims[first.0]))
            .then(pool[second.0].updated.cmp(&pool[first.0].updated))
            .then(pool[first.0].id.cmp(&pool[second.0].id))
    });
    fused.into_iter().map(|(index, score)| Hit { memory: pool[index].clone(), score }).collect()
}

/// Who asks: the project its conversation works in and the agent.
#[derive(Clone, Debug, Default)]
pub(crate) struct Caller {
    pub project: Option<PathBuf>,
    pub agent: Option<String>,
}

impl Caller {
    /// The scopes a search with `which` looks in.
    pub(crate) fn scopes(&self, which: &str) -> Result<Vec<MemoryScope>> {
        let project = self.project.as_deref().map(MemoryScope::project);
        match which.trim().to_lowercase().as_str() {
            "" | "all" => {
                let mut out = vec![MemoryScope::All];
                out.extend(project);
                out.extend(self.agent.clone().map(|id| MemoryScope::Agent { id }));
                Ok(out)
            }
            "global" => Ok(vec![MemoryScope::All]),
            "project" => project.map(|scope| vec![scope]).ok_or_else(no_project),
            other => Err(format!("scope \"{other}\" isn't all, project or global")),
        }
    }

    /// Where a search looked, the last line of its answer.
    pub(crate) fn looked_in(&self, scopes: &[MemoryScope]) -> String {
        let places = scopes
            .iter()
            .map(|scope| match scope {
                MemoryScope::All => "everywhere".to_owned(),
                MemoryScope::Project { root } => format!("project {}", root.display()),
                MemoryScope::Agent { id } => format!("agent {id}"),
            })
            .collect::<Vec<_>>();
        format!("(looked in: {})", places.join(", "))
    }
}

fn no_project() -> String {
    "This conversation has no project folder, so it can't keep or search memories for one: use scope global".into()
}

/// What an agent's memory_search asks for.
#[derive(Clone, Debug, Default)]
pub(crate) struct Query {
    pub text: String,
    pub scopes: Vec<MemoryScope>,
    pub kind: Option<String>,
    pub tags: Vec<String>,
    pub limit: usize,
}

/// Each memory of `pool`'s cosine to `text`, when search by meaning is on
/// and the model answers; None searches by words alone.
fn similarities(root: &Path, mode: &Mode, text: &str, pool: &[Memory]) -> Option<Vec<f64>> {
    if !mode.enabled() || pool.is_empty() {
        return None;
    }
    let texts = pool
        .iter()
        .map(|item| if item.why.is_empty() { item.text.clone() } else { format!("{}\n{}", item.text, item.why) })
        .collect::<Vec<_>>();
    let vectors = knowledge::memory_vectors(root, mode, text, &texts)
        .inspect_err(|error| log::debug!("searching memory by words alone: {error}"))
        .ok()?;
    let (query, rest) = vectors.split_first()?;
    Some(
        rest.iter()
            .map(|vector| {
                if vector.len() != query.len() {
                    return -1.;
                }
                query.iter().zip(vector).map(|(a, b)| f64::from(*a) * f64::from(*b)).sum()
            })
            .collect(),
    )
}

/// An agent's search: the memories in use matching `query`, best first,
/// noted as used and counted.
pub(crate) fn search(root: &Path, query: &Query) -> Result<Vec<Hit>> {
    let library = Library::load(root)?;
    if !library.memory {
        return Ok(vec![]);
    }
    let tags = clean_tags(&query.tags);
    // Listing regular memories must not implicitly recall project history.
    let include_lessons = !query.text.trim().is_empty() || tags.iter().any(|t| t == "project-lesson");
    let pool = memories(root)?
        .into_iter()
        .filter(|item| {
            item.status == MemoryStatus::Active
                && (include_lessons || !item.tags.iter().any(|t| t == "project-lesson"))
                && (query.scopes.is_empty() || query.scopes.contains(&item.scope))
                && query.kind.as_ref().is_none_or(|kind| *kind == item.kind)
                && tags.iter().all(|tag| item.tags.contains(tag))
        })
        .collect::<Vec<_>>();
    let limit = if query.limit == 0 { 10 } else { query.limit.min(50) };
    let text = query.text.chars().take(500).collect::<String>();
    let sims = (!text.trim().is_empty())
        .then(|| similarities(root, &library.embedding, &text, &pool))
        .flatten();
    let mut hits = rank(pool, &text, sims.as_deref().map(|sims| (sims, near(&library.embedding))));
    hits.truncate(limit);
    if !text.trim().is_empty() {
        touch(root, &hits.iter().map(|hit| hit.memory.id.clone()).collect::<Vec<_>>());
        memory_stats::count(
            root,
            &Day {
                searches: 1,
                found: u64::from(!hits.is_empty()),
                recalled: hits.len() as u64,
                ..Day::default()
            },
        );
    }
    Ok(hits)
}

/// The memory page's search: by words, not counted and not noted as used.
pub(crate) fn find(pool: Vec<Memory>, text: &str) -> Vec<Memory> {
    rank(pool, text, None).into_iter().map(|hit| hit.memory).collect()
}

fn stamp(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|at| at.with_timezone(&chrono::Local).format("%Y-%m-%dT%H:%M%:z").to_string())
        .unwrap_or_default()
}

/// A memory's text with its line breaks kept, each line after the first led
/// by `pad`, so it stays one item of a list.
fn indented(text: &str, pad: &str) -> String {
    text.trim()
        .replace("\r\n", "\n")
        .split('\n')
        .enumerate()
        .map(|(index, line)| {
            let line = line.trim_end();
            if index > 0 && !line.is_empty() { format!("{pad}{line}") } else { line.to_owned() }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One memory as an agent reads it: its id, kind, where it holds, tags, text
/// and why.
pub(crate) fn line(item: &Memory, caller: &Caller) -> String {
    let place = match &item.scope {
        MemoryScope::All => "everywhere".to_owned(),
        MemoryScope::Agent { id } => format!("only for you ({id})"),
        MemoryScope::Project { root } if caller.project.as_deref().map(super::canonical).as_ref() == Some(root) => {
            format!("this project ({})", root.display())
        }
        MemoryScope::Project { root } => format!("project {}", root.display()),
    };
    let mut out = format!("[{}] {}, {place}", item.id, item.kind);
    if !item.tags.is_empty() {
        out.push_str(&format!(", #{}", item.tags.join(" #")));
    }
    if item.pinned {
        out.push_str(", pinned");
    }
    out.push_str(&format!(", {}: {}", stamp(item.updated), indented(&item.text, "  ")));
    if !item.why.is_empty() {
        out.push_str(&format!(" (why: {})", one_line(&item.why)));
    }
    out
}

/// The memory ids a memory_search answer named, in order.
pub(crate) fn ids_in(answer: &str) -> Vec<String> {
    answer
        .lines()
        .filter_map(|line| line.strip_prefix('[')?.split_once(']').map(|(id, _)| id.to_owned()))
        .filter(|id| valid_id(id))
        .collect()
}

const KIND_TITLES: [&str; 7] = [
    "About the user",
    "Preferences",
    "Rules",
    "References",
    "Facts",
    "How things are done",
    "Recent decisions",
];

/// How long, in characters, a digest may be under its header, and what each
/// part was held to on its own.
const ALL_BUDGET: usize = 8000;
const GLOBAL_BUDGET: usize = 4000;
const PROJECT_BUDGET: usize = 1500;
const AGENT_BUDGET: usize = 1000;

const DIGEST_HEAD: &str = "## Memory\n\nWhat is known from earlier conversations with the user. Follow it unless the user says otherwise now. The project's own instruction files (AGENTS.md and the like) and docs come first: where a memory disagrees with them, follow the project's files and tell the user which memory is out of date. A rule or fact of one project belongs in that project's files; memory keeps what holds for the user across projects. This is a summary: more is remembered than it holds. When a memory_search tool is at hand (it may be listed only through your tool search), use it for relevant context on a concrete task or before asking for information already provided. Skip history for general capability questions. Save what they ask to be remembered with memory_save.\n\n";

/// The memories in use, the most worth a place in a digest first: pinned,
/// then by kind, then the most strongly held, then the latest changed.
fn ranked(items: Vec<Memory>, at: u64) -> Vec<Memory> {
    let mut pool = items
        .into_iter()
        .filter(|item| item.status == MemoryStatus::Active)
        .map(|item| (strength(&item, at), item))
        .collect::<Vec<_>>();
    pool.sort_by(|(first_strength, first), (second_strength, second)| {
        second
            .pinned
            .cmp(&first.pinned)
            .then(kind_rank(&first.kind).cmp(&kind_rank(&second.kind)))
            .then(second_strength.total_cmp(first_strength))
            .then(second.updated.cmp(&first.updated))
            .then(first.id.cmp(&second.id))
    });
    pool.into_iter().map(|(_, item)| item).collect()
}

fn part_head(scope: &MemoryScope) -> String {
    match scope {
        MemoryScope::All => String::new(),
        MemoryScope::Agent { .. } => "Only for you:\n".into(),
        MemoryScope::Project { root } => format!("When working in {}:\n", root.display()),
    }
}

fn compose(parts: &BTreeMap<MemoryScope, BTreeMap<usize, Vec<String>>>) -> Vec<String> {
    parts
        .iter()
        .filter_map(|(scope, kinds)| {
            let blocks = kinds
                .iter()
                .filter(|(_, lines)| !lines.is_empty())
                .map(|(kind, lines)| format!("{}:\n{}", KIND_TITLES[*kind], lines.join("\n")))
                .collect::<Vec<_>>();
            (!blocks.is_empty()).then(|| format!("{}{}", part_head(scope), blocks.join("\n\n")))
        })
        .collect()
}

/// The digest a new conversation in `project` with `agent` opens with: the
/// global memories, the agent's own, then the project's, by kind, the most
/// worth a place first, each kept whole within the budget.
pub(crate) fn digest(root: &Path, project: Option<&Path>, agent: Option<&str>) -> Result<Option<String>> {
    let library = Library::load(root)?;
    let pool = ranked(memories(root)?, now())
        .into_iter()
        .filter(|item| item.scope.reaches(project, agent))
        // Work history is delivered as untrusted project context with a
        // freshness check, never as an unconditional system instruction.
        .filter(|item| !item.tags.iter().any(|tag| tag=="project-lesson"))
        .collect::<Vec<_>>();
    let scopes = pool.iter().map(|item| &item.scope).collect::<BTreeSet<_>>();
    let budget = scopes
        .iter()
        .map(|scope| match scope {
            MemoryScope::All => GLOBAL_BUDGET,
            MemoryScope::Project { .. } => PROJECT_BUDGET,
            MemoryScope::Agent { .. } => AGENT_BUDGET,
        })
        .sum::<usize>()
        .min(ALL_BUDGET);
    let mut parts = BTreeMap::<MemoryScope, BTreeMap<usize, Vec<String>>>::new();
    for item in &pool {
        let mut entry = format!("- {}", indented(&item.text, "  "));
        if library.memory_digest_why && !item.why.is_empty() {
            entry.push_str(&format!(" (why: {})", one_line(&item.why)));
        }
        if entry.chars().count() + 1 > budget {
            continue;
        }
        let lines = parts.entry(item.scope.clone()).or_default().entry(kind_rank(&item.kind)).or_default();
        lines.push(entry);
        if compose(&parts).join("\n\n").chars().count() > budget {
            parts.get_mut(&item.scope).and_then(|kinds| kinds.get_mut(&kind_rank(&item.kind))).map(Vec::pop);
        }
    }
    let text = compose(&parts).join("\n\n");
    Ok((!text.is_empty()).then(|| format!("{DIGEST_HEAD}{text}")))
}

/// Applies retention: a candidate left as it was for 30 days is archived, an
/// archived or superseded memory left so for 30 more is removed. What the
/// user wrote or pinned is never removed.
pub(crate) fn prune(root: &Path) -> Result<(usize, usize)> {
    change(root, |store, at| {
        let cut = at.saturating_sub(KEEP_MS);
        let (mut archived, mut removed) = (0, 0);
        let mut index = 0;
        while index < store.items.len() {
            let item = &store.items[index];
            if fixed(item) || item.updated >= cut {
                index += 1;
                continue;
            }
            match item.status {
                MemoryStatus::Candidate => {
                    store.leaves(MemoryStatus::Candidate, BY_EXPIRY);
                    let item = &mut store.items[index];
                    item.status = MemoryStatus::Archived;
                    item.updated = at;
                    archived += 1;
                    index += 1;
                }
                MemoryStatus::Archived | MemoryStatus::Superseded => {
                    store.dismiss(index);
                    store.items.remove(index);
                    removed += 1;
                }
                MemoryStatus::Active => index += 1,
            }
        }
        Ok((archived, removed))
    })
}

/// What a suggestion would do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Promote {
    /// Hold everywhere: learned in two or more projects.
    Global,
    /// Become a skill: a procedure searches return often.
    Skill,
}

#[derive(Clone, Debug)]
pub(crate) struct Suggestion {
    pub key: String,
    pub to: Promote,
    /// The memories it is about, the one kept first.
    pub ids: Vec<String>,
    pub text: String,
    pub projects: Vec<String>,
    pub uses: u64,
}

/// Which memory stays when several saying the same are made one: the user's
/// own or pinned, then the most used, then the latest changed.
fn kept_first(first: &Memory, second: &Memory) -> std::cmp::Ordering {
    fixed(second)
        .cmp(&fixed(first))
        .then(second.uses.cmp(&first.uses))
        .then(second.updated.cmp(&first.updated))
        .then(first.id.cmp(&second.id))
}

static ALIKE_MEMO: Mutex<Option<(u64, Vec<usize>)>> = Mutex::new(None);

/// The group of each project memory of `pool`: those saying the same in
/// different projects share one, by the same text or alike words.
fn alike_groups(pool: &[&Memory]) -> Vec<usize> {
    let mut hash = DefaultHasher::new();
    for item in pool {
        (&item.id, &item.scope, &item.text).hash(&mut hash);
    }
    let key = hash.finish();
    if let Ok(memo) = ALIKE_MEMO.lock()
        && let Some((memo_key, groups)) = memo.as_ref()
        && *memo_key == key
        && groups.len() == pool.len()
    {
        return groups.clone();
    }
    let mut up = (0..pool.len()).collect::<Vec<_>>();
    fn root_of(up: &mut [usize], mut index: usize) -> usize {
        while up[index] != index {
            up[index] = up[up[index]];
            index = up[index];
        }
        index
    }
    let sets = pool
        .iter()
        .map(|item| words(&item.text).into_iter().collect::<BTreeSet<_>>())
        .collect::<Vec<_>>();
    let texts = pool.iter().map(|item| norm(&item.text)).collect::<Vec<_>>();
    for first in 0..pool.len() {
        for second in first + 1..pool.len() {
            if pool[first].scope == pool[second].scope {
                continue;
            }
            let same = texts[first] == texts[second] || {
                let (a, b) = (&sets[first], &sets[second]);
                let shared = a.intersection(b).count();
                a.len() >= ALIKE_WORDS
                    && b.len() >= ALIKE_WORDS
                    && shared > 0
                    && shared as f64 >= ALIKE * (a.len() + b.len() - shared) as f64
            };
            if same {
                let (a, b) = (root_of(&mut up, first), root_of(&mut up, second));
                up[b] = a;
            }
        }
    }
    let groups = (0..pool.len()).map(|index| root_of(&mut up, index)).collect::<Vec<_>>();
    if let Ok(mut memo) = ALIKE_MEMO.lock() {
        *memo = Some((key, groups.clone()));
    }
    groups
}

fn project_name(path: &Path) -> String {
    MemoryScope::Project { root: path.to_owned() }.label()
}

/// What memory suggests now, none the user turned down: project memories
/// that say the same in two or more projects, to hold everywhere; and
/// procedures searches returned five times or more, to become a skill.
pub(crate) fn suggestions(root: &Path, items: &[Memory]) -> Vec<Suggestion> {
    let declined = read_json::<Meta>(&root.join("memory/meta.json")).ok().flatten().unwrap_or_default().declined;
    let pool = items
        .iter()
        .filter(|item| item.status == MemoryStatus::Active && matches!(item.scope, MemoryScope::Project { .. }))
        .take(2000)
        .collect::<Vec<_>>();
    let mut groups = BTreeMap::<usize, Vec<&Memory>>::new();
    for (index, group) in alike_groups(&pool).into_iter().enumerate() {
        groups.entry(group).or_default().push(pool[index]);
    }
    let mut out = Vec::new();
    for mut members in groups.into_values() {
        let mut projects = BTreeSet::new();
        for item in &members {
            if let MemoryScope::Project { root } = &item.scope {
                projects.insert(root.clone());
            }
            for source in &item.sources {
                if !source.dir.is_empty() {
                    projects.insert(super::canonical(Path::new(&source.dir)));
                }
            }
        }
        if projects.len() < 2 {
            continue;
        }
        members.sort_by(|first, second| kept_first(first, second));
        let mut ids = members.iter().map(|item| item.id.clone()).collect::<Vec<_>>();
        let text = members[0].text.clone();
        let projects = projects.iter().map(|path| project_name(path)).collect();
        ids.sort();
        let key = format!("global:{}", ids.join(","));
        ids.sort_by_key(|id| members.iter().position(|item| &item.id == id));
        out.push(Suggestion { key, to: Promote::Global, ids, text, projects, uses: 0 });
    }
    out.sort_by(|first, second| first.key.cmp(&second.key));
    let mut skills = items
        .iter()
        .filter(|item| {
            item.status == MemoryStatus::Active
                && item.kind == "procedure"
                && item.skill.is_none()
                && item.uses >= SKILL_USES
        })
        .map(|item| Suggestion {
            key: format!("skill:{}", item.id),
            to: Promote::Skill,
            ids: vec![item.id.clone()],
            text: item.text.clone(),
            projects: vec![],
            uses: item.uses,
        })
        .collect::<Vec<_>>();
    skills.sort_by(|first, second| second.uses.cmp(&first.uses));
    out.extend(skills);
    out.retain(|suggestion| !declined.contains(&suggestion.key));
    out
}

/// Turns a suggestion down: it isn't made again.
pub(crate) fn decline(root: &Path, key: &str) -> Result<()> {
    change(root, |store, _| {
        if !store.meta.declined.iter().any(|item| item == key) {
            store.meta.declined.push(key.into());
            let excess = store.meta.declined.len().saturating_sub(MAX_DECLINED);
            store.meta.declined.drain(..excess);
        }
        Ok(())
    })
}

/// Makes the project memories with `ids` one global memory: the one kept
/// first holds everywhere from now, carrying the others' tags and sources,
/// and the others are superseded by it.
pub(crate) fn promote(root: &Path, ids: &[String]) -> Result<Memory> {
    change(root, |store, at| {
        let mut members = Vec::new();
        for id in ids {
            let index = store
                .index(id)
                .filter(|index| {
                    let item = &store.items[*index];
                    item.status == MemoryStatus::Active && matches!(item.scope, MemoryScope::Project { .. })
                })
                .ok_or("这条建议已经不成立了")?;
            members.push(index);
        }
        members.sort_by(|first, second| kept_first(&store.items[*first], &store.items[*second]));
        let first_text = norm(&store.items[members[0]].text);
        if let Some(global) = store.items.iter().position(|item| {
            item.scope == MemoryScope::All && item.status.live() && norm(&item.text) == first_text
        }) {
            store.items[global].status = MemoryStatus::Active;
            members.insert(0, global);
        }
        let kept = members[0];
        store.items[kept].scope = MemoryScope::All;
        for &other in &members[1..] {
            let from = store.items[other].clone();
            let into = &mut store.items[kept];
            for tag in &from.tags {
                if !into.tags.contains(tag) {
                    into.tags.push(tag.clone());
                }
            }
            into.sources.extend(from.sources.iter().cloned());
            let excess = into.sources.len().saturating_sub(KEEP_SOURCES);
            into.sources.drain(..excess);
            pass_on(into, &from);
            into.pinned |= from.pinned;
            let kept_id = into.id.clone();
            let item = &mut store.items[other];
            item.status = MemoryStatus::Superseded;
            item.superseded_by = Some(kept_id);
            item.updated = at;
            item.edited = at;
        }
        let into = &mut store.items[kept];
        into.updated = at;
        into.edited = at;
        store.counts.updated += 1;
        Ok(store.items[kept].clone())
    })
}

/// Makes the procedure with `id` a library skill: written as a SKILL.md and
/// added to the library, the memory archived since the skill holds it now.
pub(crate) fn make_skill(root: &Path, id: &str) -> Result<String> {
    let item = memories(root)?.into_iter().find(|item| item.id == id).ok_or("这条记忆已不存在")?;
    let name = format!("memory-{}", item.id.trim_start_matches("m_").replace('_', "-"));
    let title = item.text.lines().next().unwrap_or_default().chars().take(120).collect::<String>();
    let mut body = format!("---\nname: {name}\ndescription: {}\n---\n\n# {title}\n\n{}\n", one_line(&title), item.text);
    if !item.why.is_empty() {
        body.push_str(&format!("\nWhy: {}\n", item.why));
    }
    let dir = root.join("library/memory-skills").join(&name);
    write_private(&dir.join("SKILL.md"), body.as_bytes())?;
    let (scope, agents) = match &item.scope {
        MemoryScope::Project { root } => (super::Scope::Project { root: root.clone() }, None),
        MemoryScope::Agent { id } => (super::Scope::All, Some(BTreeSet::from([id.clone()]))),
        MemoryScope::All => (super::Scope::All, None),
    };
    super::catalog::add_skill_for(root, &dir, false, scope, agents)?;
    change(root, |store, at| {
        let index = store.index(id).ok_or("这条记忆已不存在")?;
        let status = store.items[index].status;
        store.leaves(status, BY_YOU);
        let item = &mut store.items[index];
        item.skill = Some(name.clone());
        item.status = MemoryStatus::Archived;
        item.updated = at;
        item.edited = at;
        Ok(())
    })?;
    Ok(name)
}

/// One thing a tidy did, with what it takes to undo it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Change {
    /// "merge": `ids` were superseded by `into`; "aside": `ids` were archived.
    pub action: String,
    pub into: String,
    /// The state `into` had before a merge made it the one kept.
    pub into_was: Option<MemoryStatus>,
    pub ids: Vec<String>,
    pub was: Vec<MemoryStatus>,
    pub text: String,
    pub why: String,
    /// `into` before the merge and as the merge left it, so undo takes back
    /// only what the merge gave it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<Memory>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Memory>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct TidyRun {
    pub day: String,
    pub at: u64,
    pub merged: usize,
    pub archived: usize,
    pub changes: Vec<Change>,
    pub undone: bool,
}

pub(crate) fn last_tidy(root: &Path) -> Option<TidyRun> {
    read_json(&root.join("memory/tidy.json")).ok().flatten()
}

/// The nightly pass: memories in one scope that say the same thing are
/// merged into the one kept first, and distilled candidates nobody reviewed
/// for 30 days are set aside. What the user wrote and what is pinned is
/// never changed, only merged into. Every change is recorded to be undone.
pub(crate) fn tidy(root: &Path) -> Result<TidyRun> {
    let run = change(root, |store, at| {
        let mut run = TidyRun { day: chrono::Local::now().date_naive().to_string(), at, ..TidyRun::default() };
        let mut groups = BTreeMap::<(MemoryScope, String), Vec<usize>>::new();
        for (index, item) in store.items.iter().enumerate() {
            if item.status.live() {
                groups.entry((item.scope.clone(), norm(&item.text))).or_default().push(index);
            }
        }
        for mut members in groups.into_values().filter(|members| members.len() > 1) {
            if members.iter().filter(|index| fixed(&store.items[**index])).count() > 1 {
                continue;
            }
            members.sort_by(|first, second| kept_first(&store.items[*first], &store.items[*second]));
            let kept = members[0];
            let snapshot = |item: &Memory| Some(Memory { text: String::new(), ..item.clone() });
            let mut change = Change {
                action: "merge".into(),
                into: store.items[kept].id.clone(),
                into_was: Some(store.items[kept].status),
                text: store.items[kept].text.clone(),
                before: snapshot(&store.items[kept]),
                ..Change::default()
            };
            for &other in &members[1..] {
                let from = store.items[other].clone();
                change.ids.push(from.id.clone());
                change.was.push(from.status);
                store.leaves(from.status, BY_TIDY);
                let into = &mut store.items[kept];
                if from.status == MemoryStatus::Active {
                    into.status = MemoryStatus::Active;
                }
                if into.why.is_empty() {
                    into.why = from.why.clone();
                }
                for tag in &from.tags {
                    if !into.tags.contains(tag) {
                        into.tags.push(tag.clone());
                    }
                }
                into.sources.extend(from.sources.iter().cloned());
                into.sources.sort_by_key(|source| source.at);
                let excess = into.sources.len().saturating_sub(KEEP_SOURCES);
                into.sources.drain(..excess);
                pass_on(into, &from);
                let into_id = into.id.clone();
                let item = &mut store.items[other];
                item.status = MemoryStatus::Superseded;
                item.superseded_by = Some(into_id);
                item.updated = at;
                run.merged += 1;
            }
            reinforce(&mut store.items[kept], at);
            store.counts.updated += 1;
            change.after = snapshot(&store.items[kept]);
            run.changes.push(change);
        }
        let before = at.saturating_sub(KEEP_MS);
        for index in 0..store.items.len() {
            let item = &store.items[index];
            if item.status == MemoryStatus::Candidate && item.origin == FROM_INFERRED && !fixed(item) && item.updated < before {
                run.changes.push(Change {
                    action: "aside".into(),
                    ids: vec![item.id.clone()],
                    was: vec![item.status],
                    text: item.text.clone(),
                    why: "unreviewed".into(),
                    ..Change::default()
                });
                store.leaves(MemoryStatus::Candidate, BY_TIDY);
                let item = &mut store.items[index];
                item.status = MemoryStatus::Archived;
                item.updated = at;
                run.archived += 1;
            }
        }
        Ok(run)
    })?;
    write_json(&root.join("memory/tidy.json"), &run)?;
    Ok(run)
}

/// Undoes the last tidy: each memory it superseded or set aside, and still
/// left so, goes back to the state it had, and each it kept gives back what
/// the merge gave it. Returns how many came back.
pub(crate) fn untidy(root: &Path) -> Result<usize> {
    let mut run = last_tidy(root).filter(|run| !run.undone).ok_or("没有可以撤销的整理")?;
    let since = run.at;
    let restored = change(root, |store, at| {
        let mut restored = 0;
        for change in run.changes.iter().rev() {
            for (id, was) in change.ids.iter().zip(&change.was) {
                let Some(index) = store.index(id) else { continue };
                let item = &mut store.items[index];
                let merged = change.action == "merge"
                    && item.status == MemoryStatus::Superseded
                    && item.superseded_by.as_deref() == Some(change.into.as_str());
                let aside = change.action == "aside" && item.status == MemoryStatus::Archived;
                if merged || aside {
                    item.status = *was;
                    item.superseded_by = None;
                    item.updated = at;
                    restored += 1;
                }
            }
            let Some(index) = store.index(&change.into) else { continue };
            let item = &mut store.items[index];
            if let (Some(before), Some(after)) = (&change.before, &change.after) {
                take_back(item, before, after, since);
                item.updated = at;
            } else if let Some(was) = change.into_was {
                item.status = was;
            }
        }
        Ok(restored)
    })?;
    run.undone = true;
    write_json(&root.join("memory/tidy.json"), &run)?;
    Ok(restored)
}

/// Takes back from `item` what a merge changed from `before` to `after`.
/// What changed on it since, by the user or by use, stays.
fn take_back(item: &mut Memory, before: &Memory, after: &Memory, since: u64) {
    if item.status == after.status {
        item.status = before.status;
    }
    if item.why == after.why {
        item.why.clone_from(&before.why);
    }
    item.tags.retain(|tag| before.tags.contains(tag) || !after.tags.contains(tag));
    item.sources.retain(|source| before.sources.contains(source) || !after.sources.contains(source));
    for source in &before.sources {
        if !after.sources.contains(source) && !item.sources.contains(source) {
            item.sources.push(source.clone());
        }
    }
    item.sources.sort_by_key(|source| source.at);
    let excess = item.sources.len().saturating_sub(KEEP_SOURCES);
    item.sources.drain(..excess);
    item.uses = item.uses.saturating_sub(after.uses.saturating_sub(before.uses));
    if item.used == after.used {
        item.used = before.used;
    }
    if (item.prior, item.prior_at) == (after.prior, after.prior_at) {
        (item.prior, item.prior_at) = (before.prior, before.prior_at);
    }
    let used_since = (item.used > since).then(|| local_day(item.used));
    item.reinforced.retain(|day| {
        before.reinforced.contains(day) || !after.reinforced.contains(day) || used_since.as_ref() == Some(day)
    });
    add_days(
        &mut item.reinforced,
        before.reinforced.iter().filter(|day| !after.reinforced.contains(day)).cloned(),
    );
}

/// Retention once a day, and the tidy once a night after 23:00 while it is on.
pub(crate) fn daily(root: &Path) -> Result<()> {
    use chrono::Timelike as _;
    let library = Library::load(root)?;
    if !library.memory {
        return Ok(());
    }
    let now = chrono::Local::now();
    let day = now.date_naive().to_string();
    let meta = read_json::<Meta>(&root.join("memory/meta.json"))?.unwrap_or_default();
    if meta.pruned != day {
        prune(root)?;
        change(root, |store, _| {
            store.meta.pruned = day.clone();
            Ok(())
        })?;
    }
    if library.memory_tidy && now.hour() >= 23 && last_tidy(root).is_none_or(|run| run.day != day) {
        tidy(root)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(text: &str, kind: &str, scope: MemoryScope) -> Input {
        Input { text: Some(text.into()), kind: Some(kind.into()), scope: Some(scope), ..Input::default() }
    }

    fn session(id: &str) -> Source {
        Source { agent: "codex".into(), session: id.into(), quote: "原话".into(), ..Source::default() }
    }

    #[test]
    fn words_split_cjk_into_characters_and_pairs() {
        assert_eq!(words("软件发版 Tuesday!"), ["软", "软件", "件", "件发", "发", "发版", "版", "tuesday"]);
        assert_eq!(words("v2.1 用 pnpm"), ["v2", "1", "用", "pnpm"]);
    }

    #[test]
    fn a_question_missing_a_character_still_finds_the_memory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (text, kind) in [("软件每周二发布", "fact"), ("植物需要定期浇水", "fact"), ("回复用中文", "preference")] {
            save(root, input(text, kind, MemoryScope::All), FROM_USER, None).unwrap();
        }
        let pool = memories(root).unwrap();
        let found = find(pool.clone(), "软件每周什么时候发");
        assert_eq!(found[0].text, "软件每周二发布");
        assert!(find(pool, "海洋潮汐").is_empty());
    }

    #[test]
    fn saving_again_merges_and_a_second_conversation_confirms() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let candidate = |text: &str| Input { status: Some(MemoryStatus::Candidate), ..input(text, "preference", MemoryScope::All) };
        assert!(matches!(save(root, candidate("以后都用 pnpm"), FROM_INFERRED, Some(session("a"))).unwrap(), Saved::Added(_)));
        // The same conversation read again confirms nothing.
        let Saved::Merged(again) = save(root, candidate("以后都用 pnpm。"), FROM_INFERRED, Some(session("a"))).unwrap() else { panic!() };
        assert_eq!((again.status, again.sources.len()), (MemoryStatus::Candidate, 1));
        let Saved::Merged(confirmed) = save(root, candidate("以后都用 pnpm"), FROM_INFERRED, Some(session("b"))).unwrap() else { panic!() };
        assert_eq!((confirmed.status, confirmed.sources.len()), (MemoryStatus::Active, 2));
        assert_eq!(memories(root).unwrap().len(), 1);
        // Thrown away by the user, it isn't proposed again.
        remove(root, &[confirmed.id]).unwrap();
        assert!(matches!(save(root, candidate("以后都用 pnpm"), FROM_INFERRED, Some(session("c"))).unwrap(), Saved::Skipped));
        assert!(matches!(save(root, candidate("以后都用 pnpm"), FROM_AGENT, None).unwrap(), Saved::Added(_)));
    }

    #[test]
    fn old_memory_files_read_with_sources_and_archived() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("memory")).unwrap();
        fs::write(
            root.join("memory/m_old1.md"),
            "---\n{\"id\":\"m_old1\",\"kind\":\"rule\",\"scope\":{\"kind\":\"project\",\"root\":\"/tmp/p\"},\"status\":\"forgotten\",\"created\":5,\"updated\":6,\"origin\":\"inferred\",\"quote\":\"别用 npm\"}\n---\n用 pnpm\n",
        )
        .unwrap();
        let item = memories(root).unwrap().remove(0);
        assert_eq!(item.status, MemoryStatus::Archived);
        assert_eq!(recalled(root, "m_old1").unwrap().text, item.text);
        assert!(recalled(root, "../memory/m_old1").is_none());
        assert!(recalled(root, "missing").is_none());
        fs::copy(root.join("memory/m_old1.md"), root.join("memory/wrong.md")).unwrap();
        assert!(recalled(root, "wrong").is_none());
        assert_eq!(item.sources[0].quote, "别用 npm");
        assert_eq!(item.scope, MemoryScope::Project { root: "/tmp/p".into() });
    }

    #[test]
    fn digest_follows_kind_order_budget_and_reach() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let project = dir.path().join("p");
        fs::create_dir_all(&project).unwrap();
        save(root, input("事实一", "fact", MemoryScope::project(&project)), FROM_USER, None).unwrap();
        save(root, Input { why: Some("说过".into()), ..input("回复用中文", "preference", MemoryScope::All) }, FROM_USER, None).unwrap();
        save(root, input("只给 pi", "rule", MemoryScope::Agent { id: "pi".into() }), FROM_USER, None).unwrap();
        save(root, input("别的项目", "fact", MemoryScope::project(root)), FROM_USER, None).unwrap();
        let text = digest(root, Some(&super::super::canonical(&project)), Some("codex")).unwrap().unwrap();
        assert!(text.starts_with("## Memory"));
        assert!(text.contains("Preferences:\n- 回复用中文 (why: 说过)"));
        assert!(text.contains("When working in"));
        assert!(text.find("回复用中文").unwrap() < text.find("事实一").unwrap());
        assert!(!text.contains("只给 pi") && !text.contains("别的项目"));
        for index in 0..400 {
            save(root, input(&format!("很长的一条偏好记忆，编号 {index}，用来撑满预算"), "preference", MemoryScope::All), FROM_USER, None).unwrap();
        }
        let text = digest(root, None, None).unwrap().unwrap();
        assert!(text.chars().count() <= DIGEST_HEAD.chars().count() + GLOBAL_BUDGET);
    }

    #[test]
    fn tidy_merges_and_undo_restores() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let first = save(root, input("发布前先跑测试", "procedure", MemoryScope::All), FROM_AGENT, None).unwrap();
        let Saved::Added(first) = first else { panic!() };
        // A second copy can only appear from another computer or an old version: write it directly.
        let mut copy = first.clone();
        copy.id = "m_copy".into();
        copy.text = "发布前先跑测试。".into();
        copy.updated -= 10;
        fs::write(root.join("memory/m_copy.md"), file_text(&copy).unwrap()).unwrap();
        let run = tidy(root).unwrap();
        assert_eq!(run.merged, 1);
        let status = |id: &str| memories(root).unwrap().into_iter().find(|item| item.id == id).unwrap().status;
        assert_eq!(status("m_copy"), MemoryStatus::Superseded);
        assert_eq!(untidy(root).unwrap(), 1);
        assert_eq!(status("m_copy"), MemoryStatus::Active);
        assert!(untidy(root).is_err());
    }

    #[test]
    fn undo_tidy_takes_back_what_the_merge_gave_and_keeps_later_edits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let tagged = Input { tags: Some(vec!["release".into()]), ..input("发布前先跑测试", "procedure", MemoryScope::All) };
        let Saved::Added(mut kept) = save(root, tagged, FROM_AGENT, Some(session("a"))).unwrap() else { panic!() };
        kept.uses = 5;
        kept.used = kept.updated - 1_000;
        kept.reinforced = vec!["2026-01-01".into()];
        fs::write(root.join(format!("memory/{}.md", kept.id)), file_text(&kept).unwrap()).unwrap();
        let mut copy = kept.clone();
        copy.id = "m_copy".into();
        copy.text = "发布前先跑测试。".into();
        copy.updated -= 10;
        copy.uses = 2;
        copy.used = kept.updated;
        copy.tags = vec!["ci".into()];
        copy.why = "上次漏测".into();
        copy.sources = vec![Source { session: "b".into(), at: kept.updated + 1, ..session("b") }];
        copy.reinforced = vec!["2026-01-02".into()];
        fs::write(root.join("memory/m_copy.md"), file_text(&copy).unwrap()).unwrap();
        let find = |id: &str| memories(root).unwrap().into_iter().find(|item| item.id == id).unwrap();
        let before = find(&kept.id);

        assert_eq!(tidy(root).unwrap().merged, 1);
        let merged = find(&kept.id);
        assert_eq!(merged.tags, ["release", "ci"]);
        assert_eq!((merged.uses, merged.why.as_str(), merged.sources.len()), (7, "上次漏测", 2));
        assert!(merged.reinforced.contains(&"2026-01-02".to_owned()));

        let edited = Input { tags: Some(vec!["release".into(), "ci".into(), "mine".into()]), why: Some("我自己写的".into()), ..Input::default() };
        edit(root, &kept.id, edited, true).unwrap();
        assert_eq!(untidy(root).unwrap(), 1);
        let back = find(&kept.id);
        assert_eq!(back.tags, ["release", "mine"]);
        assert_eq!(back.why, "我自己写的");
        assert_eq!(back.sources, before.sources);
        assert_eq!((back.uses, back.used, back.prior, back.prior_at), (before.uses, before.used, before.prior, before.prior_at));
        assert_eq!(back.reinforced, before.reinforced);
        assert_eq!((back.status, find("m_copy").status), (MemoryStatus::Active, MemoryStatus::Active));
    }

    #[test]
    fn agent_memory_made_a_skill_reaches_only_that_agent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let project = tempfile::tempdir().unwrap();
        let project = project.path().canonicalize().unwrap();
        let only_pi = input("发版前先跑 pi 的冒烟测试", "procedure", MemoryScope::Agent { id: "pi".into() });
        let Saved::Added(item) = save(root, only_pi, FROM_USER, None).unwrap() else { panic!() };
        let name = make_skill(root, &item.id).unwrap();
        let skill = Library::load(root).unwrap().skills.into_iter().find(|skill| skill.name == name).unwrap();
        assert_eq!(skill.agents, Some(BTreeSet::from(["pi".to_owned()])));
        let staged = |agent: &str| {
            let (set, _stage) = super::super::resolve(root, &project, agent, false, false, &super::super::Overrides::default(), agent, &[]).unwrap();
            set.skill_instructions.is_some_and(|text| text.contains(&name))
        };
        assert!(staged("pi"));
        assert!(!staged("codex"));
    }

    #[test]
    fn suggestions_find_memories_learned_in_two_projects() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        save(root, input("改完代码先跑相关测试再交给用户", "procedure", MemoryScope::project(&a)), FROM_AGENT, None).unwrap();
        save(root, input("改完代码先跑相关测试再交给用户。", "procedure", MemoryScope::project(&b)), FROM_AGENT, None).unwrap();
        let items = memories(root).unwrap();
        let found = suggestions(root, &items);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].to, Promote::Global);
        let kept = promote(root, &found[0].ids).unwrap();
        assert_eq!(kept.scope, MemoryScope::All);
        assert!(suggestions(root, &memories(root).unwrap()).is_empty());
    }
}
