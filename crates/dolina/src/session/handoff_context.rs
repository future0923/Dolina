//! One snapshot per completed phase. Only this projection of visible rows can
//! reach the handoff prompt, Markdown fallback and read-only history tool.
mod continuation;
pub(super) use continuation::{returning, shared_phase};
mod reader;
mod selection;

use super::{HANDOFF_MARKER, Session};
use agent_core::{ItemKind, QuestionAnswer, ToolStatus, UserMessage};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{fmt::Write as _, path::Path, sync::LazyLock};

pub(crate) use reader::{SERVER, Source, TOOL, descriptor};
pub(super) use selection::Budget;

const HEADER: &str = "<!-- dolina-item ";
const USER: &str = "用户";
const AGENT: &str = "Agent";
const PLAN: &str = "任务计划";
const QUESTION: &str = "问答";
const ACTIVITY: &str = "执行记录";
const SWITCH: &str = "交接";
const LEGACY: &str = "旧版对话";

#[derive(Debug)]
struct Entry {
    stage: usize,
    kind: &'static str,
    text: String,
}

pub(super) fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn archive_prefix(note: &str) -> String {
    format!("# Dolina 交接记录\n\n## 本次交接说明\n\n{note}\n\n## 之前的对话（按时间顺序）\n\n")
}

// Length framing makes Markdown headings, code fences and pasted metadata in
// user messages unambiguous. No sidecar index to lose on a crash.
fn encode(note: &str, entries: &[Entry]) -> String {
    let mut out = archive_prefix(note);
    for entry in entries {
        let _ = writeln!(
            out,
            "{HEADER}{} {} {} -->",
            entry.stage,
            entry.kind,
            entry.text.len()
        );
        let _ = writeln!(out, "### {}\n\n{}\n", entry.kind, entry.text);
    }
    out
}

fn decode(archive: &str, note: &str) -> Option<Vec<Entry>> {
    let mut data = archive.strip_prefix(&archive_prefix(note))?;
    if !data.is_empty() && !data.starts_with(HEADER) {
        return Some(vec![Entry {
            stage: 1,
            kind: LEGACY,
            text: redact(data),
        }]);
    }
    let mut entries = vec![];
    while !data.is_empty() {
        let (frame, rest) = data.strip_prefix(HEADER)?.split_once(" -->\n")?;
        let mut fields = frame.split(' ');
        let stage = fields.next()?.parse().ok()?;
        let name = fields.next()?;
        let kind = [USER, AGENT, PLAN, QUESTION, ACTIVITY, SWITCH, LEGACY]
            .into_iter()
            .find(|k| *k == name)?;
        let len: usize = fields.next()?.parse().ok()?;
        let body = rest.strip_prefix(&format!("### {kind}\n\n"))?;
        entries.push(Entry {
            stage,
            kind,
            text: body.get(..len)?.to_owned(),
        });
        data = body.get(len..)?.strip_prefix("\n\n")?;
    }
    Some(entries)
}

// Mask assignments and authentication headers without dropping the surrounding
// discussion (e.g. "support password reset"). Never export arbitrary tool input.
pub(super) fn redact(text: &str) -> String {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?im)-----BEGIN [^\n]*PRIVATE KEY-----[\s\S]*?(?:-----END [^\n]*PRIVATE KEY-----|\z)",
            r#"|\b(?:authorization|cookie|set-cookie)["']?\s*:[^\r\n]*|\bbearer\s+[^\s",]+"#,
            r"|\b(?:sk-|ghp_|github_pat_)[a-zA-Z0-9_-]{12,}",
            r#"|(?:[\w-]*(?:password|passwd|api[_ -]?key|token|secret)|密码|密钥|令牌)["']?\s*[:=]\s*"#,
            r#"(?:"[^"\n]*"|'[^'\n]*'|[^\s,;]+)"#,
        )).unwrap()
    });
    SECRET.replace_all(text, "[凭据已隐藏]").into_owned()
}

