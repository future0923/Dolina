//! GPUI extensions paired with an installed service. The composition chooses
//! trusted code, while the installed manifest still controls scope and tools.
use gpui_kit::{AnyElement, AnyView, App, FocusHandle, Image, Window, assets::IconName};
use serde_json::Value;
use std::{path::PathBuf, sync::Arc};
use uuid::Uuid;

pub struct Conversation {
    pub title: String,
    pub agent: Option<String>,
}

/// All service calls are blocking. Use the background executor. Calls are
/// scoped by the shell to one installation, one server and one project.
pub trait Tools: Send + Sync {
    fn active(&self) -> bool;
    fn read(&self, tool: &str, args: &Value) -> Result<Value, String>;
    /// A page that owns its retry timer can observe a typed failure immediately.
    /// Backends without typed errors keep their normal, non-retryable behavior.
    fn read_once(&self, tool: &str, args: &Value) -> Result<Value, crate::read_recovery::ReadFailure> {
        self.read(tool, args).map_err(Into::into)
    }
    fn call(&self, tool: &str, args: Value) -> Result<Value, String>;
    fn revision(&self, notify: bool) -> u64;
    fn progress(&self, task: &str, tool: &str, id: &str) -> Result<Option<Value>, String>;
    fn conversation(&self, id: Uuid) -> Option<Conversation>;
}

#[derive(Clone)]
pub struct Provider {
    pub plugin: String,
    pub name: String,
    pub icon: IconName,
    pub snapshot: PathBuf,
    pub project: PathBuf,
    pub server: String,
    pub declaration: Value,
    pub backend: Arc<dyn Tools>,
}

pub enum File {
    Image(Image, String),
    Reference { resource: Value, text: String },
}
/// The host reads only the selected frame on its background executor. Actions
/// receive that frame's original bytes on the UI thread, on explicit click.
#[derive(Clone)]
pub struct GalleryImage {
    pub name: String,
    pub detail: String,
    pub load: Arc<dyn Fn() -> Result<Arc<Image>, String> + Send + Sync>,
    pub actions: Vec<GalleryAction>,
}
#[derive(Clone)]
pub struct GalleryAction {
    pub label: String,
    pub invoke: std::rc::Rc<dyn Fn(Arc<Image>, &mut Window, &mut App)>,
}
pub enum Navigation {
    Gallery {
        images: Vec<GalleryImage>,
        index: usize,
        origin: gpui_kit::Bounds<gpui_kit::Pixels>,
    },
    Page {
        project: PathBuf,
        route: Value,
    },
    Settings,
    Conversation(Uuid),
    Draft {
        source: Option<Uuid>,
        text: String,
        files: Vec<File>,
    },
}
pub type Navigate = fn(&Provider, Navigation, &mut Window, &mut App);

#[derive(Clone)]
pub struct Service {
    pub provider: Provider,
    pub navigate: Navigate,
}

pub struct Mount {
    pub host: crate::Host,
    pub service: Service,
    pub route: Value,
    pub focus: FocusHandle,
    pub projects: Vec<(PathBuf, String)>,
    pub width: std::rc::Rc<std::cell::Cell<f32>>,
}
pub type Card = fn(Service, String, &str, &str, &mut Window, &mut App) -> Option<AnyElement>;
pub type Settings = fn(Service, &mut Window, &mut App) -> Option<AnyElement>;
pub type Indicator = fn(Service, bool, &mut Window, &mut App) -> AnyElement;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallState {
    Pending,
    Running,
    Done,
    Failed,
}

#[derive(Clone, Copy)]
pub struct ToolCall<'a> {
    pub method: &'a str,
    pub args: &'a Value,
    pub output: &'a str,
    pub state: CallState,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CardDisplay {
    /// Render the ordinary tool row.
    #[default]
    Default,
    /// For a completed call, replace the row if the card renders.
    Replace,
    /// Replace with a plugin-composed receipt. Never changes the model transcript.
    Group(String),
    /// Keep the ordinary row and append a card.
    Append,
    /// A previous card already represents this call. Failed calls stay visible.
    Covered,
    /// Show the completed receipt inside its expandable tool row, including
    /// within a step group. The card factory runs only when the body is visible.
    Inline,
}

/// Pure rendering decision. Earlier calls are restricted to this service and
/// turn, newest first. Later calls follow in chronological order under the same
/// restrictions. Do not perform I/O inside the callback.
pub type CardPolicy =
    for<'a> fn(&Provider, ToolCall<'a>, &mut dyn Iterator<Item = ToolCall<'a>>, &mut dyn Iterator<Item = ToolCall<'a>>) -> CardDisplay;

/// Display metadata only. Access is always checked against the installed manifest.
pub struct Review {
    pub summary: String,
    pub details: Vec<String>,
}

/// No second plugin identity, install or activation. Only contributes UI
/// while the paired service is installed and enabled for this project.
pub struct Contribution {
    pub plugin: &'static str,
    pub server: &'static str,
    pub page: &'static str,
    pub title: &'static str,
    /// Explicit buttons implemented by this linked view. A tool must also
    /// opt in via userAction in the reviewed service manifest. Never call one
    /// from an automatic refresh, an agent message or a render callback.
    pub user_actions: &'static [&'static str],
    /// An optional (job command, read-only projection) pair whose progress
    /// has the same representation as the scheduler's job receipt. Stdio job
    /// services must support a second client for independent UI reads.
    pub progress: Option<(&'static str, &'static str)>,
    /// Reject incompatible service manifests before exposing a page, card or indicator.
    pub accepts: fn(&Value) -> bool,
    /// Synchronous copy for the install and update review. Must not start a service.
    pub review: Option<fn(&Value) -> Option<Review>>,
    pub mount: fn(Mount, &mut Window, &mut App) -> AnyView,
    pub card: Option<Card>,
    pub card_policy: Option<CardPolicy>,
    pub indicator: Option<Indicator>,
    /// Extra controls in the installed plugin card, within the current project.
    pub settings: Option<Settings>,
}
