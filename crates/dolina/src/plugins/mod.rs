//! The plugin kernel. Features are built-in plugins that register through
//! the same manifest and extension points third-party plugins will use; the
//! kernel never names a feature. See docs/PLUGIN_PLATFORM.md.

pub(crate) mod declarative;
pub(crate) mod desktop;
mod hooks;
pub(crate) mod input_context;
#[cfg(test)]
mod legacy_contract_tests;
pub(crate) mod manifest;
pub(crate) mod native;
pub(crate) mod node_runtime;
pub(crate) mod project_read;
mod registry;
pub(crate) mod review;
pub(crate) mod sandbox;
pub(crate) mod settings_pages;
pub(crate) mod worker;
pub(crate) use worker::dev as run_worker_dev;
pub(crate) use worker::watch as watch_worker_dev;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde::Deserialize;

use crate::extensions::{self, Result};

pub(crate) use hooks::{
    Conversation, Decision, Job, Moment, OnError, Outcome, Prompt, PromptHook, Turn, TurnHook,
    attach_notes, strip_notes,
};

/// The host API built-in and third-party plugins are written against.
pub(crate) const API: (u32, u32) = (1, 6);
/// Services the kernel provides without any plugin.
pub(crate) const CORE: &[&str] = &["sessions", "settings", "approval"];
const CONFIG_VERSION: u32 = 1;

pub(crate) struct Manifest {
    pub id: &'static str,
    pub name: &'static str,
    /// Caret range of the host API, "^1" or "^1.2".
    pub api: &'static str,
    pub requires: &'static [&'static str],
    pub provides: &'static [&'static str],
    pub apply: fn(&mut Ctx) -> Result<()>,
    pub card: Card,
}

/// How Settings → 插件 shows a plugin. The page reads only this, so it never
/// has to name a plugin.
pub(crate) struct Card {
    pub icon: gpui_kit::assets::IconName,
    pub tint: Tint,
    pub about: &'static str,
    /// Replaces `about` while the plugin is switched off.
    pub off_about: Option<&'static str>,
    /// Every extension point `apply` registers: key, short label, what it does here.
    pub points: &'static [(&'static str, &'static str, &'static str)],
    pub switch: Switch,
    /// A settings page of its own and the label of the button that opens it.
    pub settings: Option<(crate::settings::SettingsTab, &'static str)>,
    /// Something the user has to fix outside Dolina. It may be slow (it
    /// can ask another program), so the page runs it off the UI thread and
    /// at most every [`CHECK_EVERY`].
    pub check: Option<fn() -> Option<Warning>>,
}

/// How long a card's `check` answer is trusted before the page asks again.
pub(crate) const CHECK_EVERY: Duration = Duration::from_secs(30);

