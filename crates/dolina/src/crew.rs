//! Reusable agents and teams the user builds on the 智能体 page.
//!
//! Every save publishes a new revision. Older revisions stay in the file so a
//! team, a flow or a past run keeps the exact role it was built with.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub mod call;
pub mod development;
pub mod project;

pub const FILE: &str = "crew.json";
/// Members a single flow stage may run side by side.
pub const STAGE_MAX: usize = 3;
pub const NAME_MAX: usize = 50;
pub const TASK_MAX: usize = 1800;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Glyph { #[default] Bot, FileText, Flask, Key, Braces, Pen, Columns, Sparkle }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Hue { #[default] Blue, Violet, Teal, Orange, Green, Slate }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Access { #[default] Input, Snapshot, Inherit }

impl Access {
    pub fn label(self) -> &'static str { match self { Self::Input => "指定输入", Self::Snapshot => "项目快照", Self::Inherit => "跟随主会话" } }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tools { #[default] None, Read, Search }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scope { #[default] Personal, Project }

impl Scope {
    pub const ALL: [Self; 2] = [Self::Personal, Self::Project];
    pub fn label(self) -> &'static str { match self { Self::Personal => "个人", Self::Project => "仅当前项目" } }
}

/// How a team works when it is delegated as a whole.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum How { #[default] All, Auto, Flow }

impl How {
    pub const ALL: [Self; 3] = [Self::All, Self::Auto, Self::Flow];
    pub fn label(self) -> &'static str { match self { Self::All => "全员执行", Self::Auto => "主 Agent 选人", Self::Flow => "固定流程" } }
    pub fn hint(self) -> &'static str {
        match self {
            Self::All => "每位成员都参与，按并行上限同时开始",
            Self::Auto => "主 Agent 按任务挑选成员，也可以自己回答",
            Self::Flow => "在画布中按阶段编排顺序、条件和审批",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Role {
    pub id: String,
    pub version: u32,
    pub name: String,
    /// When the parent agent should reach for this role.
    pub desc: String,
    pub task: String,
    #[serde(default)]
    pub glyph: Glyph,
    #[serde(default)]
    pub hue: Hue,
    pub engine: String,
    /// Provider of `model`; empty means the engine picks its default model.
    #[serde(default)]
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub access: Access,
    #[serde(default)]
    pub tools: Tools,
    #[serde(default)]
    pub memory: bool,
    /// The parent agent may call this role on its own while it works.
    #[serde(default = "yes")]
    pub auto: bool,
    /// A one-off 临时找 role from the `@` menu; never saved as is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub temp: bool,
    #[serde(default)]
    pub scope: Scope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<PathBuf>,
    #[serde(default)]
    pub saved: u64,
}

impl Role {
    /// Defaults for a newly authored role. Deserialization of existing roles
    /// intentionally keeps its own defaults and never upgrades a saved grant.
    pub fn following() -> Self {
        Self { access: Access::Inherit, tools: Tools::Search, ..Self::default() }
    }

    /// Saving a temporary run creates a fresh role. Never copy a historical
    /// run's execution policy or append host instructions to the user's text.
    pub fn from_temporary(&self, text: &str) -> Self {
        Self {
            engine: self.engine.clone(), model: self.model.clone(), provider: self.provider.clone(),
            glyph: self.glyph, hue: self.hue, task: text.trim().to_owned(), auto: true,
            ..Self::following()
        }
    }

    pub fn pin(&self) -> Pin { Pin { id: self.id.clone(), version: self.version } }
    pub fn revision_name(&self) -> String { format!("{} · v{}", self.name, self.version) }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Pin {
    pub id: String,
    pub version: u32,
}

/// One member in a flow stage, with the task written for this flow.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Seat {
    pub pin: Pin,
    pub task: String,
    /// May read the draft's attachments and referenced files. The task text is always sent.
    #[serde(default)]
    pub files: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stage {
    pub seats: Vec<Seat>,
    /// Run only when the previous stage reported a risk.
    #[serde(default)]
    pub condition: bool,
    #[serde(default)]
    pub approval: bool,
    #[serde(default = "one")]
    pub repeat: u8,
    /// Pass the previous stage's conclusions in.
    #[serde(default)]
    pub share: bool,
}

fn one() -> u8 { 1 }

impl Stage {
    pub fn new(seats: Vec<Seat>) -> Self { Self { seats, condition: false, approval: false, repeat: 1, share: false } }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Team {
    pub id: String,
    pub version: u32,
    pub name: String,
    #[serde(default)]
    pub how: How,
    /// Members for 全员执行 and 主 Agent 选人. Flows keep theirs in `steps`.
    #[serde(default)]
    pub members: Vec<Pin>,
    #[serde(default)]
    pub steps: Vec<Stage>,
    pub limit: u8,
    /// Minutes the whole team may run.
    pub timeout: u16,
    #[serde(default = "yes")]
    pub partial: bool,
    #[serde(default)]
    pub saved: u64,
}

fn yes() -> bool { true }

impl Team {
    pub fn blank() -> Self {
        Self { id: new_id(), version: 0, name: String::new(), how: How::All, members: vec![], steps: vec![],
            limit: 2, timeout: 10, partial: true, saved: 0 }
    }
    /// Every member, in stage order for flows.
    pub fn pins(&self) -> Vec<Pin> {
        if self.how == How::Flow { self.steps.iter().flat_map(|stage| stage.seats.iter().map(|seat| seat.pin.clone())).collect() }
        else { self.members.clone() }
    }
    pub fn revision_name(&self) -> String { format!("{} · v{}", self.name, self.version) }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SaveError { Name, Task, Duplicate, Members, Stage, Missing, Stale }

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Name => "请填写名称。",
            Self::Task => "请填写名称和负责什么。",
            Self::Duplicate => "已有同名项，请换一个名称。",
            Self::Members => "请至少选择一位成员。",
            Self::Stage => "请给每位成员填写任务，每个阶段 1 到 3 位不同的成员。",
            Self::Missing => "有成员的这个版本已不存在。",
            Self::Stale => "已在别处保存了更新的版本，请关闭后重新打开再改。",
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Library {
    #[serde(default)]
    pub roles: Vec<Role>,
    #[serde(default)]
    pub teams: Vec<Team>,
}

/// `text` trimmed to at most `max` characters.
pub(crate) fn clip(text: &str, max: usize) -> String { text.trim().chars().take(max).collect::<String>().trim().to_owned() }

pub fn new_id() -> String { uuid::Uuid::new_v4().simple().to_string() }

fn latest<'a, T>(items: &'a [T], id: impl Fn(&T) -> &str, version: impl Fn(&T) -> u32, saved: impl Fn(&T) -> u64) -> Vec<&'a T> {
    let mut out: Vec<&T> = vec![];
    for item in items {
        match out.iter_mut().find(|seen| id(seen) == id(item)) {
            Some(seen) if version(seen) < version(item) => *seen = item,
            Some(_) => {}
            None => out.push(item),
        }
    }
    // Newest work first, like the prototype's list.
    out.sort_by(|a, b| saved(b).cmp(&saved(a)));
    out
}

impl Library {
    pub fn load(dir: &Path) -> io::Result<Self> {
        match std::fs::read(dir.join(FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut file, self)?;
        file.as_file().sync_all()?;
        file.persist(dir.join(FILE))?;
        Ok(())
    }

    /// The newest revision of each role, newest first.
    pub fn roles(&self) -> Vec<&Role> { latest(&self.roles, |r| &r.id, |r| r.version, |r| r.saved) }
    pub fn teams(&self) -> Vec<&Team> { latest(&self.teams, |t| &t.id, |t| t.version, |t| t.saved) }

    pub fn role(&self, pin: &Pin) -> Option<&Role> { self.roles.iter().find(|role| role.id == pin.id && role.version == pin.version) }
    pub fn newest_role(&self, id: &str) -> Option<&Role> { self.roles.iter().filter(|role| role.id == id).max_by_key(|role| role.version) }
    pub fn newest_team(&self, id: &str) -> Option<&Team> { self.teams.iter().filter(|team| team.id == id).max_by_key(|team| team.version) }

    /// Publishes `role` as the next revision. `role.version` must be the
    /// revision the editor started from (0 for a new role).
    pub fn publish_role(&mut self, mut role: Role, now: u64) -> Result<Role, SaveError> {
        role.name = role.name.trim().to_owned();
        if role.name.is_empty() || role.task.trim().is_empty() { return Err(SaveError::Task); }
        if self.roles().iter().any(|other| other.id != role.id && other.name == role.name) { return Err(SaveError::Duplicate); }
        let newest = self.newest_role(&role.id).map_or(0, |old| old.version);
        if newest != role.version { return Err(SaveError::Stale); }
        if role.desc.trim().is_empty() { role.desc = role.task.trim().chars().take(48).collect(); }
        if role.access == Access::Input { role.tools = Tools::None; }
        role.temp = false;
        role.version += 1;
        role.saved = now;
        self.roles.push(role.clone());
        Ok(role)
    }

    pub fn publish_team(&mut self, mut team: Team, now: u64) -> Result<Team, SaveError> {
        team.name = team.name.trim().to_owned();
        if team.name.is_empty() { return Err(SaveError::Name); }
        if self.teams().iter().any(|other| other.id != team.id && other.name == team.name) { return Err(SaveError::Duplicate); }
        match team.how {
            How::Flow => {
                team.members.clear();
                if team.steps.is_empty() { return Err(SaveError::Members); }
                for stage in &team.steps {
                    let mut ids: Vec<&str> = stage.seats.iter().map(|seat| seat.pin.id.as_str()).collect();
                    ids.sort();
                    ids.dedup();
                    if stage.seats.is_empty() || stage.seats.len() > STAGE_MAX || ids.len() != stage.seats.len()
                        || stage.seats.iter().any(|seat| seat.task.trim().is_empty()) { return Err(SaveError::Stage); }
                }
                team.steps[0].condition = false;
                team.steps[0].share = false;
            }
            How::All | How::Auto => {
                team.steps.clear();
                if team.members.is_empty() { return Err(SaveError::Members); }
            }
        }
        if team.pins().iter().any(|pin| self.role(pin).is_none()) { return Err(SaveError::Missing); }
        let newest = self.newest_team(&team.id).map_or(0, |old| old.version);
        if newest != team.version { return Err(SaveError::Stale); }
        let widest = if team.how == How::Flow { team.steps.iter().map(|stage| stage.seats.len()).max().unwrap_or(1) } else { team.members.len() };
        team.limit = team.limit.clamp(1, widest.clamp(1, 6) as u8);
        team.version += 1;
        team.saved = now;
        self.teams.push(team.clone());
        Ok(team)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(name: &str) -> Role {
        Role { id: new_id(), name: name.into(), task: "检查".into(), engine: "pi".into(), model: "m".into(), ..Default::default() }
    }

    #[test]
    fn stored_roles_never_gain_permissions_by_default() {
        let mut saved = serde_json::to_value(role("审查员")).unwrap();
        saved.as_object_mut().unwrap().remove("access");
        assert_eq!(serde_json::from_value::<Role>(saved.clone()).unwrap().access, Access::Input);
        for access in [Access::Input, Access::Snapshot, Access::Inherit] {
            saved["access"] = serde_json::to_value(access).unwrap();
            assert_eq!(serde_json::from_value::<Role>(saved.clone()).unwrap().access, access);
        }
    }

    #[test]
    fn revisions_keep_old_pins_and_reject_stale_edits() {
        let mut lib = Library::default();
        let first = lib.publish_role(role("需求审查员"), 1).unwrap();
        assert_eq!(first.version, 1);
        let mut team = Team::blank();
        team.name = "审查组".into();
        team.members = vec![first.pin()];
        let team = lib.publish_team(team, 2).unwrap();
        let mut edit = first.clone();
        edit.task = "新的指令".into();
        let second = lib.publish_role(edit.clone(), 3).unwrap();
        assert_eq!(second.version, 2);
        assert_eq!(lib.publish_role(edit, 4), Err(SaveError::Stale));
        assert_eq!(lib.roles().len(), 1);
        assert_eq!(lib.roles()[0].version, 2);
        assert_eq!(lib.role(&team.members[0]).unwrap().task, "检查");
        let dir = tempfile::tempdir().unwrap();
        lib.save(dir.path()).unwrap();
        assert_eq!(Library::load(dir.path()).unwrap(), lib);
    }

    #[test]
    fn names_and_flow_stages_are_checked() {
        let mut lib = Library::default();
        let a = lib.publish_role(role("甲"), 1).unwrap();
        assert_eq!(lib.publish_role(role("甲"), 2), Err(SaveError::Duplicate));
        let mut team = Team::blank();
        team.name = "流程".into();
        team.how = How::Flow;
        team.steps = vec![Stage::new(vec![Seat { pin: a.pin(), task: "看".into(), files: false }, Seat { pin: a.pin(), task: "看".into(), files: false }])];
        assert_eq!(lib.publish_team(team.clone(), 3), Err(SaveError::Stage));
        team.steps[0].seats.pop();
        team.steps[0].condition = true;
        team.limit = 5;
        let saved = lib.publish_team(team, 4).unwrap();
        assert!(!saved.steps[0].condition);
        assert_eq!(saved.limit, 1);
        assert_eq!(crate::crew_run::Mode::of(saved.how).label(), "固定流程");
    }

    #[test]
    fn unreadable_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), b"{oops").unwrap();
        assert!(Library::load(dir.path()).is_err());
    }
}
