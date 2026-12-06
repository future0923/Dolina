//! gpui-kit embeds only its component icons. The extra icons Peregrine uses
//! are embedded here, and everything else falls back to gpui-kit's set.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Archive, ArrowRightLeft, AtSign, Brain, CircleQuestionMark, Cog, Clock, Columns2, Download, FilePlus, Film, FolderPlus, Gauge, GitBranch, GitCommitHorizontal, Image,
        GitFork, House, Keyboard, LayoutPanelLeft, ListFilter, Lock, Monitor, Pencil, Shield, ShieldCheck, ShieldX, SlidersHorizontal, Sparkle, Sparkles, SquarePen, SquareSlash, SquareTerminal, Terminal, TextAlignStart, Wrench,
        X, Zap, ChevronsDownUp, ArrowUpToLine, CornerDownRight, ListEnd, Pause, Trash, Key, Link, LogOut, Server,
        CircleCheck, Command, GitCompare, Tag, Target, WandSparkles, ArrowLeftRight, MessageCircle, Users
    ]
);

/// Peregrine's brand mark, drawn in the current text color.
pub const MARK: &str = "icons/peregrine-mark.svg";
pub const OVERVIEW: &str = "icons/peregrine-overview.svg";
pub const COMMAND_GLOW: &str = "icons/peregrine-command-glow.svg";
pub const HANDOFF_TOAST: &str = "icons/peregrine-handoff-toast.svg";

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == MARK {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/peregrine-mark.svg"))));
        }
        if path == OVERVIEW {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/peregrine-overview.svg"))));
        }
        if path == COMMAND_GLOW {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/peregrine-command-glow.svg"))));
        }
        if path == HANDOFF_TOAST {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/peregrine-handoff-toast.svg"))));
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