fn evidence(tool: &agent_core::Tool) -> Option<String> {
    if tool.kind == Some(agent_core::ToolKind::Think) {
        return None;
    }
    let status = match tool.status {
        ToolStatus::Done => "已结束",
        ToolStatus::Failed => "失败",
        ToolStatus::Denied => "已拒绝",
        ToolStatus::Stopped => "已停止",
        ToolStatus::AwaitingApproval => "未获批准",
        ToolStatus::Pending | ToolStatus::Running => "结果未确认，先核对再操作",
    };
    let mut text = format!("{} · {status}", tool.name);
    if tool.name.ends_with(TOOL)
        || tool.name.starts_with("dolina_thread_read(")
        || tool.input["tool"] == TOOL
    {
        // Re-exporting our own read results would recursively multiply history.
        return Some(text);
    }
    if let Some(name) = tool.input["tool"].as_str() {
        let _ = write!(text, " · {name}");
    }
    if let Some(approval) = &tool.approval {
        let status = match approval {
            agent_core::ApprovalOutcome::Allowed { .. } => "曾同意，仅限旧阶段",
            agent_core::ApprovalOutcome::Denied { .. } => "已拒绝",
            agent_core::ApprovalOutcome::Cancelled => "已取消",
        };
        let _ = write!(text, "\n审批：{status}");
    }
    let command = crate::timeline::command_of(tool);
    if !command.is_empty() {
        let _ = write!(text, "\n命令：{command}");
    }
    if let Some(code) = tool.input["exitCode"]
        .as_i64()
        .or_else(|| tool.input["exit_code"].as_i64())
    {
        let _ = write!(text, "\n退出码：{code}");
    }
    let mut paths = std::collections::BTreeSet::new();
    paths.extend(tool.locations.iter().map(|l| l.path.as_path()));
    paths.extend(tool.diffs.iter().map(|d| d.path.as_path()));
    if let Some(path) = tool.input["path"]
        .as_str()
        .or_else(|| tool.input["file_path"].as_str())
    {
        paths.insert(Path::new(path));
    }
    if let Some(values) = tool.input["paths"].as_array() {
        paths.extend(values.iter().filter_map(|v| v.as_str()).map(Path::new));
    }
    for path in paths {
        let _ = write!(text, "\n文件：{}", path.display());
    }
    if tool.name.ends_with("task_checkpoint") || tool.input["tool"] == "task_checkpoint" {
        let args = tool.input.get("arguments").unwrap_or(&tool.input);
        for field in [
            "attempt",
            "evidence",
            "verification",
            "remaining",
            "next",
            "plan",
        ] {
            if let Some(value) = args.get(field) {
                let _ = write!(text, "\n{field}：{value}");
            }
        }
    }
    if !tool.output.is_empty() {
        let _ = write!(text, "\n{}", tool.output);
    }
    Some(text)
}

fn project(kind: &ItemKind) -> Option<(&'static str, String)> {
    match kind {
        ItemKind::User { text } => {
            let text =
                crate::group::display_text(crate::extensions::knowledge::split_context(text).0);
            Some((
                USER,
                agent_pi::display_skill_prompt(text).unwrap_or_else(|| text.to_owned()),
            ))
        }
        ItemKind::Assistant { text, .. } if !text.is_empty() => Some((AGENT, text.clone())),
        ItemKind::Question(q) => {
            let answer = match &q.answer {
                Some(QuestionAnswer::Chosen(value) | QuestionAnswer::Entered(value)) => value,
                Some(QuestionAnswer::Confirmed(true)) => "是",
                Some(QuestionAnswer::Confirmed(false)) => "否",
                _ => "未回答",
            };
            Some((
                QUESTION,
                format!(
                    "{}\n{}\n用户回答：{answer}",
                    q.title,
                    q.message.as_deref().unwrap_or("")
                ),
            ))
        }
        ItemKind::Todos(todos) if !todos.is_empty() => Some((
            PLAN,
            todos
                .iter()
                .map(|t| format!("{:?} {}", t.status, t.text))
                .collect::<Vec<_>>()
                .join("\n"),
        )),
        ItemKind::Tool(tool) => evidence(tool).map(|s| (ACTIVITY, s)),
        _ => None,
    }
}