static CHECK_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Something a card checks changed outside Dolina (a system switch, say);
/// every card asks again on its next render instead of waiting [`CHECK_EVERY`].
pub(crate) fn recheck() {
    CHECK_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn check_epoch() -> u64 {
    CHECK_EPOCH.load(std::sync::atomic::Ordering::Relaxed)
}

impl Card {
    #[cfg(test)]
    pub(crate) const BLANK: Self = Self {
        icon: gpui_kit::assets::IconName::Puzzle,
        tint: Tint::Slate,
        about: "",
        off_about: None,
        points: &[],
        switch: Switch::Plugin,
        settings: None,
        check: None,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tint {
    Amber,
    Green,
    Slate,
}

pub(crate) enum Switch {
    /// On or off in plugins.json.
    Plugin,
    /// Can't be switched off yet, and why.
    #[allow(dead_code)] // Kept for built-ins that aren't fully migrated yet.
    Locked(&'static str),
    /// The same switch as a feature setting: the plugin stays loaded and its
    /// parts follow the setting. `kept` says what stays when it is off.
    Setting {
        on: fn(&extensions::Library) -> bool,
        flip: fn(&mut extensions::Library),
        kept: &'static str,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct Warning {
    pub label: &'static str,
    pub action: &'static str,
    pub icon: gpui_kit::assets::IconName,
    pub fix: Fix,
    /// What the user is told once the fix has started.
    pub done: &'static str,
}

#[derive(Clone, Copy)]
pub(crate) enum Fix {
    /// Open a page in the browser.
    Open(&'static str),
    /// Start something outside Dolina. It must return at once and leave
    /// any long work running on its own.
    Run(fn() -> Result<()>),
}

/// One row a plugin adds to the composer's 「扩展」 popover. The plugin
/// describes it; the popover draws it like every other row.
pub(crate) struct ComposerRow {
    pub group: &'static str,
    pub icon: gpui_kit::assets::IconName,
    pub title: &'static str,
    pub detail: String,
    pub button: ComposerButton,
}

pub(crate) struct ComposerButton {
    pub id: &'static str,
    pub label: &'static str,
    pub run:
        fn(gpui_kit::Entity<crate::session::Session>, &mut gpui_kit::Window, &mut gpui_kit::App),
}

/// Extension point `composerActions`: rows for one conversation's composer.
pub(crate) trait ComposerActions: Send + Sync {
    fn rows(&self, _session: &crate::session::Session) -> Vec<ComposerRow> { vec![] }
    fn toolbar(&self) -> Option<ComposerToolbar> { None }
}

#[derive(Clone, Copy)]
pub(crate) struct ComposerToolbar {
    pub id: &'static str,
    pub title: &'static str,
    pub icon: gpui_kit::assets::IconName,
    pub run: fn(&mut crate::pane::Pane, &mut gpui_kit::Window, &mut gpui_kit::Context<crate::pane::Pane>),
}

/// What a plugin's `apply` registers. Everything is dropped, and every
/// background task stopped, when the plugin goes off.
pub(crate) struct Ctx {
    context: Vec<Arc<dyn AgentContext>>,
    tasks: Vec<Task>,
    prompt: Vec<(OnError, Arc<PromptHook>)>,
    turn: Vec<(Moment, Arc<TurnHook>)>,
    composer: Vec<Arc<dyn ComposerActions>>,
    hosted: Vec<&'static str>,
}

impl Ctx {
    fn new() -> Self {
        Self {
            context: vec![],
            tasks: vec![],
            prompt: vec![],
            turn: vec![],
            composer: vec![],
            hosted: vec![],
        }
    }

    /// Surfaces the app draws itself while this plugin is on, and the Worker
    /// extension points that hang on them and hide with them.
    pub(crate) fn hosts(&mut self, points: &[&'static str]) {
        self.hosted.extend_from_slice(points);
    }

    /// Extension point `agentContext`: what a conversation's agent gets when it starts.
    pub(crate) fn agent_context(&mut self, provider: impl AgentContext + 'static) {
        self.context.push(Arc::new(provider));
    }

    /// Extension point `composerActions`: rows in the composer's 「扩展」 popover.
    pub(crate) fn composer_actions(&mut self, provider: impl ComposerActions + 'static) {
        self.composer.push(Arc::new(provider));
    }

    /// Extension point `backgroundTasks`: `run` after `first`, then every `period`.
    pub(crate) fn every(
        &mut self,
        name: &'static str,
        first: Duration,
        period: Duration,
        run: impl Fn(&Path) + Send + 'static,
    ) {
        self.tasks.push(Task {
            name,
            first,
            period,
            run: Box::new(run),
        });
    }

    /// Hook `prompt.before`: runs before each prompt is sent.
    pub(crate) fn before_prompt(
        &mut self,
        on_error: OnError,
        hook: impl Fn(&Prompt) -> Result<Decision> + Send + Sync + 'static,
    ) {
        self.prompt.push((on_error, Arc::new(hook)));
    }

    /// Hooks `turn.end` and `session.archive`. A hook may leave a [`Job`].
    pub(crate) fn on_turn(
        &mut self,
        moment: Moment,
        hook: impl Fn(&Turn) -> Result<Option<Job>> + Send + Sync + 'static,
    ) {
        self.turn.push((moment, Arc::new(hook)));
    }
}

struct Task {
    name: &'static str,
    first: Duration,
    period: Duration,
    run: Box<dyn Fn(&Path) + Send>,
}

/// The conversation an `agentContext` provider contributes to.
pub(crate) struct Scope<'a> {
    pub root: &'a Path,
    pub project: &'a Path,
    /// The agent the conversation runs, by id.
    pub agent: &'a str,
    pub read_only: bool,
    pub group: bool,
    pub library: &'a extensions::Library,
    pub overrides: &'a extensions::Overrides,
    /// An external `memory` MCP service covers this conversation, so the
    /// built-in memory plugin leaves the whole scope to it.
    pub external_memory: bool,
}

#[derive(Default)]
pub(crate) struct Contribution {
    pub instructions: Vec<String>,
    pub servers: Vec<Server>,
}

/// An MCP server exposed to the agent through Dolina's bridge.
pub(crate) struct Server {
    pub name: String,
    /// Whether its calls need the conversation's approval channel.
    pub gated: bool,
    pub target: Box<dyn FnOnce(Option<extensions::GateClient>) -> Result<extensions::BridgeTarget>>,
}

pub(crate) trait AgentContext: Send + Sync {
    fn contribute(&self, scope: &Scope<'_>, out: &mut Contribution) -> Result<()>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Off,
    Pending(String),
    Active,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Status {
    pub id: &'static str,
    pub name: &'static str,
    pub state: State,
}

struct Entry {
    manifest: &'static Manifest,
    state: State,
    activation: u64,
    parts: Option<Parts>,
}

struct Parts {
    lifetime: dolina_plugin_sdk::Scope,
    context: Vec<Arc<dyn AgentContext>>,
    prompt: Vec<(OnError, Arc<PromptHook>)>,
    turn: Vec<(Moment, Arc<TurnHook>)>,
    composer: Vec<Arc<dyn ComposerActions>>,
    _tasks: Vec<mpsc::Sender<()>>,
}

#[derive(Default, Deserialize)]
struct Config {
    v: u32,
    #[serde(default)]
    builtin: BTreeMap<String, Row>,
}

#[derive(Deserialize)]
struct Row {
    enabled: Option<bool>,
    #[serde(default)]
    activation: u64,
}

struct Runtime {
    root: PathBuf,
    background: bool,
    entries: Vec<Entry>,
    native_pages: Vec<native::Target>,
    seen: Option<Option<Vec<u8>>>,
    enabled: BTreeSet<&'static str>,
    revision: u64,
}

impl Runtime {
    fn new(root: &Path, background: bool, registry: &[&'static Manifest]) -> Self {
        Self {
            root: root.to_owned(),
            background,
            entries: registry
                .iter()
                .map(|manifest| Entry {
                    manifest,
                    state: State::Off,
                    activation: 0,
                    parts: None,
                })
                .collect(),
            native_pages: Vec::new(),
            seen: None,
            enabled: registry.iter().map(|manifest| manifest.id).collect(),
            revision: 0,
        }
    }

    /// Only a missing file restores defaults. On I/O errors keep the published
    /// state, or leave the entries off until the first successful read.
    fn refresh(&mut self) {
        let bytes = match std::fs::read(self.root.join("plugins.json")) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                log::warn!("keeping plugin choices: plugins.json: {error}");
                return;
            }
        };
        if self.seen.as_ref() == Some(&bytes) {
            return;
        }
        match parse(bytes.as_deref()) {
            Ok(config) => {
                self.enabled.clear();
                for entry in &mut self.entries {
                    let id = entry.manifest.id;
                    let row = config.builtin.get(id);
                    if row.and_then(|row| row.enabled).unwrap_or(true) {
                        self.enabled.insert(id);
                    }
                    let activation = row.map_or(0, |row| row.activation);
                    if entry.activation != activation {
                        // Another process may have toggled off and back on between
                        // reads. Withdraw services before reconciling dependents.
                        entry.parts = None;
                        entry.state = State::Off;
                        entry.activation = activation;
                    }
                }
            }
            Err(error) => log::warn!("keeping plugin choices: plugins.json: {error}"),
        }
        self.seen = Some(bytes);
        self.revision = self.revision.wrapping_add(1);
        self.reconcile();
        self.native_pages = native::targets(self);
    }

    fn reconcile(&mut self) {
        loop {
            let provided = self.provided();
            let mut changed = false;
            for entry in &mut self.entries {
                let wanted = self.enabled.contains(entry.manifest.id);
                let missing = missing(entry.manifest, &provided);
                if entry.state == State::Active && (!wanted || missing.is_some()) {
                    entry.parts = None;
                    entry.state = State::Off;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        for entry in &mut self.entries {
            if entry.state != State::Active {
                entry.state = State::Off;
            }
        }
        loop {
            let mut changed = false;
            for index in 0..self.entries.len() {
                let manifest = self.entries[index].manifest;
                if self.entries[index].state == State::Active || !self.enabled.contains(manifest.id)
                {
                    continue;
                }
                let state = if !compatible(manifest.api) {
                    State::Failed(format!(
                        "需要宿主 API {}，当前是 {}.{}",
                        manifest.api, API.0, API.1
                    ))
                } else if let Some(service) = missing(manifest, &self.provided()) {
                    State::Pending(format!("等待服务 {service}"))
                } else {
                    match self.apply(manifest) {
                        Ok(parts) => {
                            self.entries[index].parts = Some(parts);
                            changed = true;
                            State::Active
                        }
                        Err(error) => {
                            log::warn!("plugin {} failed: {error}", manifest.id);
                            State::Failed(error)
                        }
                    }
                };
                self.entries[index].state = state;
            }
            if !changed {
                break;
            }
        }
    }

    fn provided(&self) -> BTreeSet<&'static str> {
        CORE.iter()
            .copied()
            .chain(
                self.entries
                    .iter()
                    .filter(|entry| entry.state == State::Active)
                    .flat_map(|entry| entry.manifest.provides.iter().copied()),
            )
            .collect()
    }

    fn apply(&self, manifest: &'static Manifest) -> Result<Parts> {
        let mut ctx = Ctx::new();
        catch_unwind(AssertUnwindSafe(|| (manifest.apply)(&mut ctx)))
            .map_err(|_| "插件启动时崩溃".to_owned())??;
        let tasks = if self.background {
            ctx.tasks
                .into_iter()
                .map(|task| spawn(manifest.id, self.root.clone(), task))
                .collect()
        } else {
            vec![]
        };
        Ok(Parts {
            lifetime: dolina_plugin_sdk::Scope::default(),
            context: ctx.context,
            prompt: ctx.prompt,
            turn: ctx.turn,
            composer: ctx.composer,
            _tasks: tasks,
        })
    }

    fn active(&self) -> impl Iterator<Item = (&'static Manifest, &Parts)> {
        self.entries
            .iter()
            .filter_map(|entry| Some((entry.manifest, entry.parts.as_ref()?)))
    }

    fn prompt_hooks(&self) -> Vec<(&'static str, &'static str, OnError, Arc<PromptHook>)> {
        self.active()
            .flat_map(|(manifest, parts)| {
                parts.prompt.iter().map(move |(on_error, hook)| {
                    (manifest.id, manifest.name, *on_error, hook.clone())
                })
            })
            .collect()
    }

    fn turn_hooks(&self, moment: Moment) -> Vec<(&'static str, Arc<TurnHook>)> {
        self.active()
            .flat_map(|(manifest, parts)| {
                parts
                    .turn
                    .iter()
                    .filter(move |(at, _)| *at == moment)
                    .map(move |(_, hook)| (manifest.id, hook.clone()))
            })
            .collect()
    }

    fn status(&self) -> Vec<Status> {
        self.entries
            .iter()
            .map(|entry| Status {
                id: entry.manifest.id,
                name: entry.manifest.name,
                state: entry.state.clone(),
            })
            .collect()
    }
}

fn parse(bytes: Option<&[u8]>) -> Result<Config> {
    let Some(bytes) = bytes else {
        return Ok(Config::default());
    };
    let config: Config = serde_json::from_slice(bytes).map_err(extensions::err)?;
    if config.v != CONFIG_VERSION {
        return Err(format!("不支持的版本 {}", config.v));
    }
    Ok(config)
}

fn missing(manifest: &Manifest, provided: &BTreeSet<&'static str>) -> Option<&'static str> {
    manifest
        .requires
        .iter()
        .copied()
        .find(|service| !provided.contains(service))
}

fn compatible(range: &str) -> bool {
    registry::compatible(range)
}

fn spawn(plugin: &'static str, root: PathBuf, task: Task) -> mpsc::Sender<()> {
    let (stop, stopped) = mpsc::channel::<()>();
    let name = format!("{plugin} {}", task.name);
    let result = std::thread::Builder::new()
        .name(name.clone())
        .spawn(move || {
            let mut wait = task.first;
            while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(wait) {
                if catch_unwind(AssertUnwindSafe(|| (task.run)(&root))).is_err() {
                    log::warn!("background task {name} panicked");
                }
                wait = task.period;
            }
        });
    if let Err(error) = result {
        log::warn!("starting background task of {plugin} failed: {error}");
    }
    stop
}

static RUNTIMES: LazyLock<Mutex<HashMap<PathBuf, Runtime>>> = LazyLock::new(Default::default);

fn registry() -> Vec<&'static Manifest> {
    crate::builtin::ALL.iter().copied().chain(native::manifests()).collect()
}

fn with<T>(root: &Path, action: impl FnOnce(&mut Runtime) -> T) -> T {
    let mut runtimes = RUNTIMES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let runtime = runtimes
        .entry(root.to_owned())
        .or_insert_with(|| Runtime::new(root, false, &registry()));
    runtime.refresh();
    action(runtime)
}

/// Reconcile an existing mount on a worker thread. Standalone SDK fixtures
/// have no registered runtime and must never start one or read user choices.
fn refresh_mount(root: &Path, id: &str) {
    let mut runtimes = RUNTIMES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(runtime) = runtimes.get_mut(root)
        && runtime.entries.iter().any(|entry| entry.manifest.id == id)
    {
        runtime.refresh();
    }
}

/// Drawing a native page must not read configuration or start a runtime.
fn cached_native_pages(root: &Path) -> Vec<native::Target> {
    RUNTIMES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(root)
        .map(|runtime| runtime.native_pages.clone())
        .unwrap_or_default()
}

/// Starts the plugins of the app's own data directory, with their background tasks.
pub(crate) fn start(root: &Path) {
    let profile = root.to_owned();
    let _ = std::thread::Builder::new().name("plugin runtime cleanup".into())
        .spawn(move || node_runtime::cleanup(&profile));
    let mut runtime = Runtime::new(root, true, &registry());
    runtime.refresh();
    for status in runtime.status() {
        log::info!("plugin {} ({}): {:?}", status.id, status.name, status.state);
    }
    RUNTIMES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(root.to_owned(), runtime);
}

/// Asks every active plugin what the conversation's agent gets. A plugin
/// that fails is logged and left out; the conversation starts without it.
pub(crate) fn agent_context(scope: &Scope<'_>) -> Contribution {
    let providers = with(scope.root, |runtime| {
        runtime
            .active()
            .flat_map(|(manifest, parts)| {
                parts
                    .context
                    .iter()
                    .map(move |provider| (manifest.id, provider.clone()))
            })
            .collect::<Vec<_>>()
    });
    let mut out = Contribution::default();
    for (id, provider) in providers {
        let mut part = Contribution::default();
        match catch_unwind(AssertUnwindSafe(|| provider.contribute(scope, &mut part))) {
            Ok(Ok(())) => {
                out.instructions.append(&mut part.instructions);
                out.servers.append(&mut part.servers);
            }
            Ok(Err(error)) => log::warn!("plugin {id} left out of the conversation: {error}"),
            Err(_) => log::warn!("plugin {id} panicked while preparing the conversation"),
        }
    }
    out.servers.extend(crate::task_sources::agent_servers(scope));
    out
}

/// Runs every active plugin's `prompt.before` hook in plugin order.
pub(crate) fn before_prompt(prompt: Prompt) -> Outcome {
    let hooks = with(&prompt.conversation.root, |runtime| runtime.prompt_hooks());
    hooks::before_prompt(hooks, prompt, hooks::LIMIT)
}

pub(crate) fn composer_toolbar(root: &Path) -> Vec<ComposerToolbar> {
    let providers = with(root, |runtime| runtime.active()
        .flat_map(|(_, parts)| parts.composer.iter().cloned()).collect::<Vec<_>>());
    providers.into_iter().filter_map(|provider| catch_unwind(AssertUnwindSafe(|| provider.toolbar())).ok().flatten()).collect()
}

/// Every active plugin's rows for this conversation's composer, in plugin
/// order. A plugin that panics is logged and left out.
pub(crate) fn composer_rows(root: &Path, session: &crate::session::Session) -> Vec<(&'static str, ComposerRow)> {
    let providers = with(root, |runtime| {
        runtime
            .active()
            .flat_map(|(manifest, parts)| {
                parts
                    .composer
                    .iter()
                    .map(move |provider| (manifest.id, provider.clone()))
            })
            .collect::<Vec<_>>()
    });
    providers
        .into_iter()
        .flat_map(|(id, provider)| {
            catch_unwind(AssertUnwindSafe(|| provider.rows(session))).unwrap_or_else(|_| {
                log::warn!("plugin {id} panicked while adding composer rows");
                vec![]
            }).into_iter().map(move |row| (id, row))
        })
        .collect()
}

/// Whether any active plugin listens for `moment`, so the caller can skip
/// gathering the conversation.
pub(crate) fn listens(root: &Path, moment: Moment) -> bool {
    with(root, |runtime| !runtime.turn_hooks(moment).is_empty())
}

/// Runs every active plugin's hook for `turn.moment` and returns the jobs they left.
pub(crate) fn after_turn(turn: Turn) -> Vec<Job> {
    let hooks = with(&turn.conversation.root, |runtime| {
        runtime.turn_hooks(turn.moment)
    });
    hooks::after_turn(hooks, turn, hooks::LIMIT)
}

/// Every registered plugin with its state, in load order.
pub(crate) fn plugins(root: &Path) -> Vec<(&'static Manifest, State)> {
    with(root, |runtime| {
        runtime
            .entries
            .iter()
            .map(|entry| (entry.manifest, entry.state.clone()))
            .collect()
    })
}

/// Whether the plugin `id` is loaded and running.
pub(crate) fn is_active(root: &Path, id: &str) -> bool {
    with(root, |runtime| {
        runtime
            .entries
            .iter()
            .any(|entry| entry.manifest.id == id && entry.state == State::Active)
    })
}

/// Bridge targets name the service they expose, not the plugin providing it.
pub(crate) fn has_service(root: &Path, service: &str) -> bool {
    with(root, |runtime| runtime.provided().contains(service))
}

pub(crate) fn revision(root: &Path) -> u64 {
    with(root, |runtime| runtime.revision)
}

/// Switches a built-in plugin in plugins.json and applies it right away.
/// Other keys in the file are kept; a file that can't be read is left alone.
pub(crate) fn set_enabled(root: &Path, id: &str, on: bool) -> Result<()> {
    let path = root.join("plugins.json");
    let mut config = extensions::read_json::<serde_json::Value>(&path)
        .map_err(|error| format!("plugins.json 读不了：{error}"))?
        .unwrap_or_else(|| serde_json::json!({ "v": CONFIG_VERSION }));
    if config.get("v").and_then(serde_json::Value::as_u64) != Some(CONFIG_VERSION.into()) {
        return Err("plugins.json 的版本不认识，没有改动".into());
    }
    let object = config.as_object_mut().ok_or("plugins.json 不是对象")?;
    let builtin = object
        .entry("builtin")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or("plugins.json 的 builtin 不是对象")?;
    let row = builtin
        .entry(id)
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or("plugins.json 的插件条目不是对象")?;
    if row.get("enabled").and_then(serde_json::Value::as_bool) != Some(on) {
        let next = row.get("activation").and_then(serde_json::Value::as_u64).unwrap_or(0).saturating_add(1);
        row.insert("activation".into(), next.into());
    }
    row.insert("enabled".into(), on.into());
    extensions::write_json(&path, &config)?;
    with(root, |_| ());
    Ok(())
}

pub(crate) fn service_activation(root: &Path, service: &str) -> Option<u64> {
    let id = with(root, |runtime| runtime.active()
        .find(|(manifest, _)| manifest.provides.contains(&service))
        .map(|(manifest, _)| manifest.id))?;
    Some(extensions::read_json::<serde_json::Value>(&root.join("plugins.json")).ok()?
        .and_then(|config| config["builtin"][id]["activation"].as_u64())
        .unwrap_or(0))
}

/// Starts every enabled plugin that isn't running again.
pub(crate) fn retry(root: &Path) {
    with(root, |runtime| {
        runtime.seen = None;
        runtime.refresh();
    });
}

/// The extension points `manifest` registers, without starting anything.
#[cfg(test)]
pub(crate) fn registered(manifest: &'static Manifest) -> Result<BTreeSet<&'static str>> {
    let mut ctx = Ctx::new();
    (manifest.apply)(&mut ctx)?;
    let mut points = BTreeSet::new();
    if !ctx.context.is_empty() {
        points.insert(registry::Native::AgentContext.name());
    }
    if !ctx.composer.is_empty() {
        points.insert(registry::Native::ComposerActions.name());
    }
    if crate::builtin::INPUT_CONTEXTS.iter().any(|provider| provider.plugin == manifest.id) {
        points.extend(["mentions", "contextProviders"]);
    }
    if !ctx.tasks.is_empty() {
        points.insert(registry::Native::BackgroundTasks.name());
    }
    if !ctx.prompt.is_empty() {
        points.insert(registry::Native::PromptBefore.name());
    }
    points.extend(ctx.hosted.iter().copied());
    for (moment, _) in &ctx.turn {
        points.insert(match moment {
            Moment::TurnEnd => registry::Native::TurnEnd,
            Moment::Archive => registry::Native::SessionArchive,
        }.name());
    }
    Ok(points)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(_: &mut Ctx) -> Result<()> {
        Ok(())
    }

    fn fails(_: &mut Ctx) -> Result<()> {
        Err("坏了".into())
    }

    fn panics(_: &mut Ctx) -> Result<()> {
        panic!("boom")
    }

    fn manifest(
        id: &'static str,
        api: &'static str,
        requires: &'static [&'static str],
        provides: &'static [&'static str],
        apply: fn(&mut Ctx) -> Result<()>,
    ) -> &'static Manifest {
        Box::leak(Box::new(Manifest {
            id,
            name: id,
            api,
            requires,
            provides,
            apply,
            card: Card::BLANK,
        }))
    }

    fn states(runtime: &Runtime) -> Vec<(&'static str, State)> {
        runtime
            .status()
            .into_iter()
            .map(|status| (status.id, status.state))
            .collect()
    }

    #[test]
    fn activation_jump_replaces_provider_and_dependents_but_keeps_siblings() {
        let root = tempfile::tempdir().unwrap();
        let registry = [
            manifest("view", "^1", &["data"], &[], ok),
            manifest("data", "^1", &["source"], &["data"], ok),
            manifest("source", "^1", &[], &["source"], ok),
            manifest("sibling", "^1", &[], &[], ok),
        ];
        let mut runtime = Runtime::new(root.path(), false, &registry);
        runtime.refresh();
        let old: Vec<_> = runtime
            .active()
            .map(|(_, p)| p.lifetime.lifetime())
            .collect();
        // The other process switched the source off then on between two reads.
        std::fs::write(
            root.path().join("plugins.json"),
            r#"{"v":1,"builtin":{"source":{"enabled":true,"activation":2}}}"#,
        )
        .unwrap();
        runtime.refresh();
        assert!(old[..3].iter().all(|token| !token.is_current()));
        assert!(old[3].is_current());
        assert_eq!(runtime.active().count(), 4);
        assert!(runtime.active().all(|(_, p)| p.lifetime.is_current()));
    }

    #[test]
    fn unreadable_choices_do_not_restore_disabled_plugins() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("plugins.json");
        let registry = [manifest("example", "^1", &[], &[], ok)];
        let mut runtime = Runtime::new(root.path(), false, &registry);
        std::fs::write(&path, r#"{"v":1,"builtin":{"example":{"enabled":false}}}"#).unwrap();
        runtime.refresh();
        let published = runtime.revision;
        // A directory fails even if tests have permission to read every file.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        runtime.refresh();
        assert_eq!(runtime.revision, published);
        assert_eq!(states(&runtime), [("example", State::Off)]);
        std::fs::remove_dir(&path).unwrap();
        runtime.refresh();
        assert_eq!(states(&runtime), [("example", State::Active)]);
    }

    #[test]
    fn drawing_cached_pages_keeps_the_snapshot_until_explicit_refresh() {
        let root = tempfile::tempdir().unwrap();
        let (id, lifetime) = with(root.path(), |runtime| {
            let (manifest, parts) = runtime.active().next().unwrap();
            (manifest.id, parts.lifetime.lifetime())
        });
        std::fs::write(
            root.path().join("plugins.json"),
            serde_json::json!({"v": 1, "builtin": {(id): {"enabled": false}}}).to_string(),
        )
        .unwrap();
        let _ = cached_native_pages(root.path());
        assert!(lifetime.is_current());
        assert!(!is_active(root.path(), id));
        assert!(!lifetime.is_current());
    }

    #[test]
    fn services_order_failures_and_config() {
        let root = tempfile::tempdir().unwrap();
        let registry = [
            manifest("tasks.view", "^1", &["tasks"], &[], ok),
            manifest("tasks", "^1.0", &["sessions"], &["tasks"], ok),
            manifest("newer", "^1.9", &[], &[], ok),
            manifest("broken", "^1", &[], &[], fails),
            manifest("crashy", "^1", &[], &[], panics),
        ];
        let mut runtime = Runtime::new(root.path(), false, &registry);
        runtime.refresh();
        assert_eq!(
            states(&runtime),
            vec![
                ("tasks.view", State::Active),
                ("tasks", State::Active),
                (
                    "newer",
                    State::Failed(format!("需要宿主 API ^1.9，当前是 {}.{}", API.0, API.1))
                ),
                ("broken", State::Failed("坏了".into())),
                ("crashy", State::Failed("插件启动时崩溃".into())),
            ]
        );

        let active: Vec<_> = runtime.active().map(|(_, parts)| parts.lifetime.lifetime()).collect();
        assert_eq!(active.len(), 2);
        std::fs::write(
            root.path().join("plugins.json"),
            r#"{"v":1,"builtin":{"tasks":{"enabled":false}}}"#,
        )
        .unwrap();
        runtime.refresh();
        assert_eq!(
            states(&runtime)[..2],
            [
                ("tasks.view", State::Pending("等待服务 tasks".into())),
                ("tasks", State::Off),
            ]
        );

        std::fs::write(root.path().join("plugins.json"), "{not json").unwrap();
        runtime.refresh();
        assert_eq!(
            states(&runtime)[1],
            ("tasks", State::Off),
            "a broken file keeps the last choice"
        );

        std::fs::remove_file(root.path().join("plugins.json")).unwrap();
        runtime.refresh();
        assert_eq!(
            states(&runtime)[..2],
            [("tasks.view", State::Active), ("tasks", State::Active)]
        );
        assert!(active.iter().all(|token| !token.is_current()));
        assert!(runtime.active().all(|(_, parts)| parts.lifetime.is_current()));
    }

    #[test]
    fn background_tasks_stop_with_their_plugin() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        fn ticking(ctx: &mut Ctx) -> Result<()> {
            ctx.every("tick", Duration::ZERO, Duration::from_millis(5), |_| {
                RUNS.fetch_add(1, Ordering::SeqCst);
            });
            Ok(())
        }
        let root = tempfile::tempdir().unwrap();
        let mut runtime = Runtime::new(
            root.path(),
            true,
            &[manifest("ticker", "^1", &[], &[], ticking)],
        );
        runtime.refresh();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while RUNS.load(Ordering::SeqCst) < 2 {
            assert!(std::time::Instant::now() < deadline, "task never ran");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::fs::write(
            root.path().join("plugins.json"),
            r#"{"v":1,"builtin":{"ticker":{"enabled":false}}}"#,
        )
        .unwrap();
        runtime.refresh();
        std::thread::sleep(Duration::from_millis(30));
        let stopped = RUNS.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(RUNS.load(Ordering::SeqCst), stopped);
    }

    fn on(root: &Path) -> Conversation {
        Conversation {
            root: root.to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn prompt_hooks_run_in_order_and_let_prompts_through_unless_told_otherwise() {
        fn shout(ctx: &mut Ctx) -> Result<()> {
            ctx.before_prompt(OnError::Pass, |prompt| {
                Ok(Decision::Rewrite(prompt.text.to_uppercase()))
            });
            Ok(())
        }
        fn note(ctx: &mut Ctx) -> Result<()> {
            ctx.before_prompt(OnError::Pass, |prompt| {
                Ok(Decision::Notify(format!("看到 {}", prompt.text)))
            });
            ctx.before_prompt(OnError::Pass, |prompt| {
                Ok(Decision::Done {
                    notice: "处理了".into(),
                    note: format!("已处理 {}", prompt.text),
                })
            });
            Ok(())
        }
        fn slow(ctx: &mut Ctx) -> Result<()> {
            ctx.before_prompt(OnError::Pass, |_| {
                std::thread::sleep(Duration::from_millis(500));
                Ok(Decision::Deny("太慢".into()))
            });
            Ok(())
        }
        fn broken(ctx: &mut Ctx) -> Result<()> {
            ctx.before_prompt(OnError::Pass, |_| Err("坏了".into()));
            ctx.before_prompt(OnError::Pass, |_| panic!("boom"));
            Ok(())
        }
        fn strict(ctx: &mut Ctx) -> Result<()> {
            ctx.before_prompt(OnError::Deny, |_| Err("坏了".into()));
            Ok(())
        }
        fn last(ctx: &mut Ctx) -> Result<()> {
            ctx.before_prompt(OnError::Pass, |prompt| {
                Ok(Decision::Rewrite(format!("{}!", prompt.text)))
            });
            Ok(())
        }
        let root = tempfile::tempdir().unwrap();
        let registry = [
            manifest("shout", "^1", &[], &[], shout),
            manifest("note", "^1", &[], &[], note),
            manifest("slow", "^1", &[], &[], slow),
            manifest("broken", "^1", &[], &[], broken),
            manifest("strict", "^1", &[], &[], strict),
            manifest("last", "^1", &[], &[], last),
        ];
        let mut runtime = Runtime::new(root.path(), false, &registry);
        runtime.refresh();
        let prompt = Prompt {
            conversation: on(root.path()),
            text: "hi".into(),
        };
        let limit = Duration::from_millis(100);
        assert_eq!(
            hooks::before_prompt(runtime.prompt_hooks(), prompt.clone(), limit),
            Outcome {
                text: "HI".into(),
                notices: vec!["看到 HI".into(), "处理了".into()],
                notes: vec![],
                denied: Some("「strict」插件没能检查这条消息：坏了".into()),
            }
        );

        std::fs::write(
            root.path().join("plugins.json"),
            r#"{"v":1,"builtin":{"strict":{"enabled":false}}}"#,
        )
        .unwrap();
        runtime.refresh();
        assert_eq!(
            hooks::before_prompt(runtime.prompt_hooks(), prompt, limit),
            Outcome {
                text: "HI!".into(),
                notices: vec!["看到 HI".into(), "处理了".into()],
                notes: vec!["已处理 HI".into()],
                denied: None,
            }
        );
    }

    #[test]
    fn notes_reach_the_agent_but_not_the_transcript() {
        let sent = attach_notes("记住：用 pnpm".into(), &["已存为项目记忆".into()]);
        assert!(sent.starts_with("记住：用 pnpm") && sent.ends_with("已存为项目记忆"));
        assert_eq!(strip_notes(&sent), "记住：用 pnpm");
        assert_eq!(attach_notes("hi".into(), &[]), "hi");
        assert_eq!(strip_notes("hi"), "hi");
    }

    #[test]
    fn turn_hooks_leave_jobs_only_while_their_plugin_is_on() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static RAN: AtomicBool = AtomicBool::new(false);
        fn later(ctx: &mut Ctx) -> Result<()> {
            ctx.on_turn(Moment::TurnEnd, |_| {
                Ok(Some(Job::new(Duration::from_secs(600), || {})))
            });
            ctx.on_turn(Moment::Archive, |turn| {
                Ok((!turn.user.is_empty())
                    .then(|| Job::new(Duration::ZERO, || RAN.store(true, Ordering::SeqCst))))
            });
            ctx.on_turn(Moment::Archive, |_| Err("坏了".into()));
            Ok(())
        }
        let root = tempfile::tempdir().unwrap();
        let registry = [manifest("later", "^1", &[], &[], later)];
        let mut runtime = Runtime::new(root.path(), false, &registry);
        runtime.refresh();
        let turn = |moment| Turn {
            conversation: on(root.path()),
            moment,
            user: vec!["你好".into()],
        };
        let limit = Duration::from_millis(100);
        let jobs = hooks::after_turn(
            runtime.turn_hooks(Moment::TurnEnd),
            turn(Moment::TurnEnd),
            limit,
        );
        assert_eq!(
            jobs.iter()
                .map(|job| (job.plugin, job.delay))
                .collect::<Vec<_>>(),
            [("later", Duration::from_secs(600))]
        );
        let mut jobs = hooks::after_turn(
            runtime.turn_hooks(Moment::Archive),
            turn(Moment::Archive),
            limit,
        );
        assert_eq!(jobs.len(), 1, "a failing hook leaves no job");
        jobs.pop().unwrap().run();
        assert!(RAN.load(Ordering::SeqCst));

        std::fs::write(
            root.path().join("plugins.json"),
            r#"{"v":1,"builtin":{"later":{"enabled":false}}}"#,
        )
        .unwrap();
        runtime.refresh();
        assert!(runtime.turn_hooks(Moment::TurnEnd).is_empty());
        assert!(runtime.turn_hooks(Moment::Archive).is_empty());
    }

    #[test]
    fn switching_a_plugin_keeps_the_rest_of_plugins_json_and_applies_at_once() {
        let root = tempfile::tempdir().unwrap();
        let first = registry()[0].id;
        assert!(
            plugins(root.path())
                .iter()
                .all(|(_, state)| *state == State::Active)
        );

        set_enabled(root.path(), first, false).unwrap();
        assert!(!is_active(root.path(), first));
        let path = root.path().join("plugins.json");
        let mut config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(config["builtin"][first]["enabled"], false);

        config["note"] = "keep".into();
        std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        set_enabled(root.path(), first, true).unwrap();
        assert!(is_active(root.path(), first));
        let config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(config["note"], "keep");
        assert_eq!(config["builtin"][first]["enabled"], true);

        std::fs::write(&path, b"{broken").unwrap();
        assert!(set_enabled(root.path(), first, false).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{broken");
        retry(root.path());
        assert!(
            is_active(root.path(), first),
            "a broken file keeps the last good choice"
        );
    }

    #[test]
    fn core_does_not_name_builtins() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let ids = std::fs::read_dir(src.join("builtin"))
            .unwrap()
            .filter_map(|entry| {
                let name = entry.unwrap().file_name().into_string().unwrap();
                let id = name.strip_suffix(".rs")?.to_owned();
                (id != "mod").then_some(id)
            })
            .collect::<Vec<_>>();
        assert!(!ids.is_empty());
        let mut files = vec![];
        let mut dirs = vec![src.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    files.push(path);
                }
            }
        }
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let inside = file.parent() == Some(src.join("builtin").as_path());
            let own = file
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default();
            for id in &ids {
                let named = if inside {
                    own != "mod" && own != id && text.contains(&format!("super::{id}"))
                } else {
                    text.contains(&format!("builtin::{id}"))
                        || text.contains(&format!("\"dolina.{id}\""))
                };
                assert!(!named, "{} names the built-in plugin {id}", file.display());
            }
        }
    }
}
