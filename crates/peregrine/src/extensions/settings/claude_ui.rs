use super::*;
use gpui_kit::component::{button::ButtonVariants as _, checkbox::Checkbox};
use gpui_kit::base::Disableable as _;
use gpui_kit::Toggled;
use crate::extensions::{Plugin, claude_plugin::{self, Hook, Subagent}};

const AGENT_SUPPORT: &str = "Claude Code、OpenCode、Codex、Gemini 对话可用";
const ACKNOWLEDGE: &str = "我知道它会在我的电脑上运行上面的命令";

pub(crate) fn mark(name: &str, description: &str, tint: Option<&str>, compact: bool) -> Div {
    let words = format!("{name} {description}").to_lowercase();
    let matches = |terms: &[&str]| terms.iter().any(|term| words.contains(term));
    let glyph = if matches(&["fail", "error", "bug", "错误", "异常"]) { IconName::Bug }
        else if matches(&["test", "测试"]) { IconName::FlaskConical }
        else if matches(&["type", "类型"]) { IconName::Braces }
        else if matches(&["comment", "注释", "文档"]) { IconName::MessageSquareText }
        else if matches(&["simplif", "refactor", "简化", "精简", "重构"]) { IconName::Scissors }
        else if matches(&["secur", "安全"]) { IconName::Shield }
        else if matches(&["review", "审查"]) { IconName::ScanEye }
        else if matches(&["explor", "search", "查找", "搜索"]) { IconName::Search }
        else { IconName::Bot };
    let tones = [
        ("red", theme::RED), ("orange", theme::ORANGE), ("yellow", theme::ACCENT_TEXT),
        ("green", theme::GREEN), ("blue", theme::BLUE), ("purple", theme::Tone::new(0xa98bf2, 0x7650d8)),
        ("pink", theme::Tone::new(0xec7fb5, 0xc2407f)), ("cyan", theme::Tone::new(0x4cc3c0, 0x12858a)),
    ];
    let hash = name.encode_utf16().fold(7u32, |hash, char| hash.wrapping_mul(31).wrapping_add(u32::from(char)));
    let shade = tones.iter().find(|(name, _)| Some(*name) == tint).unwrap_or(&tones[hash as usize % tones.len()]).1;
    h_flex().size(px(if compact { 20. } else { 26. })).flex_none().justify_center()
        .rounded(px(if compact { 6. } else { 8. })).bg(theme::alpha(shade, 0.14))
        .child(Icon::new(glyph).size(px(if compact { 12. } else { 14. })).text_color(color(shade)))
}

fn detail(text: impl Into<SharedString>) -> Div {
    div().text_size(px(12.)).text_color(color(theme::MUTED)).child(text.into())
}

fn codex_tool_note() -> Div {
    div().text_size(px(12.)).line_height(px(18.)).text_color(color(theme::FAINT))
        .child("Codex 不能按工具关掉终端，这些子 Agent 在 Codex 对话里运行命令时照常走沙箱和审批")
}

fn tag(text: impl Into<SharedString>, warning: bool) -> Div {
    h_flex().min_h(px(19.)).gap(px(4.)).px(px(6.)).rounded(px(6.)).text_size(px(11.))
        .bg(if warning { theme::alpha(theme::ACCENT, 0.1) } else { color(theme::RAISED) })
        .text_color(color(if warning { theme::ACCENT_TEXT } else { theme::MUTED }))
        .when(warning, |item| item.child(Icon::new(IconName::TriangleAlert).size(px(10.))))
        .child(text.into())
}

fn tiles(agents: &[Subagent], previous: Option<&Plugin>, columns: usize) -> Div {
    v_flex().gap(px(6.)).children(agents.chunks(columns).map(|agents| {
        h_flex().gap(px(6.)).children(agents.iter().map(|agent| {
            let added = previous.is_some_and(|plugin| !plugin.claude.agents.iter().any(|old| old.name == agent.name));
            h_flex().flex_1().min_w_0().gap(px(10.)).px(px(8.)).py(px(7.)).rounded(px(9.)).bg(color(theme::RAISED))
                .child(mark(&agent.name, &agent.description, agent.color.as_deref(), false))
                .child(v_flex().min_w_0().flex_1()
                    .child(h_flex().gap(px(6.)).min_w_0()
                        .child(div().min_w_0().whitespace_nowrap().text_ellipsis().text_size(px(13.)).child(agent.name.clone()))
                        .when(added, |row| row.child(tag("新增", true).flex_none())))
                    .child(detail(agent.description.clone()).whitespace_nowrap().text_ellipsis()))
        })).children((agents.len()..columns).map(|_| div().flex_1()))
    }))
}

