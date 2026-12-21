//! Open and closed step groups. A group is worked out while drawing; only
//! whether the user opened it is kept, on the id of its head row, so calls
//! that join later leave it as it was.

use std::time::Instant;

use gpui_kit::Context;

use super::Session;
use crate::timeline::step_group;

impl Session {
    pub(crate) fn toggle_step_group(&mut self, head: u64, cx: &mut Context<Self>) {
        let started = Instant::now();
        self.step_groups.toggle(head, started);
        let Some(row) = self.index_of(head) else { return };
        self.changed_rows.insert(row);
        self.finish_frame(cx);
        cx.notify();
        if cx.reduce_motion() { return; }
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(super::FRAME).await;
            if !this.update(cx, |this, cx| {
                if !this.step_groups.toggled_at(head, started) { return false; }
                let Some(row) = this.index_of(head) else { return false; };
                this.changed_rows.insert(row);
                this.finish_frame(cx);
                cx.notify();
                started.elapsed() < crate::timeline::HANDOFF_EXPAND
            }).unwrap_or(false) { break; }
        }).detach();
    }

    /// The row that draws row `index`: the head of its group, or itself.
    pub(super) fn drawn_row(&self, index: usize) -> usize {
        step_group::locate(self, index).map_or(index, |span| span.head)
    }

    /// Row `index` changed. Its group's head redraws it, and rows that join
    /// or leave a group change height.
    pub(super) fn mark_step_group(&mut self, index: usize) {
        self.changed_rows.insert(index);
        if let Some(span) = step_group::locate(self, index) {
            self.changed_rows.insert(span.head);
            self.changed_rows.insert(span.end);
        }
    }
}
