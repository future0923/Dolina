//! A plugin may propose a write. Only the host card issues a one-use
//! confirmation. No token, raw credential or approval flag crosses the wire.
use super::*;
use agent_core::ConversationId;
use std::{
    fs::File,
    time::{Duration, Instant},
};

const LOCKED: &str = "写回已处理，或无法保存写回记录";
const EXPIRED: &str = "写回确认已失效，请重新核对";
const UNKNOWN: &str = "未确认远端是否已处理。请先在原系统核对，Peregrine 不会自动重试。";
const CONFLICT: &str = "记录已变更，请重新查看事项后确认";
pub(super) const MAX_CARD: u64 = 140 * 1024;

fn digest(value: &impl Serialize) -> Result<String> {
    serde_json::to_vec(value)
        .map(|bytes| format!("{:x}", Sha256::digest(bytes)))
        .map_err(|_| EXPIRED.into())
}

struct DraftLock(File);

impl Drop for DraftLock {
    fn drop(&mut self) {
        // A child between fork and exec can briefly retain a duplicate open
        // file description. Release at the end of *our* critical section.
        let _ = self.0.unlock();
    }
}

// The data file is replaced by rename. Lock a stable sibling inode instead.
// Never wait for a network round trip on another window's UI thread.
fn lock(path: &Path) -> Result<DraftLock> {
    fs::create_dir_all(path.parent().ok_or(LOCKED)?).map_err(|_| LOCKED)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))
        .map_err(|_| LOCKED)?;
    file.try_lock().map_err(|_| LOCKED)?;
    Ok(DraftLock(file))
}

fn persist(path: &Path, card: &Card) -> Result<()> {
    let bytes = serde_json::to_vec(card).map_err(|_| LOCKED)?;
    if bytes.len() > MAX_CARD as usize {
        return Err(LOCKED.into());
    }
    extensions::write_private(path, &bytes).map_err(|_| LOCKED.into())
}

fn save_draft(path: &Path, card: &Card) -> Result<()> {
    if !matches!(card.decision, Decision::Ask | Decision::Skipped) {
        return Err(LOCKED.into());
    }
    let _guard = lock(path)?;
    if path.try_exists().map_err(|_| LOCKED)? {
        let old = read::<Card>(path, MAX_CARD).ok_or(LOCKED)?;
        if old.decision == Decision::Unknown
            || (matches!(old.decision, Decision::Done | Decision::Conflict)
                && old.anchor == card.anchor
                && old.answer_digest == card.answer_digest)
        {
            return Err(LOCKED.into());
        }
    }
    persist(path, card)
}

pub(crate) fn save_card(id: ConversationId, card: &Card) -> Result<()> {
    save_draft(&card_path(id), card)
}

fn checked_edits(shown: &Card, edited: &Card) -> Result<()> {
    if !matches!(shown.decision, Decision::Ask | Decision::Failed)
        || edited.decision != Decision::Ask
    {
        return Err(EXPIRED.into());
    }
    // Only these editors are live at click time. Action, version, attachment
    // references, build and resolution must already match the displayed card.
    let mut expected = shown.clone();
    expected.decision = Decision::Ask;
    expected.note.clone_from(&edited.note);
    expected.fields.clone_from(&edited.fields);
    if shown.operation == Operation::Resolve && shown.resolution == "duplicate" {
        expected.duplicate.clone_from(&edited.duplicate);
    }
    if digest(&expected)? != digest(edited)? {
        return Err(EXPIRED.into());
    }
    Ok(())
}

// No Clone, Deserialize or constructor accepting a plugin-supplied decision.
pub(crate) struct Confirmation {
    path: PathBuf,
    root: PathBuf,
    project: PathBuf,
    target: Target,
    scope: String,
    displayed: String,
    approved: Card,
    issued: Instant,
}