fn visible(session: &Session, start: usize, mut stage: usize) -> Vec<Entry> {
    let mut entries = vec![];
    for item in &session.items[start..] {
        if let Some((number, h)) = session.handoff_at(item.id) {
            entries.push(Entry {
                stage: number,
                kind: SWITCH,
                text: redact(&format!("{} → {}\n{}", h.from, h.to, h.note)),
            });
            stage = number + 1;
        } else if let Some((kind, mut text)) = project(&item.kind) {
            for file in &item.attachments {
                let _ = write!(text, "\n附件 {:?}：{:?}", file.name(), file.handoff_path());
            }
            if !text.is_empty() {
                entries.push(Entry {
                    stage,
                    kind,
                    text: redact(&text),
                });
            }
        }
    }
    entries
}

pub(super) fn snapshot(session: &Session, note: &str) -> Result<String, String> {
    // Native logs can be compacted, missing or only partially replayed. Preserve
    // the last frozen prefix and add only the new phase and its divider.
    let mut history = vec![];
    let mut start = 0;
    let mut stage = 1;
    if let Some(record) = session.record.as_ref()
        && let Some(last) = record.handoffs.last()
        && last.archive_hash.is_some()
    {
        stage = record.handoffs.len();
        start = session
            .items
            .iter()
            .rposition(|i| session.handoff_at(i.id).is_some_and(|(n, _)| n == stage))
            .ok_or("无法定位上一阶段的交接记录")?;
        history = load(
            &crate::store::conversation_store().handoff_file(record.id, record.handoffs.len()),
            last,
        )
        .map_err(|error| format!("无法校验上一阶段的完整交接记录：{error}"))?;
    }
    history.extend(visible(session, start, stage));
    Ok(encode(note, &history))
}

fn load(path: &Path, handoff: &agent_core::Handoff) -> Result<Vec<Entry>, String> {
    let archive = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    if handoff
        .archive_hash
        .as_ref()
        .is_some_and(|hash| *hash != digest(&archive))
    {
        return Err("交接文件内容已变化".into());
    }
    decode(&archive, &handoff.note).ok_or_else(|| "交接文件格式不完整".into())
}

pub(super) fn append(
    message: &mut UserMessage,
    session: &Session,
    path: &Path,
    budget: Budget,
    reader: bool,
) -> Result<(), String> {
    let record = session.record.as_ref().ok_or("缺少会话记录")?;
    let handoff = record.handoffs.last().ok_or("缺少交接记录")?;
    let (history, saved) = match load(path, handoff) {
        Ok(history) => (history, true),
        Err(error) if handoff.archive_hash.is_some() => {
            return Err(format!("无法校验完整交接记录：{error}"));
        }
        Err(_) => {
            // Legacy releases wrote only the note. Reconstruct from preceding phases.
            let mut entries = visible(session, 0, 1);
            let end = entries
                .iter()
                .rposition(|e| e.kind == SWITCH)
                .ok_or("无法恢复交接历史")?;
            entries.truncate(end);
            (entries, false)
        }
    };
    let start = continuation::offset(&history, handoff.resumed_from)?;
    selection::append(
        message,
        &history[start..],
        start,
        &redact(&handoff.note),
        saved.then_some(path),
        budget,
        reader && saved,
    )
}

fn command(text: &str) -> bool {
    text.split_whitespace()
        .next()
        .and_then(|word| word.strip_prefix('/'))
        .is_some_and(|w| !w.contains('/'))
}

