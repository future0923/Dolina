use super::*;
use crate::plugins::declarative::{self, Setting, Values};
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::base::Disableable as _;

pub(super) fn open(id: &str, window: &mut Window, cx: &mut App) {
    let Ok(state) = Library::load(&root()) else { return; };
    let Some(plugin) = state.plugins.iter().find(|plugin| plugin.id == id) else { return; };
    if plugin.declarations.settings.is_empty() { return; }
    let saved = plugin.declarations.values(state.plugin_settings.get(id));
    let view = cx.new(|cx| PluginSettings {
        id: id.into(), snapshot: plugin.dir.clone(), name: plugin.name.clone(),
        fields: plugin.declarations.settings.clone(), values: saved.clone(), saved,
        focus: cx.focus_handle(), error: None,
    });
    let focus = view.read(cx).focus.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        dialog.centered().entrance(DialogEntrance::Fade).close_button(false)
            .on_ok(|_, _, _| false)
            .width(px(580.).min(window.viewport_size().width - px(24.)))
            .bg(color(theme::DIALOG)).rounded(px(16.)).p_0().child(view.clone())
    });
    window.defer(cx, move |window, cx| window.focus(&focus, cx));
}

struct PluginSettings {
    id: String,
    snapshot: PathBuf,
    name: String,
    fields: Vec<Setting>,
    values: Values,
    saved: Values,
    focus: FocusHandle,
    error: Option<String>,
}

impl PluginSettings {
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saved == self.values { return; }
        match declarative::save_settings(&root(), &self.id, &self.snapshot, &self.values) {
            Ok(()) => {
                window.close_dialog(cx);
                window.push_notification(format!("已保存{}设置", self.name), cx);
            }
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    fn field(&self, setting: &Setting, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.values.get(&setting.key).unwrap_or(&setting.default).clone();
        let label = setting.choices.iter().find(|choice| choice.value == selected)
            .map(|choice| choice.label.clone()).unwrap_or_default();
        let owner = cx.entity().downgrade();
        let key = setting.key.clone();
        let title = setting.title.clone();
        let choices = setting.choices.clone();
        let dropdown = Button::new(format!("plugin-setting-{}", setting.key))
            .outline().w_full().h(px(36.)).text_size(px(13.))
            .accessibility_label(format!("{title}：{label}"))
            .child(h_flex().w_full().justify_between().gap(px(8.)).child(label)
                .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(color(theme::MUTED))))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                menu = menu.label(title.clone());
                for choice in &choices {
                    let owner = owner.clone();
                    let key = key.clone();
                    let value = choice.value.clone();
                    let label = choice.label.clone();
                    menu = menu.item(PopupMenuItem::element({
                        let label = label.clone();
                        move |_, _| div().child(label.clone())
                    }).accessibility_label(label).checked(choice.value == selected)
                        .on_click(move |_, _, cx| {
                            let _ = owner.update(cx, |view, cx| {
                                view.values.insert(key.clone(), value.clone());
                                view.error = None;
                                cx.notify();
                            });
                        }));
                }
                menu
            });
        v_flex().gap(px(6.))
            .child(div().text_size(px(13.)).child(setting.title.clone()))
            .child(dropdown)
            .when(!setting.description.is_empty(), |body| {
                body.child(div().text_size(px(12.)).line_height(relative(1.5)).text_color(color(theme::MUTED))
                    .child(setting.description.clone()))
            }).into_any_element()
    }
}

impl Render for PluginSettings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = format!("{} · 插件设置", self.name);
        let fields: Vec<_> = self.fields.iter().map(|field| self.field(field, cx)).collect();
        v_flex().id("declarative-plugin-settings").test_support().role(Role::Dialog).aria_label(title.clone())
            .track_focus(&self.focus).gap(px(16.)).text_color(color(theme::TEXT))
            .child(h_flex().px(px(18.)).pt(px(18.)).gap(px(8.)).text_size(px(15.)).font_weight(FontWeight::SEMIBOLD)
                .child(Icon::new(IconName::Settings).size(px(16.))).child(title))
            .child(v_flex().id("plugin-settings-fields").max_h((window.viewport_size().height - px(160.)).max(px(44.)))
                .overflow_y_scroll().px(px(18.)).pb(px(2.)).gap(px(12.)).children(fields))
            .children(self.error.as_ref().map(|error| div().px(px(18.)).text_size(px(12.)).text_color(color(theme::RED)).child(error.clone())))
            .child(h_flex().justify_end().gap(px(8.)).border_t_1().border_color(color(theme::LINE)).px(px(18.)).pt(px(14.)).pb(px(16.))
                .child(Button::new("plugin-settings-cancel").outline().label("取消")
                    .on_click(|_, window, cx| window.close_dialog(cx)))
                .child(Button::new("plugin-settings-save").primary().label("保存").disabled(self.saved == self.values)
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)))))
    }
}
