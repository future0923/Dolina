//! The agent registry: the one place that names agents. Everything else asks
//! an agent's descriptor or adapter.

use agent_core::{AgentAdapter, AgentDescriptor};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    Pi,
    Codex,
    OpenCode,
    Claude,
    Gemini,
}

impl AgentKind {
    pub const ALL: [Self; 5] = [Self::Pi, Self::Codex, Self::OpenCode, Self::Claude, Self::Gemini];

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|agent| agent.descriptor().id == id)
    }

    pub fn adapter(self) -> &'static dyn AgentAdapter {
        match self {
            AgentKind::Pi => &agent_pi::PI,
            AgentKind::Codex => &agent_codex::CODEX,
            AgentKind::OpenCode => &agent_acp::OPENCODE,
            AgentKind::Claude => &agent_claude::CLAUDE,
            AgentKind::Gemini => &agent_acp::GEMINI,
        }
    }

    pub fn descriptor(self) -> &'static AgentDescriptor {
        self.adapter().descriptor()
    }

    /// What to do when the agent is not installed.
    pub fn missing_hint(self) -> &'static str {
        match self {
            AgentKind::Pi => "找不到 pi。运行 script/fetch-pi.sh 下载，或设置 PEREGRINE_PI_BIN。",
            AgentKind::Codex => "找不到 Codex。安装 Codex CLI 或设置 PEREGRINE_CODEX_BIN。",
            AgentKind::OpenCode => {
                "找不到 OpenCode。安装 OpenCode CLI 或设置 PEREGRINE_OPENCODE_BIN。"
            }
            AgentKind::Claude => "找不到 Claude Code。安装 Claude CLI 或设置 PEREGRINE_CLAUDE_BIN。",
            AgentKind::Gemini => "找不到 Gemini CLI。安装 Gemini CLI 或设置 PEREGRINE_GEMINI_BIN。",
        }
    }

    /// What to do when the agent has no model to use.
    pub fn no_models_hint(self) -> &'static str {
        match self {
            AgentKind::Pi => {
                "pi 还没有可用的模型。在终端运行 pi 并执行 /login，或配置 models.json。"
            }
            AgentKind::Codex => "Codex 还没有可用的模型。请检查 Codex CLI 的登录或服务商配置。",
            AgentKind::OpenCode => {
                "OpenCode 还没有可用的模型。在终端运行 opencode auth login 登录，或配置服务商。"
            }
            AgentKind::Claude => "Claude Code 还没有可用的模型。请运行 claude auth login 或检查原生服务商配置。",
            AgentKind::Gemini => "Gemini CLI 还没有可用的模型。请在终端运行 gemini 登录或检查模型配置。",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentSetup {
    pub name: &'static str,
    pub cli: &'static str,
    pub mark: &'static str,
    pub bg: u32,
    pub fg: u32,
    pub about: &'static str,
    pub install: Option<&'static str>,
}

impl AgentKind {
    pub fn setup(self) -> AgentSetup {
        match self {
            Self::Pi => AgentSetup {
                name: "pi",
                cli: "pi",
                mark: "π",
                bg: 0x2b3340,
                fg: 0xa9bcd8,
                about: "模型和密钥用 pi 自己的配置",
                install: Some("npm install -g --ignore-scripts @earendil-works/pi-coding-agent"),
            },
            Self::Codex => AgentSetup {
                name: "Codex",
                cli: "codex",
                mark: "C",
                bg: 0x31433b,
                fg: 0xbbd8c8,
                about: "登录和模型用 Codex 自己的配置",
                install: Some("npm install -g @openai/codex"),
            },
            Self::OpenCode => AgentSetup {
                name: "OpenCode",
                cli: "opencode",
                mark: "O",
                bg: 0x38383d,
                fg: 0xd6d6da,
                about: "开源编码 Agent，模型和密钥用它自己的配置",
                install: Some("npm install -g @opencode/cli"),
            },
            Self::Claude => AgentSetup {
                name: "Claude Code",
                cli: "claude",
                mark: "✳",
                bg: 0x48382d,
                fg: 0xe3bd9b,
                about: "Anthropic 的编码 Agent，用 Claude 订阅或 API Key 登录",
                install: Some("npm install -g @anthropic-ai/claude-code"),
            },
            Self::Gemini => AgentSetup {
                name: "Gemini CLI",
                cli: "gemini",
                mark: "G",
                bg: 0x2d3450,
                fg: 0xb3c3f5,
                about: "使用 Gemini CLI 自己的登录和模型配置",
                install: Some("npm install -g @google/gemini-cli"),
            },
        }
    }
}

/// Catalog entries intentionally have no adapter; discovery cannot make them runnable.
pub const CANDIDATES: &[AgentSetup] = &[
    AgentSetup {
        name: "Cursor Agent",
        cli: "cursor-agent",
        mark: "C",
        bg: 0x38383d,
        fg: 0xd6d6da,
        about: "Peregrine 暂时无法驱动这个 Agent",
        install: None,
    },
    AgentSetup {
        name: "Goose",
        cli: "goose",
        mark: "G",
        bg: 0x38383d,
        fg: 0xd6d6da,
        about: "Peregrine 暂时无法驱动这个 Agent",
        install: None,
    },
];

pub fn mark(setup: AgentSetup, size: f32) -> gpui_kit::Div {
    use gpui_kit::{FontWeight, ParentElement as _, Styled as _, div, px};
    let (bg, fg) = if crate::theme::is_dark() {
        (setup.bg, setup.fg)
    } else {
        (setup.fg, setup.bg)
    };
    let (round, text) = if size >= 32. {
        (9., 15.)
    } else if size >= 22. {
        (6., 12.)
    } else {
        (5., 10.5)
    };
    div()
        .size(px(size))
        .flex_none()
        .rounded(px(round))
        .bg(crate::theme::color(bg))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(text))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(crate::theme::color(fg))
        .child(setup.mark)
}