fn list_row(icon: IconName, title: Div, subtitle: Div, dim: bool) -> Div {
    h_flex().items_center().gap(px(12.)).px(px(12.)).py(px(9.)).min_h(px(50.))
        .border_b_1().border_color(color(theme::LINE_SOFT))
        .child(h_flex().size(px(32.)).flex_none().justify_center().rounded(px(9.))
            .bg(if icon == IconName::Grid2x2 { theme::alpha(theme::ACCENT, 0.12) } else { color(theme::RAISED) })
            .child(Icon::new(icon).size(px(16.)).text_color(color(if icon == IconName::Grid2x2 { theme::ACCENT_TEXT } else { theme::TEXT_2 }))))
        .child(v_flex().flex_1().min_w_0().gap(px(3.)).when(dim, |body| body.opacity(0.6))
            .child(title.text_size(px(13.5))).child(subtitle))
}

fn hook_row(hook: &Hook, status: Option<(&'static str, bool)>, dim: bool, cx: &App) -> Div {
    let title = h_flex().flex_wrap().gap(px(6.))
        .child(hook.label().to_owned())
        .child(tag(if hook.host_runs() { "所有 Agent" } else { "仅 Claude Code 对话" }, false))
        .when_some(status, |row, (text, warning)| row.child(tag(text, warning)));
    list_row(IconName::Zap, title, detail(hook.command.clone()).font_family(crate::timeline::mono(cx)), dim)
}

fn list_frame() -> Div {
    v_flex().rounded(px(10.)).border_1().border_color(color(theme::LINE_SOFT)).bg(color(theme::DIALOG_FIELD)).overflow_hidden()
}

pub(super) fn is_claude(plugin: &Plugin) -> bool {
    plugin.claude.imported || !plugin.claude_commands.is_empty() || !plugin.claude.agents.is_empty() || !plugin.claude.hooks.is_empty()
}

pub(super) fn needs_ack(draft: &catalog::PluginDraft) -> bool {
    draft.plugin.claude_commands.iter().any(|command| !command.inline.is_empty())
        || draft.mcp.iter().any(|service| matches!(service.transport, Transport::Stdio { .. }))
}

pub(super) fn controls(plugin: &Plugin, viewport: f32, cx: &mut Context<Workspace>) -> Div {
    let on = plugin.claude.hooks_on;
    let columns = if viewport > 1110. { 3 } else if viewport > 780. { 2 } else { 1 };
    let reviewed = plugin.clone();
    let toggle = std::rc::Rc::new(move |window: &mut Window, cx: &mut Context<Workspace>| {
        if on { show_result(claude_plugin::set_hooks(&root(), &reviewed, false), window, cx); }
        else { open(FormKind::ClaudeHooks(reviewed.clone()), window, cx); }
    });
    let keyboard = toggle.clone();
    v_flex().gap(px(14.)).pt(px(14.)).border_t_1().border_color(color(theme::LINE_SOFT))
        .when(!plugin.claude.agents.is_empty(), |section| section
            .child(v_flex().gap(px(8.))
                .child(h_flex().flex_wrap().gap(px(8.)).child(detail("子 Agent").flex_none()).child(detail(AGENT_SUPPORT)))
                .child(tiles(&plugin.claude.agents, None, columns)).child(codex_tool_note())))
        .when(!plugin.claude.hooks.is_empty(), |section| section
            .child(v_flex().gap(px(8.))
                .child(h_flex().gap(px(8.))
                    .child(detail("对话钩子").flex_none())
                    .child(detail(if on { "已打开 · 新启动或重启的对话生效" } else { "已关闭 · 打开前会再确认" }).flex_1().min_w_0())
                    .child(h_flex().id(format!("claude-hook-switch-{}", plugin.id)).test_support()
                        .role(Role::Switch).aria_label("对话钩子").aria_toggled(if on { Toggled::True } else { Toggled::False }).tab_index(0).flex_none().cursor_pointer()
                        .focus_visible(|item| item.opacity(0.68))
                        .child(crate::widgets::switch(on))
                        .on_click(cx.listener(move |_, _, window, cx| toggle(window, cx)))
                        .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                keyboard(window, cx);
                            }
                        }))))
                .child(list_frame().children(plugin.claude.hooks.iter().map(|hook| hook_row(hook, None, !on, cx))))))
}

