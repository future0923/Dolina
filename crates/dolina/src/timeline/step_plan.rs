//! Which rows form a step group, and what its head says. Pure, so it is
//! tested without a window; `step_group` turns timeline rows into slots.
//!
//! Groups are derived when drawing. Nothing here is stored with the items.

use std::collections::BTreeSet;
use std::time::Instant;

/// A quiet tool call that a step group may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Member {
    /// Reading, searching or listing files.
    Browse,
    Edit,
    Run,
    Image,
    Web,
    Mcp,
}

/// What a timeline row means for grouping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Slot {
    Member(Member),
    /// A member whose plugin card is drawn right after the group, so the
    /// group ends with it.
    Closing(Member),
    /// A reasoning summary. Next to a member it joins the group; on its own
    /// it keeps its 「思考过程」 row.
    Thought,
    /// A row with nothing on screen, such as an empty reply.
    Quiet,
    /// Anything the user should see on its own line ends the group.
    Cut,
}

/// The rows of one group, `head..=end`. The head row draws the group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    pub head: usize,
    pub end: usize,
}

impl Span {
    pub fn contains(self, index: usize) -> bool {
        (self.head..=self.end).contains(&index)
    }
}

/// Rows looked at on either side of a row. A turn longer than this splits.
const REACH: usize = 400;

/// The group row `index` belongs to. Rows between two visible rows form one
/// group, from its first thought or member to its last, so reasoning written
/// before, between and after the calls stays inside and the group does not
/// change shape when the reply arrives. A lone call with no reasoning beside
/// it is no group: it keeps its ordinary row.
pub(crate) fn span(len: usize, index: usize, mut slot: impl FnMut(usize) -> Slot) -> Option<(Span, bool)> {
    let ends = |slot: Slot| matches!(slot, Slot::Cut | Slot::Closing(_));
    if index >= len {
        return None;
    }
    let at = slot(index);
    if at == Slot::Cut {
        return None;
    }
    let mut start = index;
    while start > 0 && index - start < REACH && !ends(slot(start - 1)) {
        start -= 1;
    }
    let mut stop = index;
    if !matches!(at, Slot::Closing(_)) {
        while stop + 1 < len && stop - index < REACH {
            let next = slot(stop + 1);
            if next == Slot::Cut { break; }
            stop += 1;
            if matches!(next, Slot::Closing(_)) { break; }
        }
    }
    let mut calls = 0;
    let mut thoughts = 0;
    let mut head = None;
    let mut end = start;
    for at in start..=stop {
        match slot(at) {
            Slot::Member(_) | Slot::Closing(_) => calls += 1,
            Slot::Thought => thoughts += 1,
            Slot::Quiet | Slot::Cut => continue,
        }
        head.get_or_insert(at);
        end = at;
    }
    if calls == 0 || calls == 1 && thoughts == 0 {
        return None;
    }
    let span = Span { head: head?, end };
    // Only a full, short interval (including quiet edges) is identical
    // from every member's perspective.
    span.contains(index).then_some((span, stop - start < REACH))
}

/// One member, as counted in the finished head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tally {
    pub kind: Member,
    /// A plain file read, as opposed to a search or listing.
    pub read: bool,
    /// The file a read or edit touched. Calls on one file count once.
    pub path: Option<String>,
    pub failed: bool,
}

