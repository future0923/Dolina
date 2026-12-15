use std::{
    borrow::Cow,
    fs::File,
    io::{self, Read},
};

use agent_core::ConversationId;
use serde::{Deserialize, Serialize};

use super::*;

const VERSION: u32 = 2;
const MAX_RECORD: u64 = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Record<'a> {
    version: u32,
    conversation: ConversationId,
    id: uuid::Uuid,
    anchor: usize,
    task: Cow<'a, str>,
    revision: Cow<'a, str>,
    #[serde(default = "default_command")]
    command: Cow<'a, str>,
    #[serde(default)]
    members: Vec<MemberRecord<'a>>,
    status: Status<'a>,
}

#[derive(Serialize, Deserialize)]
struct MemberRecord<'a> {
    files: Cow<'a, [String]>,
    task: Cow<'a, str>,
    state: MemberStatus<'a>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum MemberStatus<'a> {
    Running,
    Done,
    Cancelled,
    Failed { detail: Cow<'a, str> },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Status<'a> {
    Running,
    Checking,
    Blocked,
    Failed {
        detail: Cow<'a, str>,
    },
    /// Tests failed; `command` is the record's.
    Rejected {
        diff: Cow<'a, str>,
        changed_paths: Cow<'a, [String]>,
        output: Cow<'a, str>,
        #[serde(default)]
        timed_out: bool,
    },
    Ready {
        diff: Cow<'a, str>,
        fingerprint: Cow<'a, str>,
        changed_paths: Cow<'a, [String]>,
        exported: Option<PathBuf>,
        /// Files written into the project and their hashes right after.
        #[serde(default)]
        applied: Option<Vec<(String, String)>>,
    },
}

/// Runs saved before test detection always used unittest.
fn default_command() -> Cow<'static, str> {
    Cow::Borrowed("python3 -m unittest")
}

fn path(conversation: ConversationId) -> PathBuf {
    store::conversation_store()
        .root()
        .join(conversation.to_string())
        .join("isolated-edit.json")
}

impl Run {
    pub(super) fn save(&self, conversation: ConversationId) -> io::Result<()> {
        let status = match &self.status {
            RunStatus::Blocked => Status::Blocked,
            RunStatus::Failed(detail) => Status::Failed {
                detail: Cow::Borrowed(detail.as_ref()),
            },
            RunStatus::Rejected { check, .. } => Status::Rejected {
                diff: Cow::Borrowed(check.diff()),
                changed_paths: Cow::Borrowed(check.changed_paths()),
                output: Cow::Borrowed(check.output()),
                timed_out: check.timed_out(),
            },
            RunStatus::Ready {
                patch,
                exported,
                applied,
                ..
            } => Status::Ready {
                diff: Cow::Borrowed(patch.diff()),
                fingerprint: Cow::Borrowed(patch.fingerprint()),
                changed_paths: Cow::Borrowed(patch.changed_paths()),
                exported: exported.clone(),
                applied: applied.as_ref().map(|applied| applied.hashes().to_vec()),
            },
        };
        let record = Record {
            version: VERSION,
            conversation,
            id: self.id,
            anchor: self.anchor,
            task: Cow::Borrowed(&self.task),
            revision: Cow::Borrowed(&self.revision),
            command: Cow::Borrowed(self.command()),
            members: self
                .members
                .iter()
                .map(|member| MemberRecord {
                    files: Cow::Borrowed(&member.files),
                    task: Cow::Borrowed(&member.task),
                    state: match &member.state {
                        MemberState::Done => MemberStatus::Done,
                        MemberState::Cancelled => MemberStatus::Cancelled,
                        MemberState::Failed(detail) => MemberStatus::Failed {
                            detail: Cow::Borrowed(detail.as_ref()),
                        },
                    },
                })
                .collect(),
            status,
        };
        let path = path(conversation);
        let mut staged =
            tempfile::NamedTempFile::new_in(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        serde_json::to_writer(staged.as_file_mut(), &record)?;
        if staged.as_file().metadata()?.len() > MAX_RECORD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "记录超过大小限制",
            ));
        }
        staged.as_file().sync_all()?;
        staged.persist(path)?;
        Ok(())
    }

    pub(crate) fn load(conversation: ConversationId) -> io::Result<Option<Self>> {
        let input = match File::open(path(conversation)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        input.take(MAX_RECORD + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_RECORD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "记录超过大小限制",
            ));
        }
        let record: Record<'_> = serde_json::from_slice(&bytes)?;
        if !(1..=VERSION).contains(&record.version)
            || record.conversation != conversation
            || !matches!(record.revision.len(), 40 | 64)
            || !record.revision.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "任务记录与会话不匹配",
            ));
        }
        let revision = record.revision.into_owned();
        let command = record.command.into_owned();
        let status = match record.status {
            Status::Running | Status::Checking => {
                RunStatus::Failed("上次退出时任务尚未完成。".into())
            }
            Status::Blocked => RunStatus::Blocked,
            Status::Failed { detail } => RunStatus::Failed(detail.into_owned().into()),
            Status::Rejected {
                diff,
                changed_paths,
                output,
                timed_out,
            } => {
                let check = FailedCheck::restore(
                    revision.clone(),
                    command.clone(),
                    diff.into_owned(),
                    changed_paths.into_owned(),
                    output.into_owned(),
                    timed_out,
                )
                .map_err(io::Error::other)?;
                RunStatus::rejected(check).map_err(io::Error::other)?
            }
            Status::Ready {
                diff,
                fingerprint,
                changed_paths,
                exported,
                applied,
            } => {
                let patch = ReviewedPatch::restore(
                    revision.clone(),
                    command.clone(),
                    diff.into_owned(),
                    fingerprint.into_owned(),
                    changed_paths.into_owned(),
                )
                .map_err(io::Error::other)?;
                let applied = applied
                    .map(Applied::restore)
                    .transpose()
                    .map_err(io::Error::other)?;
                RunStatus::ready(patch, exported, applied).map_err(io::Error::other)?
            }
        };
        let mut members: Vec<Member> = record
            .members
            .into_iter()
            .map(|member| Member {
                files: member.files.into_owned(),
                task: member.task.into_owned(),
                state: match member.state {
                    MemberStatus::Running => MemberState::Failed("未完成".into()),
                    MemberStatus::Done => MemberState::Done,
                    MemberStatus::Cancelled => MemberState::Cancelled,
                    MemberStatus::Failed { detail } => {
                        MemberState::Failed(detail.into_owned().into())
                    }
                },
            })
            .collect();
        if members.is_empty() {
            members.push(Member {
                files: Vec::new(),
                task: record.task.to_string(),
                state: MemberState::Done,
            });
        }
        Ok(Some(Self {
            id: record.id,
            anchor: record.anchor,
            task: record.task.into_owned(),
            revision,
            command,
            members,
            status,
        }))
    }
}
