use gpui_kit::assets::IconName;

use crate::plugins::{Card, ComposerActions, ComposerToolbar, Ctx, Manifest, Switch, Tint};

pub(super) static MANIFEST: Manifest = Manifest {
    id: "peregrine.voice",
    name: "语音输入",
    api: "^1",
    requires: &[],
    provides: &[],
    apply,
    card: Card {
        icon: IconName::Mic,
        tint: Tint::Slate,
        about: "输入框底栏的麦克风。说的话转成文字放进草稿，不会自动发送。",
        off_about: Some("已关闭：输入框不再显示麦克风。系统里的麦克风授权不受影响。"),
        points: &[("composerActions", "输入框按钮", "底栏的麦克风；窄窗时收进「添加」菜单")],
        switch: Switch::Plugin,
        settings: None,
        check: None,
    },
};

fn apply(ctx: &mut Ctx) -> crate::extensions::Result<()> {
    ctx.composer_actions(Voice);
    Ok(())
}

struct Voice;

impl ComposerActions for Voice {
    fn toolbar(&self) -> Option<ComposerToolbar> {
        Some(ComposerToolbar { id: "mic", title: "语音输入", icon: IconName::Mic, run: crate::pane::Pane::open_voice })
    }
}
