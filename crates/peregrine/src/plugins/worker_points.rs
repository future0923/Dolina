//! B-6: the Worker extension points hung on the built-in automation, changes
//! and handoff plugins. The host lists what enabled, in-scope plugins offer,
//! calls one with a 30-second limit, and checks what comes back. A plugin
//! that fails or times out only reports an error where it was used.

use std::path::{Path, PathBuf};
use std::time::Duration;

use peregrine_plugin_api::points::{self, Check, Comment, Sent};
use peregrine_plugin_api::Capability;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::extensions::{self, Result};

pub(crate) const AUTOMATION: &str = "peregrine.automation";
pub(crate) const CHANGES: &str = "peregrine.changes";
pub(crate) const HANDOFF: &str = "peregrine.handoff";
/// Whether the built-in `feature` (one of the ids above) is on in the app's data directory.
pub(crate) fn on(feature: &str) -> bool {
    crate::plugins::is_active(&extensions::root(), feature)
}

const LIMIT: Duration = Duration::from_secs(points::LIMIT_SECONDS);

/// One plugin's entry at one extension point. Plans store only `plugin` and
/// `id`; the snapshot is looked up again when it runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Point {
    pub plugin: String,
    pub id: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Offer {
    pub point: Point,
    pub plugin_name: String,
    pub title: String,
    pub detail: String,
    pub minutes: u32,
    dir: PathBuf,
}

#[derive(Clone, Copy)]
enum Kind { Commit, Review, Handoff, Action, Trigger }

impl Kind {
    const fn builtin(self) -> &'static str {
        match self { Self::Commit | Self::Review => CHANGES, Self::Handoff => HANDOFF, Self::Action | Self::Trigger => AUTOMATION }
    }
}

fn offers(root: &Path, project: &Path, kind: Kind) -> Vec<Offer> {
    if !crate::plugins::is_active(root, kind.builtin()) { return vec![]; }
    let Ok(library) = extensions::Library::load(root) else { return vec![]; };
    let grants = extensions::PluginGrants::default();
    library.plugins.into_iter().filter(|plugin| plugin.active(project, &grants)).flat_map(|plugin| {
        let Some(review) = plugin.worker.as_ref() else { return vec![]; };
        if !super::strict_api(&review.manifest.api) { return vec![]; }
        let contributes = &review.manifest.contributes;
        let offer = |id: &str, title: &str, detail: &str, minutes: u32| Offer {
            point: Point { plugin: plugin.id.clone(), id: id.to_owned() }, plugin_name: plugin.name.clone(),
            title: title.to_owned(), detail: detail.to_owned(), minutes, dir: plugin.dir.clone(),
        };
        match kind {
            Kind::Commit => contributes.commit_message.iter().map(|item| offer("generate", &item.title, "", 0)).collect(),
            Kind::Review => contributes.review_providers.iter().map(|item| offer(&item.id, &item.title, "", 0)).collect(),
            Kind::Handoff => contributes.handoff_targets.iter().map(|item| offer(&item.id, &item.title, &item.description, 0)).collect::<Vec<_>>(),
            Kind::Action => contributes.automation_actions.iter().map(|item| offer(&item.id, &item.title, "", 0)).collect(),
            Kind::Trigger => contributes.automation_triggers.iter().map(|item| offer(&item.id, &item.title, "", item.minutes)).collect(),
        }
    }).collect()
}

pub(crate) fn commit_generators(root: &Path, project: &Path) -> Vec<Offer> { offers(root, project, Kind::Commit) }
pub(crate) fn review_providers(root: &Path, project: &Path) -> Vec<Offer> { offers(root, project, Kind::Review) }
pub(crate) fn handoff_targets(root: &Path, project: &Path) -> Vec<Offer> { offers(root, project, Kind::Handoff) }
pub(crate) fn automation_actions(root: &Path, project: &Path) -> Vec<Offer> { offers(root, project, Kind::Action) }
pub(crate) fn automation_triggers(root: &Path, project: &Path) -> Vec<Offer> { offers(root, project, Kind::Trigger) }

fn find(root: &Path, project: &Path, kind: Kind, point: &Point) -> Result<Offer> {
    offers(root, project, kind).into_iter().find(|offer| offer.point == *point)
        .ok_or_else(|| "插件已关闭、卸载、更新，或不在这个项目的范围内".into())
}

fn call(root: &Path, project: &Path, offer: &Offer, need: Option<Capability>, method: &str, params: Value) -> Result<Value> {
    let worker = super::acquire(root, project, &extensions::PluginGrants::default(), &offer.point.plugin, &offer.dir, false)?;
    if need.is_some_and(|need| !worker.host.grants.contains(&need)) {
        return Err("插件没有获得所需权限".into());
    }
    worker.invoke(method, params, LIMIT).map_err(|error| {
        if error.contains("超时") { format!("插件「{}」30 秒内没有完成", offer.plugin_name) } else { error }
    })
}