fn confirmed(items: &[agent_core::ChatItem], receipt: &agent_core::HandoffDelivery) -> bool {
    let mut matched = false;
    for row in items {
        match &row.kind {
            ItemKind::User { text } if !command(text) => {
                let original = text
                    .split_once(HANDOFF_MARKER)
                    .map_or(text.as_str(), |(visible, _)| visible);
                matched = digest(original) == receipt.request_hash;
            }
            ItemKind::Assistant { text, .. } if matched && !text.is_empty() => return true,
            ItemKind::Question(_) | ItemKind::Tool(_) if matched => return true,
            _ => {}
        }
    }
    false
}

impl Session {
    pub(super) fn prepare_handoff_prompt(
        &self,
        message: &mut UserMessage,
        cx: &gpui_kit::App,
    ) -> Result<Option<agent_core::HandoffDelivery>, String> {
        let Some(record) = self.record.as_ref().filter(|r| !r.handoffs.is_empty()) else {
            return Ok(None);
        };
        if self.runner.driver().activity() != agent_core::Activity::Idle || command(&message.text) {
            return Ok(None);
        }
        let last = record.handoffs.last().unwrap();
        if last.delivery.as_ref().is_some_and(|d| d.accepted) {
            return Ok(None);
        }
        let sent = self
            .runner
            .driver()
            .items()
            .iter()
            .any(|row| matches!(&row.kind, ItemKind::User { text } if !command(text)));
        if sent {
            return Ok(None);
        }
        if last.delivery.is_some() {
            return Err("上次交接请求的送达状态尚未确认，请核对原会话后再交接。".into());
        }
        let usage = self
            .context_stats()
            .and_then(|s| s.context_usage)
            .unwrap_or_default();
        // A route may impose a tighter limit than the native CLI advertises.
        let window = [
            usage.context_window,
            self.model(cx).map_or(0, |m| m.context_window),
        ]
        .into_iter()
        .filter(|&w| w != 0)
        .min()
        .unwrap_or(0);
        let previous = continuation::checkpoint(record)?;
        if previous.is_some() {
            // The first reply to a handshake may be processed before sync_metadata.
            // Require the live driver to confirm the indexed identity before sending.
            let state = self.state();
            let matches = match record.resume.as_ref() {
                Some(agent_core::NativeResume::Provider { id, .. }) => {
                    state.provider_session_id.as_ref() == Some(id)
                }
                Some(agent_core::NativeResume::File { path }) => {
                    state.session_ref.as_ref().is_some_and(|file| {
                        let file = self.cwd.join(file);
                        file.canonicalize().unwrap_or(file) == *path
                    })
                }
                None => false,
            };
            if !state.native_confirmed || !matches {
                return Err("未确认接手方原生会话，未发送交接内容".into());
            }
        }
        let budget = Budget {
            window: if window > 0 {
                window
            } else {
                previous.map_or(0, |c| c.window)
            },
            used: usage
                .tokens
                .or_else(|| previous.and_then(|c| c.tokens))
                .unwrap_or(0),
        };
        let store = crate::store::conversation_store();
        let path = store.handoff_file(record.id, record.handoffs.len());
        let request_hash = digest(&message.text);
        let reader = self
            .extension_stage
            .as_ref()
            .is_some_and(|stage| stage.has_handoff_reader());
        append(message, self, &path, budget, reader)?;
        Ok(Some(agent_core::HandoffDelivery {
            request_hash,
            accepted: false,
        }))
    }

    pub(super) fn confirm_handoff_delivery(&mut self) {
        let Some(record) = self.record.as_ref() else {
            return;
        };
        let Some(receipt) = record.handoffs.last().and_then(|h| h.delivery.as_ref()) else {
            return;
        };
        if receipt.accepted || !confirmed(self.runner.driver().items(), receipt) {
            return;
        }
        let mut updated = record.clone();
        updated
            .handoffs
            .last_mut()
            .unwrap()
            .delivery
            .as_mut()
            .unwrap()
            .accepted = true;
        match crate::store::conversation_store().update(&updated) {
            Ok(()) => self.record = Some(updated),
            Err(e) => log::warn!("无法确认交接送达：{e}"),
        }
    }
}

#[cfg(test)]
mod tests;
