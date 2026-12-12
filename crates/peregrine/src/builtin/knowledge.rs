use std::time::Duration;

use gpui_kit::assets::IconName;

use crate::extensions::{BridgeTarget, Result, history, knowledge};
use crate::plugins::{
    AgentContext, Card, Contribution, Ctx, Manifest, Scope, Server, Switch, Tint,
};
use crate::plugins::input_context::Provider;
use crate::settings::SettingsTab;

pub(super) const PAGE: crate::plugins::settings_pages::Page = crate::plugins::settings_pages::Page {
    tab: SettingsTab::Knowledge,
    render: crate::extensions::settings::knowledge_page,
};

const ID: &str = "peregrine.knowledge";

pub(super) const INPUT: Provider = Provider {
    plugin: ID,
    name: "知识库",
    recognizes: |text| !knowledge::references(text).is_empty(),
    mentions: knowledge::mentions,
    resolve: knowledge::context,
};

pub(super) static MANIFEST: Manifest = Manifest {
    id: ID,
    name: "知识库",
    api: "^1",
    requires: &[],
    provides: &["knowledge"],
    apply,
    card: Card {
        icon: IconName::FileText,
        tint: Tint::Amber,
        about: "让 Agent 查你的资料和以前的对话，回答里列出出处。",
        off_about: Some("已关闭：不再提供知识检索、@ 引用和以前的对话检索。资料、索引和已有引用都保留。"),
        points: &[
            (
                "agentContext",
                "注入对话",
                "新对话开场时带上 peregrine-knowledge 检索工具",
            ),
            (
                "backgroundTasks",
                "后台任务",
                "每 3 秒检查资料有没有变化，每 30 秒收录新的对话",
            ),
            ("mentions", "@ 引用", "输入 @ 时可选择本项目可用的知识库"),
            ("contextProviders", "发送前检索", "发送带引用的草稿时检索，并把相关片段及出处交给 Agent"),
        ],
        switch: Switch::Plugin,
        settings: Some((SettingsTab::Knowledge, "知识库设置")),
        check: None,
    },
};

const TICK: Duration = Duration::from_secs(3);

fn apply(ctx: &mut Ctx) -> Result<()> {
    ctx.agent_context(Knowledge);
    ctx.every("index", TICK, TICK, |root| {
        if let Err(error) = knowledge::refresh_changed(root) {
            log::debug!("skipping knowledge watch cycle: {error}");
        }
    });
    ctx.every("history", TICK, Duration::from_secs(30), |root| {
        if let Err(error) = history::refresh(root) {
            log::debug!("skipping history index: {error}");
        }
    });
    Ok(())
}

struct Knowledge;

impl AgentContext for Knowledge {
    fn contribute(&self, scope: &Scope<'_>, out: &mut Contribution) -> Result<()> {
        let library = scope.library;
        let on = (library.history && !scope.overrides.knowledge_off.contains(&history::base(scope.root, scope.project).id))
            || library.knowledge.iter().any(|base| {
                base.on
                    && base.scope.includes(scope.project)
                    && !scope.overrides.knowledge_off.contains(&base.id)
                    && library.owner_active(base.owner.as_deref(), scope.project, &scope.overrides.plugin_on)
            });
        if on {
            let root = scope.root.to_owned();
            let project = scope.project.to_owned();
            let disabled = scope.overrides.knowledge_off.clone();
            let plugin_on = scope.overrides.plugin_on.clone();
            out.servers.push(Server {
                name: "peregrine-knowledge".into(),
                gated: false,
                target: Box::new(move |_| {
                    Ok(BridgeTarget::Knowledge {
                        root,
                        project,
                        disabled,
                        plugin_on,
                    })
                }),
            });
        }
        Ok(())
    }
}