fn cut(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max { return (text, false); }
    let mut end = max;
    while !text.is_char_boundary(end) { end -= 1; }
    (&text[..end], true)
}

/// What `commitMessage.generate` and `review.run` see: the files and the
/// diff about to be committed, at most 64 KB of it. Binary files come as
/// paths only, as git prints them.
pub(crate) fn changes(project: &Path, diff: &str) -> Value {
    let files = crate::git::parse_diff(diff).into_iter().map(|file| json!({
        "path": file.path,
        "status": format!("{:?}", file.status).to_lowercase(),
        "binary": file.binary,
    })).collect::<Vec<_>>();
    let (diff, truncated) = cut(diff, points::MAX_DIFF);
    json!({ "project": project, "files": files, "diff": diff, "truncated": truncated })
}

pub(crate) fn generate_commit(root: &Path, project: &Path, point: &Point, changes: Value) -> Result<String> {
    let offer = find(root, project, Kind::Commit, point)?;
    let value = call(root, project, &offer, Some(Capability::ChangesRead), "commitMessage.generate", json!({ "changes": changes }))?;
    let message = value["message"].as_str().map(str::trim).unwrap_or_default();
    if message.is_empty() || message.chars().count() > 4000 { return Err("插件没有返回可用的提交说明".into()); }
    Ok(message.to_owned())
}

pub(crate) fn review(root: &Path, project: &Path, point: &Point, changes: Value) -> Result<Vec<Comment>> {
    let offer = find(root, project, Kind::Review, point)?;
    points::review(call(root, project, &offer, Some(Capability::ChangesRead), "review.run", json!({ "provider": point.id, "changes": changes }))?)
}

pub(crate) fn send_handoff(root: &Path, project: &Path, point: &Point, title: &str, summary: &str) -> Result<Sent> {
    let offer = find(root, project, Kind::Handoff, point)?;
    let value = call(root, project, &offer, None, "handoff.send",
        json!({ "target": point.id, "handoff": { "title": title, "summary": summary, "project": project } }))?;
    let sent: Sent = serde_json::from_value(value).map_err(|error| format!("插件返回的格式不对：{error}"))?;
    if sent.message.trim().is_empty() || sent.message.chars().count() > 500 { return Err("插件没有返回发送结果".into()); }
    if sent.url.as_ref().is_some_and(|url| !(url.starts_with("https://") || url.starts_with("http://")) || url.len() > 2048) {
        return Err("插件返回的链接无效".into());
    }
    Ok(sent)
}

pub(crate) fn after_automation(root: &Path, project: &Path, point: &Point, plan: &str, complete: bool, reply: &str) -> Result<Option<String>> {
    let offer = find(root, project, Kind::Action, point)?;
    let (reply, _) = cut(reply, points::MAX_REPLY);
    let value = call(root, project, &offer, Some(Capability::AutomationRead), "automation.after", json!({
        "action": point.id,
        "run": { "plan": plan, "project": project, "status": if complete { "complete" } else { "failed" }, "reply": reply },
    }))?;
    Ok(value["message"].as_str().map(|text| cut(text.trim(), 500).0.to_owned()).filter(|text| !text.is_empty()))
}

pub(crate) fn check_trigger(root: &Path, project: &Path, point: &Point, plan: &str) -> Result<Check> {
    let offer = find(root, project, Kind::Trigger, point)?;
    let value = call(root, project, &offer, None, "automation.check",
        json!({ "trigger": point.id, "check": { "plan": plan, "project": project } }))?;
    let mut check: Check = serde_json::from_value(value).map_err(|error| format!("插件返回的格式不对：{error}"))?;
    check.note = check.note.map(|note| cut(note.trim(), 2000).0.to_owned()).filter(|note| !note.is_empty());
    Ok(check)
}

/// How often a trigger is checked, or `None` once its plugin is gone.
pub(crate) fn trigger_minutes(root: &Path, project: &Path, point: &Point) -> Option<u32> {
    offers(root, project, Kind::Trigger).into_iter().find(|offer| offer.point == *point).map(|offer| offer.minutes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_are_bounded_and_binary_files_have_no_content() {
        let diff = "diff --git a/a.png b/a.png\nindex 1..2 100644\nBinary files a/a.png and b/a.png differ\n";
        let value = changes(Path::new("/p"), diff);
        assert_eq!(value["files"][0]["binary"], true);
        assert_eq!(value["truncated"], false);
        let long = format!("diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -1 +1 @@\n+{}", "汉".repeat(40_000));
        let value = changes(Path::new("/p"), &long);
        assert_eq!(value["truncated"], true);
        assert!(value["diff"].as_str().unwrap().len() <= points::MAX_DIFF);
    }
}
