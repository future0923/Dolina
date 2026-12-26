//! The MCP bridge starts one connection per task. Their arrival order and the
//! provider's tool-start event are independent. Join on the private batch id,
//! then anchor to the matching call row (not the most recent user message).
use super::*;
use crate::crew::development::{Dispatch, Progress};
use crate::workspace::subagents::{Palette, Team};
use std::rc::Rc;

pub(super) struct Batch {
    count: usize,
    request_id: Option<String>,
    seats: std::collections::BTreeMap<usize, Seat>,
}

struct Seat {
    task: String,
    member: Option<Entity<Session>>,
    phase: &'static str,
}

impl Batch {
    fn matches(&self, args: &serde_json::Value) -> bool {
        // Some ACP clients report the name before the arguments. Once the
        // request ID is available, identical tasks from different batches
        // must never attach to each other's tool row.
        if args["tasks"].is_null() && args["request_id"].is_null() {
            return true;
        }
        if args["request_id"].as_str() != self.request_id.as_deref() {
            return false;
        }
        args["tasks"].as_array().is_some_and(|tasks| {
            tasks.len() == self.count
                && self.seats.iter().all(|(&i, seat)| {
                    tasks[i - 1]
                        .as_str()
                        .is_some_and(|task| task.trim() == seat.task)
                })
        })
    }

    fn team(self) -> Team {
        let mut team = Team::default();
        let mut progress = Progress {
            delegated: true,
            ..Default::default()
        };
        for seat in self.seats.into_values() {
            let Some(member) = seat.member else { continue };
            let index = team.members.len();
            team.members.push(member);
            progress.tasks.push(seat.task.clone());
            progress.inbox.push(vec![vec![Dispatch {
                from: None,
                kind: "派发任务".into(),
                text: seat.task,
            }]]);
            progress.phase(index, "开始工作");
            progress.phase(index, seat.phase);
            progress.failed |= matches!(seat.phase, "未完成" | "已停止");
        }
        progress.initial_count = team.members.len();
        Palette::default().assign(&mut progress);
        team.progress = Rc::new(progress);
        team
    }
}

impl Session {
    pub(crate) fn track_delegate(
        &mut self,
        args: &serde_json::Value,
        member: Option<Entity<Session>>,
        cx: &mut Context<Self>,
    ) {
        let (Some(id), Some(count @ 1..=3), Some(index), Some(task)) = (
            args["batch"]
                .as_str()
                .and_then(|s| s.parse::<uuid::Uuid>().ok()),
            args["count"].as_u64(),
            args["index"].as_u64(),
            args["task"].as_str(),
        ) else {
            return;
        };
        if index == 0 || index > count {
            return;
        }
        let batch = self.pending_delegations.entry(id).or_insert_with(|| Batch {
            count: count as usize,
            request_id: args["request_id"].as_str().map(str::to_owned),
            seats: Default::default(),
        });
        if batch.count != count as usize
            || batch.request_id.as_deref() != args["request_id"].as_str()
        {
            return;
        }
        batch.seats.insert(
            index as usize,
            Seat {
                task: task.trim().to_owned(),
                member,
                phase: "开始工作",
            },
        );
        self.bind_delegates(cx);
    }

    pub(super) fn bind_delegates(&mut self, cx: &mut Context<Self>) {
        if self.pending_delegations.is_empty() {
            return;
        }
        let mut ready = Vec::new();
        for (&id, batch) in &self.pending_delegations {
            if batch.seats.len() != batch.count {
                continue;
            }
            let candidates = self
                .items
                .iter()
                .rev()
                .take_while(|item| !matches!(item.kind, ItemKind::User { .. }))
                .filter(|item| {
                    !self.development_log.contains_key(&item.id)
                        && !ready.iter().any(|&(_, id)| id == item.id)
                })
                .filter_map(|item| {
                    let args = crate::timeline::delegation(item)?;
                    batch
                        .matches(args)
                        .then_some((item, args["tasks"].is_array()))
                });
            let mut unknown = None;
            let mut ambiguous = self.pending_delegations.len() > 1;
            let mut row = None;
            for (item, known) in candidates {
                if known {
                    row = Some(item);
                    break;
                }
                ambiguous |= unknown.replace(item).is_some();
            }
            if !ambiguous && row.is_none() {
                row = unknown;
            }
            if let Some(item) = row {
                ready.push((id, item.id));
            }
        }
        for (id, row) in ready {
            let team = self.pending_delegations.remove(&id).unwrap().team();
            // Leave the tool's own error visible when no session started.
            if !team.members.is_empty() {
                self.development_log.insert(row, team);
                self.publish_team(row, cx);
            }
        }
    }

    pub(crate) fn delegate_phase(
        &mut self,
        member: &Entity<Session>,
        phase: &'static str,
        cx: &mut Context<Self>,
    ) {
        for batch in self.pending_delegations.values_mut() {
            if let Some(seat) = batch
                .seats
                .values_mut()
                .find(|s| s.member.as_ref() == Some(member))
            {
                seat.phase = phase;
                return;
            }
        }
        for (&row, team) in self.development_log.iter_mut().rev() {
            if !team.progress.delegated {
                continue;
            }
            let Some(index) = team.members.iter().position(|m| m == member) else {
                continue;
            };
            if team.progress.last(index) != Some(phase) {
                let progress = Rc::make_mut(&mut team.progress);
                progress.phase(index, phase);
                progress.failed |= matches!(phase, "未完成" | "已停止");
                self.publish_team(row, cx);
            } else if phase == "正在回答" || phase == "正在查看材料" {
                // Text may grow without a phase transition. Keep this out of the archive.
                self.refresh_team(row, cx);
            }
            break;
        }
    }
}