/// The finished head: `执行了 3 条命令 · 读取了 2 个文件`, and how many members failed.
pub(crate) fn counts(members: &[Tally]) -> (String, usize) {
    let distinct = |kind: Member, filter: &dyn Fn(&Tally) -> bool| {
        let mut paths = BTreeSet::new();
        let mut loose = 0;
        for tally in members.iter().filter(|tally| tally.kind == kind && filter(tally)) {
            match tally.path.as_deref().filter(|path| !path.is_empty()) {
                Some(path) => { paths.insert(path); }
                None => loose += 1,
            }
        }
        paths.len() + loose
    };
    let total = |kind: Member| members.iter().filter(|tally| tally.kind == kind).count();
    let mut parts = Vec::new();
    let run = total(Member::Run);
    if run > 0 { parts.push(format!("执行了 {run} 条命令")); }
    let image = total(Member::Image);
    if image > 0 { parts.push(format!("已查看 {image} 张图像")); }
    let browse = total(Member::Browse);
    if browse > 0 {
        let all_reads = members.iter().filter(|tally| tally.kind == Member::Browse).all(|tally| tally.read);
        parts.push(if all_reads {
            format!("读取了 {} 个文件", distinct(Member::Browse, &|_| true))
        } else {
            format!("浏览了 {browse} 处")
        });
    }
    if total(Member::Edit) > 0 { parts.push(format!("编辑了 {} 个文件", distinct(Member::Edit, &|_| true))); }
    let web = total(Member::Web);
    if web > 0 { parts.push(format!("搜索了网页 {web} 次")); }
    let mcp = total(Member::Mcp);
    if mcp > 0 { parts.push(format!("调用了 {mcp} 个工具")); }
    (parts.join(" · "), members.iter().filter(|tally| tally.failed).count())
}

/// The running head: the newest line of the reasoning the agent is writing,
/// or what its latest tool is doing.
pub(crate) fn live_line(reasoning: Option<&str>, activity: Option<&str>) -> String {
    reasoning
        .and_then(|text| text.lines().rev().map(str::trim).find(|line| !line.is_empty()))
        .or_else(|| activity.map(str::trim).filter(|line| !line.is_empty()))
        .unwrap_or("正在处理")
        .to_owned()
}

/// The exit code a finished command reported, when its record says.
pub(crate) fn exit_code(recorded: Option<i64>, output: &str, done: bool) -> Option<i64> {
    recorded
        .or_else(|| {
            // Claude reports a failed command as `Exit code N` before the output.
            let first = output.trim_start().lines().next()?;
            first.strip_prefix("Exit code ")?.trim().parse().ok()
        })
        .or(done.then_some(0))
}

/// Which groups the user opened, by the id of their head row. A call that
/// joins a group later does not change its head, so the group stays as it was.
#[derive(Debug, Default)]
pub(crate) struct OpenGroups {
    open: BTreeSet<u64>,
    toggled: Option<(u64, Instant)>,
}

impl OpenGroups {
    /// Whether the group is open, and when that last changed.
    pub fn state(&self, head: u64) -> (bool, Option<Instant>) {
        (self.open.contains(&head), self.toggled.filter(|(id, _)| *id == head).map(|(_, at)| at))
    }

    pub fn toggle(&mut self, head: u64, at: Instant) {
        if !self.open.remove(&head) { self.open.insert(head); }
        self.toggled = Some((head, at));
    }

    /// Whether this toggle is still the latest one, for its animation.
    pub fn toggled_at(&self, head: u64, at: Instant) -> bool {
        self.toggled == Some((head, at))
    }
}

/// Height of an open group's list: one 24px line per member, 8px apart,
/// plus each open command panel. A closed panel is not drawn and adds nothing.
pub(crate) fn body_height(members: usize, panels: impl IntoIterator<Item = Option<f32>>) -> f32 {
    let lines = members as f32 * 24. + members.saturating_sub(1) as f32 * 8.;
    14. + lines + panels.into_iter().flatten().sum::<f32>()
}

/// Height of an open command panel, from its wrapped command rows and output lines.
pub(crate) fn panel_height(command_rows: usize, output_lines: usize, copy: bool, exit: bool) -> f32 {
    let output = if output_lines > 0 { 6. + (output_lines as f32 * super::COMMAND_LINE_HEIGHT).min(super::OUTPUT_HEIGHT) } else { 0. };
    // Step body, border, padding, the `Shell` label and its gap.
    14. + 2. + 18. + 19. + 6. + command_rows.min(super::COMMAND_PREVIEW_LINES) as f32 * super::COMMAND_PREVIEW_LINE + output
        + if copy { 26. } else { 0. }
        + if exit { 24. } else { 0. }
}

