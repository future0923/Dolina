//! B-6: automation, changes and handoff as built-in plugins that can be
//! switched off. Their parts stay in the app; each asks
//! [`crate::plugins::is_active`] and hides, with the Worker extension points
//! hung on it, while its plugin is off. Saved plans, runs and handoffs stay.

use gpui_kit::assets::IconName;

use crate::plugins::{Card, Ctx, Manifest, Switch, Tint};
use crate::plugins::worker::points::{AUTOMATION, CHANGES, HANDOFF};

pub(super) static AUTOMATION_MANIFEST: Manifest = Manifest {
    id: AUTOMATION,
    name: "自动化",
    api: "^1",
    requires: &[],
    provides: &[],
    apply: |ctx: &mut Ctx| { ctx.hosts(&["pages", "automationTriggers", "automationActions"]); Ok(()) },
    card: Card {
        icon: IconName::Clock,
        tint: Tint::Slate,
        about: "按时间或插件的检查结果，在后台开对话跑你写好的提示词。",
        off_about: Some("已关闭：侧栏不再显示「自动化」，计划不再触发。已有计划和运行记录都保留。"),
        points: &[
            ("pages", "侧栏页面", "「自动化」页：计划列表、编辑和运行记录"),
            ("automationTriggers", "插件触发", "插件按间隔检查，命中时触发计划"),
            ("automationActions", "完成后", "计划跑完后把结果交给插件，比如发到群里"),
        ],
        switch: Switch::Plugin,
        settings: None,
        check: None,
    },
};

pub(super) static CHANGES_MANIFEST: Manifest = Manifest {
    id: CHANGES,
    name: "改动与提交",
    api: "^1",
    requires: &[],
    provides: &[],
    apply: |ctx: &mut Ctx| { ctx.hosts(&["pages", "reviewProviders", "commitMessage"]); Ok(()) },
    card: Card {
        icon: IconName::GitCompare,
        tint: Tint::Green,
        about: "在「改动」面板按块暂存、撤销和提交，用 AI 生成提交说明。",
        off_about: Some("已关闭：不再显示「改动」面板和提交按钮。Git 本身不受影响。"),
        points: &[
            ("pages", "面板", "「改动」面板和提交弹窗"),
            ("reviewProviders", "审查", "插件读取要提交的改动，给出审查意见"),
            ("commitMessage", "提交说明", "插件按团队规范生成提交说明"),
        ],
        switch: Switch::Plugin,
        settings: None,
        check: None,
    },
};

pub(super) static HANDOFF_MANIFEST: Manifest = Manifest {
    id: HANDOFF,
    name: "交接",
    api: "^1",
    requires: &[],
    provides: &[],
    apply: |ctx: &mut Ctx| { ctx.hosts(&["handoffTargets"]); Ok(()) },
    card: Card {
        icon: IconName::ArrowLeftRight,
        tint: Tint::Amber,
        about: "写一份交接说明，换个 Agent 接着做，或交给插件提供的外部目标。",
        off_about: Some("已关闭：会话菜单不再显示「交给其他 Agent…」。已有的交接记录照常显示。"),
        points: &[("handoffTargets", "交给外部", "把确认过的交接说明发到插件提供的目标，比如工单系统")],
        switch: Switch::Plugin,
        settings: None,
        check: None,
    },
};
