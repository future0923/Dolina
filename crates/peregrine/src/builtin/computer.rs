use gpui_kit::assets::IconName;

use crate::extensions::{BridgeTarget, Result, computer};
use crate::plugins::{
    AgentContext, Card, ComposerActions, ComposerButton, ComposerRow, Contribution, Ctx, Fix,
    Manifest, Scope, Server, Switch, Tint, Warning,
};
use crate::session::Session;
use crate::settings::SettingsTab;
use crate::workspace::Workspace;

pub(super) const PAGE: crate::plugins::settings_pages::Page = crate::plugins::settings_pages::Page {
    tab: SettingsTab::Computer,
    render: crate::extensions::settings::computer_page,
};

pub(super) static MANIFEST: Manifest = Manifest {
    id: "peregrine.computer",
    name: "电脑控制",
    api: "^1",
    requires: &["approval"],
    provides: &["computer"],
    apply,
    card: Card {
        icon: IconName::Monitor,
        tint: Tint::Slate,
        about: "让 Agent 打开应用、看窗口、点按钮、输入。第一次用到某个应用时先问你，随时可以停止控制。",
        off_about: None,
        points: &[
            (
                "agentContext",
                "注入对话",
                "给单聊带上电脑控制工具；每个应用第一次使用前问你",
            ),
            (
                "composerActions",
                "输入框",
                "在输入框「扩展」里查看正在操作的应用、停止控制",
            ),
        ],
        switch: Switch::Plugin,
        settings: Some((SettingsTab::Computer, "电脑操控设置")),
        check: Some(check),
    },
};

/// The control component is missing, or macOS hasn't given Peregrine
/// Accessibility and Screen Recording yet.
fn check() -> Option<Warning> {
    if computer::driver().is_none() {
        return Some(Warning {
            label: "缺少电脑控制组件",
            action: "查看说明",
            icon: IconName::ExternalLink,
            fix: Fix::Open(computer::GUIDE),
            done: "已在浏览器打开说明，装好后回到这里即可",
        });
    }
    computer::needs_grant()?.then_some(Warning {
        label: "需要系统权限",
        action: "开启权限",
        icon: IconName::Shield,
        fix: Fix::Run(computer::grant),
        done: "按窗口里的步骤，把 Peregrine 拖进系统设置的列表",
    })
}

fn apply(ctx: &mut Ctx) -> Result<()> {
    ctx.agent_context(Computer);
    ctx.composer_actions(Computer);
    Ok(())
}

struct Computer;

impl ComposerActions for Computer {
    fn rows(&self, session: &Session) -> Vec<ComposerRow> {
        let row = |detail: String, button| ComposerRow {
            group: "电脑控制",
            icon: IconName::Monitor,
            title: "正在操作",
            detail,
            button,
        };
        if let Some(app) = session.computer_app().filter(|_| session.status() != crate::session::Status::Idle) {
            return vec![row(
                app.to_owned(),
                ComposerButton {
                    id: "stop-computer-control",
                    label: "停止控制",
                    run: |session, _, cx| session.update(cx, |state, cx| state.stop_computer(cx)),
                },
            )];
        }
        vec![row(
            "没有。Agent 第一次用到某个应用时会先问你。".into(),
            ComposerButton {
                id: "manage-computer-apps",
                label: "管理",
                run: |_, window, cx| {
                    Workspace::with_global(window, cx, |workspace, window, cx| {
                        workspace.show_settings(SettingsTab::Computer, window, cx)
                    });
                },
            },
        )]
    }
}

impl AgentContext for Computer {
    fn contribute(&self, scope: &Scope<'_>, out: &mut Contribution) -> Result<()> {
        if scope.group || scope.read_only || std::env::var_os("PEREGRINE_ACCEPTANCE_PROFILE").is_some() {
            return Ok(());
        }
        let Some(driver) = computer::ready() else {
            return Ok(());
        };
        let grant = computer::Grant::new(scope.root, driver)?;
        computer::ensure_service(&grant.driver)?;
        let root = scope.root.to_owned();
        out.instructions.push(computer::INSTRUCTIONS.into());
        out.servers.push(Server {
            name: computer::SERVER.into(),
            gated: true,
            target: Box::new(move |gate| {
                let gate = gate.ok_or("电脑控制缺少审批通道")?;
                Ok(BridgeTarget::Computer { root, grant, gate })
            }),
        });
        Ok(())
    }
}
