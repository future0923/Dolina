use super::*;
use crate::notifications::{Access, Key};
use crate::widgets::plain_button;
use gpui_kit::base::animation::cubic_bezier;

pub(super) fn page(
    ws: &Workspace,
    viewport: f32,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let alerts = &ws.alerts;
    let enabled = alerts.prefs.enabled;
    let narrow = viewport <= 720.;
    let button = |id: &'static str, label: &'static str| {
        plain_button(id, label)
            .h(px(26.))
            .px(px(10.))
            .rounded(px(7.))
            .text_size(px(12.))
            .role(Role::Button)
            .aria_label(label)
            .tab_index(0)
            .focus_visible(|s| s.border_color(color(theme::ACCENT_TEXT)))
            .test_support()
    };
    let heading = h_flex()
        .w_full()
        .justify_between()
        .mb(px(22.))
        .child(
            div()
                .text_size(px(22.))
                .line_height(px(31.))
                .font_weight(FontWeight::SEMIBOLD)
                .child("通知"),
        )
        .when(enabled && alerts.access.can_send(), |head| {
            head.child(
                button("notification-test", "发送测试通知")
                    .on_click(cx.listener(|ws, _, _, _| ws.alerts.test())),
            )
        });

    let row = |key: Key| {
        let on = alerts.prefs.get(key);
        let disabled = !enabled && key != Key::Enabled;
        let mut t = 1.;
        if let Some((changed, start)) = alerts.changed
            && changed == key
            && !cx.reduce_motion()
        {
            t = (start.elapsed().as_secs_f32() / 0.2).min(1.);
            if t < 1. {
                window.request_animation_frame();
            }
        }
        let position = cubic_bezier(0.2, 0.8, 0.2, 1.0)(t);
        let t = cubic_bezier(0.25, 0.1, 0.25, 1.0)(t);
        let position = if on { position } else { 1. - position };
        let control = div()
            .id(gpui_kit::SharedString::from(format!(
                "notification-{key:?}"
            )))
            .test_support()
            .role(Role::Switch)
            .aria_label(key.label())
            .aria_toggled(on.into())
            .relative()
            .flex_none()
            .w(px(30.))
            .h(px(18.))
            .rounded(px(9.))
            .bg(color(theme::SWITCH_OFF))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(9.))
                    .bg(color(theme::ACCENT))
                    .opacity(if on { t } else { 1. - t }),
            )
            .child(
                div()
                    .absolute()
                    .top(px(2.))
                    .left(px(2. + position * 12.))
                    .size(px(14.))
                    .rounded_full()
                    .bg(if on {
                        color(0xffffff)
                    } else {
                        color(theme::SWITCH_KNOB)
                    }),
            )
            .when(disabled, |d| d.opacity(0.4))
            .when(!disabled, |d| {
                d.tab_index(0)
                    .cursor_pointer()
                    .focus_visible(|s| {
                        s.shadow(vec![gpui_kit::BoxShadow {
                            color: color(theme::ACCENT_TEXT),
                            offset: gpui_kit::point(px(0.), px(0.)),
                            blur_radius: px(0.),
                            spread_radius: px(2.),
                            inset: false,
                        }])
                    })
                    .on_click(
                        cx.listener(move |ws, _, window, cx| ws.alerts.toggle(key, window, cx)),
                    )
            });
        let description = match key {
            Key::Enabled => Some("切到其他应用、最小化或隐藏窗口时，通过系统通知你。"),
            Key::Project => Some("通知不会显示对话、命令或文件路径。"),
            _ => None,
        };
        h_flex()
            .w_full()
            .gap(px(14.))
            .px(px(if narrow { 12. } else { 16. }))
            .py(px(if narrow { 10. } else { 13. }))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(20.))
                            .child(key.label()),
                    )
                    .when_some(description, |v, d| {
                        v.child(
                            div()
                                .text_size(px(12.5))
                                .line_height(relative(1.55))
                                .text_color(color(theme::MUTED))
                                .child(d),
                        )
                    }),
            )
            .child(control)
            .into_any_element()
    };
    let mut main = vec![row(Key::Enabled)];
    let groups = [
        (
            "需要你处理",
            vec![row(Key::Approval), row(Key::Question), row(Key::Failure)],
        ),
        (
            "完成提醒",
            vec![row(Key::Reply), row(Key::Team), row(Key::Automation)],
        ),
        ("声音与隐私", vec![row(Key::Sound), row(Key::Project)]),
    ];
    if enabled && alerts.access != Access::Ready {
        let access = alerts.access;
        let state = h_flex()
            .w_full()
            .gap(px(8.))
            .px(px(16.))
            .py(px(13.))
            .bg(color(theme::Tone::new(0x121213, 0xf4f4f6)))
            .child(
                Icon::new(Lucide::TriangleAlert)
                    .size(px(14.))
                    .text_color(color(theme::ORANGE)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.5))
                    .line_height(relative(1.55))
                    .text_color(color(theme::MUTED))
                    .child(access.message()),
            );
        let state = match access {
            Access::Blocked => state.child(
                button("notification-settings", "打开系统设置")
                    .child(Icon::new(Lucide::ExternalLink).size(px(12.)))
                    .on_click(|_, _, cx| {
                        cx.open_url(if cfg!(target_os = "macos") {
                            "x-apple.systempreferences:com.apple.Notifications-Settings.extension"
                        } else {
                            "ms-settings:notifications"
                        });
                    }),
            ),
            Access::Request | Access::Unavailable | Access::Missing => state.child(
                button(
                    "notification-check",
                    if access == Access::Request {
                        "请求权限"
                    } else {
                        "重新检测"
                    },
                )
                .on_click(cx.listener(move |ws, _, _, cx| {
                    ws.alerts.check(access == Access::Request);
                    cx.notify();
                })),
            ),
            _ => state,
        };
        main.push(state.into_any_element());
    }
    let card = |rows| {
        list(rows).when(!theme::is_dark(), |v| {
            v.bg(color(theme::MAIN)).border_color(color(theme::LINE))
        })
    };
    let mut page = v_flex().w_full().child(heading).child(card(main));
    for (label, rows) in groups {
        page = page
            .child(group(label, None, "").mt(px(22.)).line_height(px(18.)))
            .child(card(rows));
    }
    page.into_any_element()
}
