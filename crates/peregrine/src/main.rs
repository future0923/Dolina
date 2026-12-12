mod agents;
mod assets;
mod attachment_media;
mod attachments;
mod automation;
mod builtin;
mod commit_dialog;
mod context_usage;
mod covered_window;
mod extensions;
mod git;
mod group;
mod handoff;
mod host;
mod mention;
mod message_refs;
mod model_config;
mod model_settings;
mod pane;
mod plugins;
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
mod task_sources;
mod task_card;
mod message_blocks;
#[cfg(target_os = "macos")]
mod acceptance;
mod voice;
mod widgets;
mod workspace;

use gpui_kit::component::TitleBar;
use gpui_kit::{AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px, size};

use crate::host::AgentHost;
use crate::workspace::Workspace;

fn main() {
    // A Worker's sandbox helper on Linux and Windows: confine, then run Node.
    if std::env::args_os().nth(1).is_some_and(|arg| arg == peregrine_sandbox::FLAG) {
        let rules = std::env::args().nth(2).unwrap_or_default();
        std::process::exit(peregrine_sandbox::run(&rules));
    }
    #[cfg(target_os = "macos")]
    acceptance::enter().expect("无法启动独立验收实例");
    let mut args = std::env::args_os().skip(1);
    let mode = args.next();
    if mode.as_deref().is_some_and(|arg| arg == extensions::computer::PROBE_ARG) {
        extensions::computer::print_probe();
        return;
    }
    if mode.as_deref().is_some_and(|arg| arg == "--plugin-worker-types") {
        print!("{}", peregrine_plugin_api::typescript());
        return;
    }
    if mode.as_deref().is_some_and(|arg| arg == "--plugin-worker-schema") {
        println!("{}", serde_json::to_string_pretty(&peregrine_plugin_api::manifest_schema()).unwrap());
        return;
    }
    if mode.as_deref().is_some_and(|arg| arg == "--plugin-worker-watch") {
        if let Err(error) = plugins::watch_worker_dev(args) {
            eprintln!("{error}"); std::process::exit(1);
        }
        return;
    }
    if mode.as_deref().is_some_and(|arg| arg == "--plugin-worker-dev") {
        match plugins::run_worker_dev(args) {
            Ok(result) => println!("{result}"),
            Err(error) => { eprintln!("{error}"); std::process::exit(1); }
        }
        return;
    }
    if mode.as_deref().is_some_and(|arg| arg == "--mcp-bridge") {
        let result = args.next().ok_or_else(|| "缺少 MCP 清单路径".to_owned())
            .and_then(|path| extensions::run_bridge(std::path::Path::new(&path)));
        if let Err(error) = result { eprintln!("{error}"); std::process::exit(1); }
        return;
    }
    if mode.as_deref().is_some_and(|arg| arg == "--plugin-host") {
        let result = (|| {
            let manifest = args.next().ok_or("缺少插件清单路径")?;
            let digest = args.next().and_then(|arg| arg.into_string().ok()).ok_or("缺少插件快照校验值")?;
            extensions::run_plugin_host(std::path::Path::new(&manifest), &digest)
        })();
        if let Err(error) = result { eprintln!("{error}"); std::process::exit(1); }
        return;
    }
    if let Some(status) = peregrine_update::helper() { std::process::exit(status); }
    let (update_health, _) = peregrine_update::arguments();
    if mode.as_deref().is_some_and(|arg| arg == "--install-plugin") {
        let result = (|| {
            let data = std::path::PathBuf::from(
                args.next().ok_or("缺少 --data-dir 路径")?,
            );
            let source = std::path::PathBuf::from(
                args.next().ok_or("缺少插件源路径")?,
            );
            let draft = extensions::catalog::plugin_source(source.to_str().ok_or("插件路径不是 UTF-8")?)?;
            let id = draft.plugin.id.clone();
            extensions::catalog::install_plugin(&data, draft)?;
            println!("installed {id}");
            Ok::<(), String>(())
        })();
        if let Err(error) = result { eprintln!("{error}"); std::process::exit(1); }
        return;
    }
    #[cfg(target_os = "macos")]
    disable_font_smoothing();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("peregrine=info,agent_core=info,agent_pi=info,agent_codex=info,agent_acp=info")).init();

    gpui_kit::application().with_assets(assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        theme::load_fonts(cx);
        theme::apply(cx);
        agents::reload_plugins();
        cx.set_global(AgentHost::new());
        std::thread::spawn(host::prune_stage_logs);
        extensions::knowledge::start_maintenance(extensions::root());
        plugins::start(&extensions::root());
        cx.on_app_quit(|cx| {
            cx.background_spawn(async {
                extensions::shutdown_pool();
                extensions::computer::shutdown();
            })
        })
        .detach();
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