fn warning(text: &'static str) -> Div {
    h_flex().items_start().px(px(11.)).py(px(9.)).gap(px(8.)).rounded(px(10.)).border_1()
        .border_color(theme::alpha(theme::ORANGE, 0.25)).bg(theme::alpha(theme::ORANGE, 0.08))
        .child(Icon::new(IconName::TriangleAlert).size(px(14.)).flex_none().text_color(color(theme::ORANGE)))
        .child(detail(text).flex_1().text_color(color(theme::TEXT_2)))
}

fn review(draft: &catalog::PluginDraft, previous: Option<&Plugin>, columns: usize, cx: &App) -> Div {
    let plugin = &draft.plugin;
    let title = |text| h_flex().flex_wrap().gap(px(7.)).child(text);
    let source = match plugin.source {
        Some(super::super::PluginSource::Market { .. }) => "市场",
        Some(super::super::PluginSource::Direct { ref location }) if !Path::new(location).is_absolute() => "Git",
        _ => "本地文件夹",
    };
    let mut items = list_frame()
        .child(list_row(IconName::Grid2x2, title(plugin.name.clone()),
            detail(format!("{} · Claude 插件格式 · {source}", plugin.version)), false));
    for command in &plugin.claude_commands {
        let label = format!("/{}:{}", plugin.id, command.name);
        items = items.child(list_row(IconName::WandSparkles, title(label.clone()).font_family(crate::timeline::mono(cx)).child(tag("只能用 /", false)),
            detail(command.description.clone()), false));
        let old = previous.and_then(|plugin| plugin.claude_commands.iter().find(|old| old.name == command.name));
        for (index, script) in command.inline.iter().enumerate() {
            let old = old.and_then(|command| command.inline.get(index));
            let changed = previous.is_some() && old != Some(script);
            let when = if changed { old.map_or("新命令".into(), |old| format!("上一版：{old}")) }
                else { format!("每次发送 {label} 前在项目目录运行") };
            items = items.child(list_row(IconName::SquareTerminal,
                title(script.clone()).font_family(crate::timeline::mono(cx)).child(tag(if changed { "有变化" } else { "本机命令" }, true)),
                detail(when), false));
        }
    }
    if !plugin.claude.agents.is_empty() {
        items = items.child(v_flex().gap(px(9.)).p(px(12.))
            .border_b_1().border_color(color(theme::LINE_SOFT))
            .child(title(format!("{} 个子 Agent", plugin.claude.agents.len())).text_size(px(13.5)).child(tag(AGENT_SUPPORT, false)))
            .child(tiles(&plugin.claude.agents, previous, columns)).child(codex_tool_note()));
    }
    let changed_hooks = previous.is_some_and(|old| claude_plugin::hooks_changed(old, plugin));
    for hook in &plugin.claude.hooks {
        let status = if previous.is_some_and(|old| !old.claude.hooks.contains(hook)) { Some(("有变化 · 更新后关闭", true)) }
            else if changed_hooks && previous.is_some_and(|old| old.claude.hooks_on) { Some(("更新后关闭", true)) }
            else if previous.is_none() { Some(("默认关闭", false)) } else { None };
        items = items.child(hook_row(hook, status, false, cx));
    }
    for service in &draft.mcp {
        items = items.child(list_row(IconName::Server, title(service.name.clone()), detail(service.transport.label()), false));
    }
    for skill in &draft.skills {
        items = items.child(list_row(IconName::WandSparkles, title(skill.name.clone()), detail("技能"), false));
    }
    for base in &draft.knowledge {
        items = items.child(list_row(IconName::FileText, title(base.name.clone()),
            detail(draft.knowledge_urls.get(&base.id).cloned().unwrap_or_else(|| "知识库".into())), false));
    }
    if !draft.ignored.is_empty() {
        items = items.child(list_row(IconName::Minus, title(format!("跳过 {} 项", draft.ignored.len())), detail(draft.ignored.join("\n")), true));
    }
    v_flex().gap(px(8.))
        .child(h_flex().flex_wrap().gap(px(8.)).child(detail(previous.map_or("它会带来什么".into(), |old| format!("{} → {} 之后会带来什么", old.version, plugin.version))))
            .child(detail(if previous.is_some() { "有变化的项单独标出" } else { "装之前先看清楚" }).text_color(color(theme::FAINT))))
        .child(items)
        .when(!plugin.claude_commands.is_empty(), |section| section.child(detail("斜杠命令按当前对话的模型和权限运行。")))
        .when(needs_ack(draft) || changed_hooks, |section| section.child(warning(
            if changed_hooks { "更新后钩子回到关闭。确认更新前继续使用旧版本。" }
            else { "上面标出的本机命令会在你的电脑上运行。对话钩子安装时关闭，可在插件设置里打开。" }
        )))
}