#[cfg(test)]
mod tests {
    use super::{Member as Kind, OpenGroups, Slot, Tally, body_height, counts, exit_code, live_line, panel_height, span};
    use Kind::*;
    use Slot::{Closing, Cut, Member, Quiet, Thought};

    fn find(slots: &[Slot], index: usize) -> Option<(usize, usize)> {
        span(slots.len(), index, |at| slots[at]).map(|(span, _)| (span.head, span.end))
    }

    #[test]
    fn reuse_only_when_every_member_sees_the_same_window() {
        let group = |len, index| span(len, index, |_| Member(Mcp)).unwrap();
        assert!(group(super::REACH, 0).1);
        let (left, reusable) = group(super::REACH + 2, 0);
        assert!(!reusable);
        assert_ne!(left, group(super::REACH + 2, 1).0);
        // Quiet edges count toward the lookup bound too.
        let (_, reusable) = span(super::REACH + 2, 0, |i| if i < 2 { Member(Mcp) } else { Quiet }).unwrap();
        assert!(!reusable);
    }

    #[test]
    fn mixed_members_share_one_group() {
        let slots = [Cut, Member(Browse), Member(Run), Member(Edit), Member(Web), Member(Image), Member(Mcp), Cut];
        for index in 1..=6 {
            assert_eq!(find(&slots, index), Some((1, 6)));
        }
        assert_eq!(find(&slots, 0), None);
        assert_eq!(find(&slots, 7), None);
    }

    #[test]
    fn visible_rows_cut_the_group() {
        // An approval, a reply, a question or a panel is a Cut between two runs.
        let slots = [Member(Run), Member(Browse), Cut, Member(Edit), Member(Web), Cut, Member(Run), Thought];
        assert_eq!(find(&slots, 1), Some((0, 1)));
        assert_eq!(find(&slots, 3), Some((3, 4)));
        assert_eq!(find(&slots, 6), Some((6, 7)));
        assert_eq!(find(&slots, 2), None);
    }

    #[test]
    fn thoughts_before_between_and_after_the_calls_join() {
        // 思考 → 命令 → 思考 → 回复 stays one group, not three rows.
        let slots = [Cut, Thought, Member(Run), Thought, Cut];
        for index in 1..=3 {
            assert_eq!(find(&slots, index), Some((1, 3)));
        }
        let longer = [Cut, Quiet, Thought, Member(Browse), Thought, Quiet, Member(Run), Thought, Quiet, Cut];
        assert_eq!(find(&longer, 2), Some((2, 7)));
        assert_eq!(find(&longer, 5), Some((2, 7)));
        // Empty rows at the edges stay outside.
        assert_eq!(find(&longer, 1), None);
        assert_eq!(find(&longer, 8), None);
    }

    #[test]
    fn a_lone_call_keeps_its_own_row() {
        assert_eq!(find(&[Cut, Member(Browse), Cut], 1), None);
        assert_eq!(find(&[Cut, Quiet, Member(Run), Quiet], 2), None);
        // With reasoning beside it, the call and its reasoning share a group.
        assert_eq!(find(&[Cut, Thought, Member(Run), Cut], 2), Some((1, 2)));
    }

    #[test]
    fn a_plugin_card_closes_its_group() {
        // read, inspect (card), then more calls: the card sits between two groups.
        let slots = [Cut, Member(Browse), Closing(Mcp), Quiet, Member(Mcp), Member(Run), Member(Run), Cut];
        assert_eq!(find(&slots, 1), Some((1, 2)));
        assert_eq!(find(&slots, 2), Some((1, 2)));
        assert_eq!(find(&slots, 4), Some((4, 6)));
        assert_eq!(find(&slots, 3), None);
        // Alone, the carded call keeps its ordinary row and card.
        assert_eq!(find(&[Cut, Closing(Mcp), Member(Run)], 1), None);
    }

    #[test]
    fn a_thought_without_calls_keeps_its_own_row() {
        assert_eq!(find(&[Cut, Thought, Cut], 1), None);
        assert_eq!(find(&[Cut, Thought, Quiet, Thought], 3), None);
    }

