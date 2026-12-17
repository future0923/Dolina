//! The native side receives only an opaque tag and display-safe text.
//! User preferences are local to this data directory, never to a project.
use async_channel::Sender;
use serde::{Deserialize, Serialize};
use std::{io::Write, path::Path};

#[cfg(target_os = "macos")]
#[path = "notifications/macos.rs"]
mod native;
#[cfg(target_os = "macos")]
pub(crate) use native::prepare;
#[cfg(target_os = "linux")]
#[path = "notifications/linux.rs"]
mod native;
#[cfg(target_os = "windows")]
#[path = "notifications/windows.rs"]
mod native;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Key {
    Enabled,
    Approval,
    Question,
    Failure,
    Reply,
    Team,
    Automation,
    Sound,
    Project,
}
impl Key {
    pub fn label(self) -> &'static str {
        match self {
            Self::Enabled => "桌面通知",
            Self::Approval => "需要审批",
            Self::Question => "等待回答",
            Self::Failure => "执行失败",
            Self::Reply => "回复完成",
            Self::Team => "团队任务完成",
            Self::Automation => "自动化完成",
            Self::Sound => "播放系统提示音",
            Self::Project => "在通知中显示项目名",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Preferences {
    pub enabled: bool,
    approval: bool,
    question: bool,
    failure: bool,
    reply: bool,
    team: bool,
    automation: bool,
    pub sound: bool,
    project: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            enabled: false,
            approval: true,
            question: true,
            failure: true,
            reply: true,
            team: true,
            automation: true,
            sound: false,
            project: true,
        }
    }
}
impl Preferences {
    pub fn get(&self, key: Key) -> bool {
        match key {
            Key::Enabled => self.enabled,
            Key::Approval => self.approval,
            Key::Question => self.question,
            Key::Failure => self.failure,
            Key::Reply => self.reply,
            Key::Team => self.team,
            Key::Automation => self.automation,
            Key::Sound => self.sound,
            Key::Project => self.project,
        }
    }
    pub fn toggle(&mut self, key: Key) {
        let value = match key {
            Key::Enabled => &mut self.enabled,
            Key::Approval => &mut self.approval,
            Key::Question => &mut self.question,
            Key::Failure => &mut self.failure,
            Key::Reply => &mut self.reply,
            Key::Team => &mut self.team,
            Key::Automation => &mut self.automation,
            Key::Sound => &mut self.sound,
            Key::Project => &mut self.project,
        };
        *value = !*value;
    }
    pub fn load(dir: &Path) -> Self {
        match std::fs::read(dir.join("notifications.json"))
            .and_then(|b| Ok(serde_json::from_slice(&b)?))
        {
            Ok(p) => p,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("notification preferences: {e}");
                }
                Self::default()
            }
        }
    }
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        save_local(dir, "notifications.json", self)
    }
    pub fn text(&self, key: Key, project: Option<&str>) -> String {
        match project.map(str::trim).filter(|name| {
            self.project
                && !name.is_empty()
                && !name.contains(['/', '\\'])
                && !name.chars().any(char::is_control)
        }) {
            Some(name) => format!(
                "{} · {}",
                name.chars().take(48).collect::<String>(),
                key.label()
            ),
            None => key.label().to_owned(),
        }
    }
}

pub(crate) fn save_local(dir: &Path, name: &str, value: &impl Serialize) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.as_file_mut()
        .write_all(&serde_json::to_vec_pretty(value)?)?;
    file.persist(dir.join(name))?;
    Ok(())
}

// Availability differs between native backends.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Access {
    #[default]
    Ready,
    Limited,
    Missing,
    Blocked,
    Elevated,
    Unavailable,
    Request,
    Checking,
}
impl Access {
    pub fn can_send(self) -> bool {
        matches!(self, Self::Ready | Self::Limited)
    }
    pub fn message(self) -> &'static str {
        match self {
            Self::Ready => "",
            Self::Limited => "当前桌面不支持点击跳转，请回到 Dolina 查看。",
            Self::Missing => "未检测到桌面通知服务。请检查桌面环境后重试。",
            Self::Blocked if cfg!(target_os = "macos") => {
                "macOS 已关闭 Dolina 的通知。请在系统设置中允许通知。"
            }
            Self::Blocked => "Windows 已关闭 Dolina 的通知。请在系统设置中允许通知。",
            Self::Elevated => "以管理员身份运行时无法发送通知。请用普通权限重新打开 Dolina。",
            Self::Unavailable => "当前无法发送通知，请检查系统通知设置后重试。",
            Self::Request => "请允许 Dolina 发送通知。",
            Self::Checking => "正在检查通知权限…",
        }
    }
}

pub(crate) enum Command {
    Check {
        request: bool,
    },
    Show {
        tag: String,
        body: String,
        sound: bool,
    },
    Remove(String),
    #[cfg(target_os = "macos")]
    Badge(usize),
}
pub(crate) enum Event {
    Access(Access),
    Open(String),
    #[cfg(target_os = "linux")]
    Closed(String),
}
pub(crate) fn start(events: Sender<Event>) -> Sender<Command> {
    let (tx, rx) = async_channel::unbounded();
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    native::start(rx, events);
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = rx;
        let _ = events.try_send(Event::Access(Access::Unavailable));
    }
    tx
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notification_preferences_round_trip_without_forgetting_individual_choices() {
        let dir = tempfile::tempdir().unwrap();
        let mut prefs = Preferences::load(dir.path());
        assert!(!prefs.enabled && !prefs.sound);
        for key in [
            Key::Approval,
            Key::Question,
            Key::Failure,
            Key::Reply,
            Key::Team,
            Key::Automation,
            Key::Sound,
            Key::Project,
        ] {
            let old = prefs.clone();
            prefs.toggle(key);
            assert_ne!(prefs.get(key), old.get(key));
            prefs.toggle(Key::Enabled);
            prefs.save(dir.path()).unwrap();
            prefs = Preferences::load(dir.path());
            prefs.toggle(Key::Enabled);
            prefs.toggle(key);
            assert_eq!(prefs, old);
        }
    }
    #[test]
    fn notification_privacy_never_falls_back_to_paths_or_conversation_content() {
        let mut p = Preferences::default();
        assert_eq!(p.text(Key::Reply, Some("Repo")), "Repo · 回复完成");
        for name in [
            None,
            Some("/home/private"),
            Some("C:\\src"),
            Some("x\ny"),
            Some(""),
        ] {
            assert_eq!(p.text(Key::Failure, name), "执行失败");
        }
        p.toggle(Key::Project);
        assert_eq!(p.text(Key::Question, Some("Private")), "等待回答");
    }
}
