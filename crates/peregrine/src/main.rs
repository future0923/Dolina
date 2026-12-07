mod agents;
mod assets;
mod attachment_media;
mod attachments;
mod automation;
mod commit_dialog;
mod context_usage;
mod git;
mod group;
mod handoff;
mod host;
mod mention;
mod message_refs;
mod model_config;
mod model_settings;
mod pane;
mod project;
mod queue_journal;
mod review;
mod running_feedback;
mod session;
mod settings;
mod slash;
mod store;
mod theme;
mod timeline;
mod voice;
mod widgets;
mod workspace;

use gpui_kit::component::TitleBar;
use gpui_kit::{AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px, size};

use crate::host::AgentHost;
use crate::workspace::Workspace;

fn main() {
    if let Some(status) = peregrine_update::helper() { std::process::exit(status); }
    let (update_health, _) = peregrine_update::arguments();
    #[cfg(target_os = "macos")]
    disable_font_smoothing();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("peregrine=info,agent_core=info,agent_pi=info,agent_codex=info,agent_acp=info")).init();

    gpui_kit::application().with_assets(assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        theme::load_fonts(cx);
        theme::apply(cx);
        cx.set_global(AgentHost::new());
        std::thread::spawn(host::prune_stage_logs);
        cx.bind_keys(workspace::key_bindings());
        #[cfg(feature = "ui-test")]
        workspace::bind_qa_resize(cx);
        cx.bind_keys(pane::key_bindings());
        cx.on_action(|_: &workspace::Quit, cx| cx.quit());

        let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(900.), px(560.))),
            titlebar: Some(TitlebarOptions {
                // Over the icon rail, level with the sidebar toggle.
                traffic_light_position: Some(point(px(18.), px(18.))),
                ..TitleBar::title_bar_options()
            }),
            ..TitleBar::window_options()
        };
        let window = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Workspace::new(window, cx)))
            .expect("failed to open the Peregrine window");
        cx.activate(true);
        if let Some(health) = update_health {
            let _ = window.0.update(cx, move |_, window, _| window.on_next_frame(move |_, _| health.ready()));
        }
    });
}

/// GPUI thickens light text on dark backgrounds when macOS font smoothing is on.
/// The design is drawn with thin antialiased strokes, so Peregrine opts out for
/// itself. GPUI reads this preference once, before the first glyph is drawn.
#[cfg(target_os = "macos")]
fn disable_font_smoothing() {
    use core_foundation::base::TCFType as _;
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;
    use core_foundation_sys::preferences::{CFPreferencesSetAppValue, kCFPreferencesCurrentApplication};

    let key = CFString::new("AppleFontSmoothing");
    let off = CFNumber::from(0i32);
    unsafe { CFPreferencesSetAppValue(key.as_concrete_TypeRef(), off.as_CFTypeRef(), kCFPreferencesCurrentApplication) };
}
