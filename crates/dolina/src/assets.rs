//! gpui-kit embeds only its component icons. The extra icons Dolina uses
//! are embedded here, and everything else falls back to gpui-kit's set.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Archive, ArrowRightLeft, AtSign, Brain, CircleQuestionMark, Cog, Clock, Columns2, Download, FilePlus, Film, FolderPlus, Gauge, GitBranch, GitCommitHorizontal, Image,
        GitFork, House, Keyboard, LayoutPanelLeft, ListFilter, Lock, Monitor, Pencil, Shield, ShieldCheck, ShieldX, SlidersHorizontal, Sparkle, Sparkles, SquarePen, SquareSlash, SquareTerminal, Terminal, TextAlignStart, Wrench,
        X, Zap, ChevronsDownUp, ArrowUpToLine, CornerDownRight, ListEnd, Pause, Trash, Key, Link, LogOut, Server,
        CircleCheck, Command, Diff, GitCompare, Tag, Target, WandSparkles, ArrowLeftRight, MessageCircle, Send, Users,
        ListChecks, Grid2x2, List, MessageSquare, Puzzle, Bot, Braces, Bug, FlaskConical, MessageSquareText, ScanEye, Scissors, Wand, Rows3, Columns3, SlidersVertical
    ]
);

/// Dolina's brand mark.
pub const MARK: &str = "icons/dolina-mark.png";
pub const OVERVIEW: &str = "icons/dolina-overview.svg";
pub use dolina_gpui::theme::PLUGIN_EMPTY_GLOW;
pub const COMMAND_GLOW: &str = "icons/dolina-command-glow.svg";
pub const HANDOFF_TOAST: &str = "icons/dolina-handoff-toast.svg";
/// The memory chart's bar and line styles.
pub const CHART_BARS: &str = "icons/dolina-chart-bars.svg";
pub const CHART_LINE: &str = "icons/dolina-chart-line.svg";

/// Icons a plugin manifest may name in `icon`, as kebab-case Lucide names.
pub fn plugin_icon(name: &str) -> Option<gpui_kit::assets::IconName> {
    use gpui_kit::assets::IconName as I;
    Some(match name {
        "flask-conical" => I::FlaskConical,
        "target" => I::Target,
        "file-text" => I::FileText,
        "server" => I::Server,
        "clock" => I::Clock,
        "refresh-cw" => I::RefreshCw,
        "grid-2x2" => I::Grid2x2,
        "bug" => I::Bug,
        "list-checks" => I::ListChecks,
        "wrench" => I::Wrench,
        "bot" => I::Bot,
        "puzzle" => I::Puzzle,
        "git-branch" => I::GitBranch,
        "monitor" => I::Monitor,
        "terminal" => I::Terminal,
        "shield-check" => I::ShieldCheck,
        "sparkles" => I::Sparkles,
        "message-square" => I::MessageSquare,
        _ => return None,
    })
}

/// Icon a plugin declared, or the generic plugin icon.
pub fn plugin_icon_or_default(name: Option<&str>) -> gpui_kit::assets::IconName {
    name.and_then(plugin_icon).unwrap_or(gpui_kit::assets::IconName::Grid2x2)
}

// Keep the persisted key, GPUI cache path and embedded SVG together.
macro_rules! team_marks {
    ($($name:literal),+ $(,)?) => {
        pub(crate) const TEAM_MARKS: &[(&str, &str, &[u8])] = &[$((
            $name, concat!("agents/team-", $name, ".svg"),
            include_bytes!(concat!("../assets/agents/team-", $name, ".svg"))
        )),+];
    };
}
team_marks!("orbit", "nova", "bloom", "pinwheel", "layers", "leaf",
            "sunset", "frost", "wings", "ruby", "summit", "honey");

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path.starts_with("agents/team-") {
            return Ok(TEAM_MARKS.iter().find(|(_, asset, _)| *asset == path)
                .map(|(_, _, svg)| Cow::Borrowed(*svg)));
        }
        // Brand marks from LobeHub/lobe-icons via Magpie. See assets/agents/LICENSE.
        match path {
            "agents/openrouter.svg" => return Ok(Some(Cow::Borrowed(include_bytes!("../assets/agents/openrouter.svg")))),
            "agents/deepseek.svg" => return Ok(Some(Cow::Borrowed(include_bytes!("../assets/agents/deepseek.svg")))),
            "agents/magpie.svg" => return Ok(Some(Cow::Borrowed(include_bytes!("../assets/agents/magpie.svg")))),
            "agents/pi.svg" => return Ok(Some(Cow::Borrowed(include_bytes!("../assets/agents/pi.svg")))),
            "agents/codex.svg" => return Ok(Some(Cow::Borrowed(include_bytes!("../assets/agents/codex.svg")))),
            "agents/opencode.svg" => return Ok(Some(Cow::Borrowed(include_bytes!("../assets/agents/opencode.svg")))),
            "agents/kimi.svg" => return Ok(Some(Cow::Borrowed(include_bytes!("../assets/agents/kimi.svg")))),
            "agents/claude.svg" => return Ok(Some(Cow::Borrowed(include_bytes!("../assets/agents/claude.svg")))),
            "agents/gemini.svg" => return Ok(Some(Cow::Borrowed(include_bytes!("../assets/agents/gemini.svg")))),
            _ => {}
        }
        if path == MARK {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/dolina-mark.png"))));
        }
        if path == OVERVIEW {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/dolina-overview.svg"))));
        }
        if path == PLUGIN_EMPTY_GLOW {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/plugin-empty-glow.svg"))));
        }
        if path == COMMAND_GLOW {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/dolina-command-glow.svg"))));
        }
        if path == HANDOFF_TOAST {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/dolina-handoff-toast.svg"))));
        }
        if path == CHART_BARS {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/dolina-chart-bars.svg"))));
        }
        if path == CHART_LINE {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/dolina-chart-line.svg"))));
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