    #[test]
    fn the_head_stays_put_as_rows_arrive() {
        // The first thought streams alone, then becomes the head once a call arrives.
        let mut slots = vec![Cut, Thought];
        assert_eq!(find(&slots, 1), None);
        let mut heads = Vec::new();
        for next in [Member(Browse), Thought, Member(Run), Member(Edit), Thought, Member(Run), Thought, Cut] {
            slots.push(next);
            heads.push(find(&slots, 2).map(|(head, _)| head));
        }
        assert!(heads.iter().all(|head| *head == Some(1)), "{heads:?}");
        // The reply did not push the last thought out.
        assert_eq!(find(&slots, slots.len() - 2), Some((1, slots.len() - 2)));
    }

    fn tally(kind: Kind, path: Option<&str>, failed: bool) -> Tally {
        Tally { kind, read: kind == Browse, path: path.map(str::to_owned), failed }
    }

    #[test]
    fn finished_head_counts_by_kind_and_failures() {
        let members = [
            tally(Browse, Some("src/export/xlsx.rs"), false),
            tally(Run, None, true),
            tally(Edit, Some("src/export/xlsx.rs"), false),
            tally(Run, None, false),
            tally(Browse, Some("src/export/csv.rs"), false),
            tally(Web, None, false),
            tally(Run, None, false),
        ];
        assert_eq!(counts(&members), ("执行了 3 条命令 · 读取了 2 个文件 · 编辑了 1 个文件 · 搜索了网页 1 次".into(), 1));
        let repeat = [tally(Edit, Some("a.rs"), false), tally(Edit, Some("a.rs"), true), tally(Image, None, false)];
        assert_eq!(counts(&repeat), ("已查看 1 张图像 · 编辑了 1 个文件".into(), 1));
        let mut search = tally(Browse, None, false);
        search.read = false;
        assert_eq!(counts(&[search, tally(Mcp, None, false)]).0, "浏览了 1 处 · 调用了 1 个工具");
    }

    #[test]
    fn running_head_prefers_the_newest_reasoning_line() {
        assert_eq!(live_line(Some("Reading the tests\n\nChecking the call sites\n"), Some("$ cargo test")), "Checking the call sites");
        assert_eq!(live_line(Some("  \n"), Some("$ cargo test")), "$ cargo test");
        assert_eq!(live_line(None, Some("读取 src/lib.rs")), "读取 src/lib.rs");
        assert_eq!(live_line(None, None), "正在处理");
    }

    #[test]
    fn exit_codes_come_from_the_record_or_the_output() {
        assert_eq!(exit_code(Some(2), "", false), Some(2));
        assert_eq!(exit_code(None, "Exit code 1\nboom", false), Some(1));
        assert_eq!(exit_code(None, "ok", true), Some(0));
        assert_eq!(exit_code(None, "boom", false), None);
    }

    #[test]
    fn opening_survives_members_joining() {
        let mut open = OpenGroups::default();
        let mut slots = vec![Cut, Member(Run), Member(Browse)];
        let head = |slots: &[Slot]| find(slots, slots.len() - 1).unwrap().0 as u64;
        let at = std::time::Instant::now();
        open.toggle(head(&slots), at);
        for next in [Thought, Member(Edit), Member(Run)] {
            slots.push(next);
            assert_eq!(open.state(head(&slots)), (true, Some(at)));
        }
        // Other groups stay closed; a second toggle closes this one.
        assert!(!open.state(0).0);
        open.toggle(1, at);
        assert!(!open.state(1).0);
        assert!(open.toggled_at(1, at));
    }

    #[test]
    fn closed_command_panels_take_no_height() {
        let closed = body_height(3, [None, None, None]);
        assert_eq!(closed, 14. + 3. * 24. + 2. * 8.);
        let panel = panel_height(1, 40, true, true);
        assert_eq!(body_height(3, [None, Some(panel), None]), closed + panel);
        // Output scrolls past about 180px instead of growing the panel.
        assert_eq!(panel_height(1, 400, false, true) - panel_height(1, 0, false, true), 6. + 180.);
    }
}