pub(crate) fn begin_write(
    id: ConversationId,
    project: &Path,
    target: &Target,
    shown: &Card,
    edited: Card,
) -> Result<Confirmation> {
    checked_edits(shown, &edited)?;
    let project = extensions::canonical(project);
    let root = extensions::root();
    let cfg = config(target, &project).ok_or(EXPIRED)?;
    if cfg.revision != shown.link.revision
        || target.plugin != shown.link.plugin
        || target.view.id != shown.link.source
        || !target.belongs_to(Some(&project))
        || !target.active(&root)
    {
        return Err(EXPIRED.into());
    }
    Ok(Confirmation {
        path: card_path(id),
        root,
        project,
        target: target.clone(),
        scope: digest(&cfg)?,
        displayed: digest(shown)?,
        approved: edited,
        issued: Instant::now(),
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Audit<'a> {
    confirmed_at: u64,
    updated_at: u64,
    plugin: &'a str,
    source: &'a str,
    kind: Kind,
    id: &'a str,
    operation: Operation,
    fingerprint: &'a str,
    decision: Decision,
}

struct Claim {
    _guard: DraftLock,
    audit: PathBuf,
    confirmed_at: u64,
    fingerprint: String,
}

impl Claim {
    fn record(&self, card: &Card) -> Result<()> {
        store(
            &self.audit,
            &Audit {
                confirmed_at: self.confirmed_at,
                updated_at: agent_core::now_ms(),
                plugin: &card.link.plugin,
                source: &card.link.source,
                kind: card.link.task.kind,
                id: &card.link.task.id,
                operation: card.operation,
                fingerprint: &self.fingerprint,
                decision: card.decision,
            },
        )
        .map_err(|_| LOCKED.into())
    }

    fn acquire(path: &Path, displayed: &str, fingerprint: String, card: &Card) -> Result<Self> {
        let guard = lock(path)?;
        let current = read::<Card>(path, MAX_CARD).ok_or(LOCKED)?;
        if card.decision != Decision::Unknown
            || !matches!(current.decision, Decision::Ask | Decision::Failed)
            || digest(&current)? != displayed
        {
            return Err(EXPIRED.into());
        }
        let audit = path
            .with_file_name("task-write-audit")
            .join(format!("{}.json", ConversationId::new_v4()));
        let claim = Self {
            _guard: guard,
            audit,
            confirmed_at: agent_core::now_ms(),
            fingerprint,
        };
        // Persist the conservative outcome before dispatch. On restart even a
        // missing response or interrupted final save cannot unlock a retry.
        claim.record(card)?;
        persist(path, card)?;
        Ok(claim)
    }
}

enum Outcome {
    Applied,
    Changed,
    Unknown,
    Rejected(String),
}

fn receipt(reply: Result<Value>) -> Outcome {
    let Ok(value) = reply else {
        return Outcome::Unknown;
    };
    if let Some(rejected) = value.get("rejected") {
        let Some(message) = rejected.as_str().filter(|m| !m.trim().is_empty()) else {
            return Outcome::Unknown;
        };
        if value.get("applied").is_some_and(|v| v != false) {
            return Outcome::Unknown;
        }
        if message.starts_with("记录已变更") {
            return Outcome::Changed;
        }
        // Response bodies may contain credential echoes or user content.
        return Outcome::Rejected("任务来源拒绝此次写回，请核对事项与填写内容".into());
    }
    if value["applied"] == true {
        Outcome::Applied
    } else {
        Outcome::Unknown
    }
}

fn unchanged(expected: &Task, actual: &Task) -> bool {
    // Older composer links omitted resolve options. Do not let a missing
    // optional projection hide edits to the version, fields, history or images.
    let mut fresh = actual.clone();
    if expected.resolve.is_none() {
        fresh.resolve = None;
    }
    if expected.kind_label.is_empty() {
        fresh.kind_label.clear();
    }
    serde_json::to_value(expected)
        .is_ok_and(|value| serde_json::to_value(&fresh).ok() == Some(value))
}

fn verified_payload(card: &Card, fresh: &Task) -> Option<Value> {
    let task = &card.link.task;
    if !unchanged(task, fresh) {
        return None;
    }
    // Old links may not include form options. Use the server's current
    // defaults in that case, and preserve choices from a reviewed form.
    let resolve = fresh.resolve.as_ref();
    let build = if task.resolve.is_some() && !card.build.is_empty() {
        card.build.as_str()
    } else {
        resolve
            .map(|r| r.build.as_str())
            .filter(|v| !v.is_empty())
            .unwrap_or(&card.build)
    };
    Some(json!({
        "id":task.id, "kind":task.kind, "note":card.note,
        "assignedTo":resolve.map_or("", |r| &r.assigned_to),
        "build":build, "operation":card.operation, "fields":card.fields,
        "resolution":card.resolution, "duplicate":card.duplicate,
        "status":fresh.status, "updated":fresh.updated, "history":fresh.history
    }))
}

// Only this module can construct the write arm of ConnectionCheck.
pub(super) struct Approved(());

impl Confirmation {
    fn revalidate(&self) -> Result<Config> {
        let link = &self.approved.link;
        if self.issued.elapsed() > Duration::from_secs(60)
            || self.root != extensions::root()
            || !self.target.active(&self.root)
        {
            return Err(EXPIRED.into());
        }
        let cfg = config(&self.target, &self.project).ok_or(EXPIRED)?;
        if digest(&cfg)? != self.scope || cfg.revision != link.revision {
            return Err("连接或授权已改变".into());
        }
        if offline(&self.target, &self.project, &link.revision) {
            return Err("任务来源离线，请先刷新".into());
        }
        if shared(&self.target.view) {
            if !may_propose(&self.target, &cfg, &link.task.id) {
                return Err("该事项只读".into());
            }
        } else if self.approved.operation != Operation::Resolve
            || link.task.resolve.is_none()
            || !rest_write_enabled(&cfg)
        {
            return Err("当前连接不支持该操作".into());
        }
        Ok(cfg)
    }

    fn submit(&self) -> Result<Outcome> {
        self.revalidate()?;
        let card = &self.approved;
        let task = &card.link.task;
        check_fields(&self.target, task, card.operation, &card.fields, true)?;
        if card.operation == Operation::Resolve {
            if let Some(options) = resolve_options(&self.target)
                && !options
                    .choices
                    .iter()
                    .any(|(key, _)| key == &card.resolution)
            {
                return Err("解决选项不属于当前任务来源".into());
            }
            if card.resolution == "duplicate"
                && (card.duplicate == task.id
                    || card.duplicate.parse::<u32>().ok().is_none_or(|n| n == 0))
            {
                return Err("重复事项编号无效".into());
            }
        }
        if card.note.trim().is_empty() || card.note.len() > 4096 {
            return Err("写回说明必须为 1–4096 字节".into());
        }
        let fresh = detail_by_id(
            &self.target,
            &self.project,
            &card.link.revision,
            task.kind,
            &task.id,
        )?;
        let Some(payload) = verified_payload(card, &fresh) else {
            return Ok(Outcome::Changed);
        };
        let (cfg, secret) = {
            let _guard = CONNECTIONS.lock().map_err(|_| EXPIRED)?;
            let cfg = self.revalidate()?;
            let secret = read_secret(&directory(&self.target, &self.project)?, &cfg)
                .ok_or("连接凭据不可用")?;
            (cfg, secret)
        };
        // Keep the one-use card claim, but let disconnect revoke a blocked
        // request. Dispatch rechecks the revision. An error after handoff is
        // never proof that the remote side did not apply the write.
        Ok(receipt(
            dispatch(
                &self.target,
                &self.project,
                "tasks.write",
                &cfg,
                &secret,
                payload,
                ConnectionCheck::Confirmed(Approved(())),
            )
            .and_then(|reply| reply.require_online(&self.target)),
        ))
    }

    pub(crate) fn commit(mut self) -> (Card, Result<()>) {
        self.approved.decision = Decision::Unknown;
        self.approved.feedback.clear();
        let claim = digest(&(
            &self.root,
            &self.project,
            &self.target.snapshot,
            &self.path,
            &self.scope,
            &self.approved,
        ))
        .and_then(|hash| Claim::acquire(&self.path, &self.displayed, hash, &self.approved));
        let claim = match claim {
            Ok(claim) => claim,
            Err(error) => {
                return (
                    read(&self.path, MAX_CARD).unwrap_or(self.approved),
                    Err(error),
                );
            }
        };
        let outcome = self.submit().unwrap_or_else(Outcome::Rejected);
        let mut card = self.approved;
        let (decision, message) = match outcome {
            Outcome::Applied => (Decision::Done, String::new()),
            Outcome::Changed => (Decision::Conflict, CONFLICT.into()),
            Outcome::Rejected(reason) => (Decision::Failed, format!("未提交：{reason}")),
            Outcome::Unknown => (Decision::Unknown, UNKNOWN.into()),
        };
        card.decision = decision;
        card.feedback = message.clone();
        if claim
            .record(&card)
            .and_then(|()| persist(&self.path, &card))
            .is_err()
        {
            card.decision = Decision::Unknown;
            card.feedback = UNKNOWN.into();
            return (card, Err(UNKNOWN.into()));
        }
        (
            card,
            if decision == Decision::Done {
                Ok(())
            } else {
                Err(message)
            },
        )
    }
}

#[cfg(test)]
mod tests;