impl Form {
    pub(super) fn render_claude(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (title, body, icon, action_label, cancel, needs_ack) = match &self.kind {
            FormKind::ClaudeHooks(plugin) => (
                "打开对话钩子？".to_owned(),
                v_flex().gap(px(10.))
                    .child(h_flex().flex_wrap().gap(px(8.)).child(detail("会运行的命令")).child(detail(format!("{} {}", plugin.name, plugin.version))))
                    .child(list_frame().children(plugin.claude.hooks.iter().map(|hook| hook_row(hook, None, false, cx))))
                    .child(warning("钩子在你的电脑上运行，能读到每条要发送的消息，也能拦下它。新启动或重启的对话生效，随时可以在插件设置里关闭。")),
                IconName::Zap, "打开钩子", "取消", false,
            ),
            FormKind::PluginConfirm(draft) => {
                let draft = draft.lock().ok()?;
                let draft = draft.as_ref()?;
                if !is_claude(&draft.plugin) { return None; }
                let state = Library::load(&root()).ok();
                let previous = state.as_ref().and_then(|state| state.plugins.iter().find(|old| old.id == draft.plugin.id));
                let update = previous.is_some();
                let columns = if f32::from(window.viewport_size().width) >= 620. { 2 } else { 1 };
                (format!("{}插件「{}」", if update { "更新" } else { "安装" }, draft.plugin.name), review(draft, previous, columns, cx),
                    if update { IconName::RefreshCw } else { IconName::Download }, if update { "更新" } else { "安装" },
                    if update { "保留旧版" } else { "取消" }, needs_ack(draft))
            }
            _ => return None,
        };
        let enabled = !self.busy && (!needs_ack || self.claude_ack);
        Some(v_flex().id("claude-review").test_support().track_focus(&self.focus)
            .on_key_down(cx.listener(|form, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "enter" && (event.keystroke.modifiers.platform || cfg!(not(target_os = "macos")) && event.keystroke.modifiers.control) {
                    cx.stop_propagation(); form.go(window, cx);
                }
            }))
            .child(h_flex().px(px(18.)).pt(px(18.)).pb(px(14.)).gap(px(8.)).text_size(px(15.)).font_weight(FontWeight::SEMIBOLD)
                .child(Icon::new(icon).size(px(16.))).child(title))
            .child(v_flex().id("claude-review-body").overflow_y_scroll()
                .max_h(px((f32::from(window.viewport_size().height) - 195.).max(100.))).px(px(18.)).pb(px(6.)).gap(px(10.))
                .child(body)
                .when(needs_ack, |body| body.child(Checkbox::new("claude-review-ack")
                    .checked(self.claude_ack).disabled(self.busy).accessibility_label(ACKNOWLEDGE)
                    .text_size(px(13.)).child(detail(ACKNOWLEDGE).text_color(color(theme::TEXT_2))
                        .id(if self.claude_ack { "claude-review-checked" } else { "claude-review-unchecked" }).test_support())
                    .on_change(cx.listener(|form, checked, _, cx| { form.claude_ack = *checked; cx.notify(); }))))
                .when_some(self.error.clone(), |body, error| body.child(detail(error).text_color(color(theme::RED)))))
            .child(h_flex().justify_end().gap(px(8.)).border_t_1().border_color(color(theme::LINE_SOFT)).px(px(18.)).pt(px(14.)).pb(px(16.))
                .child(Button::new("claude-review-cancel").outline().label(cancel).on_click(|_, window, cx| window.close_dialog(cx)))
                .child(Button::new("claude-review-confirm").primary().disabled(!enabled).accessibility_label(action_label)
                    .child(h_flex().gap(px(6.)).child(action_label).child(div().opacity(0.65).text_size(px(11.)).child("⌘↵")))
                    .on_click(cx.listener(|form, _, window, cx| form.go(window, cx)))))
            .into_any_element())
    }
}
