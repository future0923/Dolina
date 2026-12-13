//! Providers and new-chat defaults live in the agents' own config files: Pi keeps them in
//! `models.json` and `settings.json`, Codex in `config.toml`. Settings → 模型 reads and edits
//! those files in place. Every write first copies the file to `<name>.bak`, then replaces it
//! atomically, keeping the keys and comments Peregrine doesn't know about.

use std::{
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime},
};

use agent_core::Effort;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const KEYCHAIN_ACCOUNT: &str = "peregrine";
const NO_KEY: &str = "no-key";
const MAGPIE_HOSTS: [&str; 2] = ["127.0.0.1:3425", "localhost:3425"];

#[derive(Clone, Debug)]
pub struct Paths {
    pub home: PathBuf,
    pub pi: PathBuf,
    pub codex: PathBuf,
    pub opencode: PathBuf,
    /// OpenCode's config directory, `~/.config/opencode` unless `XDG_CONFIG_HOME` moves it.
    pub opencode_config: PathBuf,
    /// Tests write keys to the config file only, never the login keychain.
    pub keychain: bool,
}

impl Paths {
    pub fn detect() -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        let env = |name| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
        Self {
            pi: env("PI_CODING_AGENT_DIR").unwrap_or_else(|| home.join(".pi/agent")),
            codex: env("CODEX_HOME").unwrap_or_else(|| home.join(".codex")),
            opencode: env("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share")).join("opencode"),
            opencode_config: env("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")).join("opencode"),
            keychain: cfg!(target_os = "macos") && std::env::var_os("PEREGRINE_NO_KEYCHAIN").is_none(),
            home,
        }
    }

    pub fn pi_models(&self) -> PathBuf { self.pi.join("models.json") }
    pub fn pi_settings(&self) -> PathBuf { self.pi.join("settings.json") }
    pub fn pi_auth(&self) -> PathBuf { self.pi.join("auth.json") }
    pub fn codex_config(&self) -> PathBuf { self.codex.join("config.toml") }
    pub fn codex_auth(&self) -> PathBuf { self.codex.join("auth.json") }
    pub fn opencode_auth(&self) -> PathBuf { self.opencode.join("auth.json") }
    pub fn opencode_config(&self) -> PathBuf { self.opencode_config.join("opencode.json") }
    pub fn claude_settings(&self) -> PathBuf {
        std::env::var_os("CLAUDE_CONFIG_DIR").filter(|value| !value.is_empty()).map(PathBuf::from)
            .unwrap_or_else(|| self.home.join(".claude")).join("settings.json")
    }

    /// `~/.pi/agent/models.json` rather than the absolute path.
    pub fn show(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(rest) if !self.home.as_os_str().is_empty() => format!("~/{}", rest.display()),
            _ => path.display().to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Api {
    Completions,
    Responses,
    Anthropic,
    Google,
}

impl Api {
    pub const ALL: [Self; 4] = [Self::Completions, Self::Responses, Self::Anthropic, Self::Google];

    pub fn id(self) -> &'static str {
        match self {
            Self::Completions => "openai-completions",
            Self::Responses => "openai-responses",
            Self::Anthropic => "anthropic-messages",
            Self::Google => "google-generative-ai",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Completions => "OpenAI Chat Completions",
            Self::Responses => "OpenAI Responses",
            Self::Anthropic => "Anthropic Messages",
            Self::Google => "Google Gemini",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|api| api.id() == id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyStore {
    Keychain,
    File,
}

/// Where a provider's key comes from, as far as the config shows it. File keys are masked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyState {
    None,
    Keychain,
    File(String),
    Env(String),
    Command,
}

impl KeyState {
    pub fn store(&self) -> KeyStore {
        if *self == Self::Keychain { KeyStore::Keychain } else { KeyStore::File }
    }

    fn classify(raw: &str) -> Self {
        let raw = raw.trim();
        if raw.is_empty() || raw == NO_KEY {
            Self::None
        } else if let Some(command) = raw.strip_prefix('!') {
            if command.contains("find-generic-password") && command.contains("peregrine.") { Self::Keychain } else { Self::Command }
        } else if raw.starts_with('$') && !raw.starts_with("$$") {
            Self::Env(raw.trim_start_matches('$').trim_matches(|c| c == '{' || c == '}').to_owned())
        } else {
            Self::File(mask(raw))
        }
    }
}

pub fn mask(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 8 {
        return "••••".into();
    }
    let head: String = chars[..3].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}••••{tail}")
}

/// How Codex reaches a provider: its own `[model_providers.<id>]` table, or the
/// `openai_base_url` override that sends the built-in OpenAI provider elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodexRoute {
    Table,
    BaseUrl,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderModel {
    pub id: String,
    pub name: String,
    pub context_window: u64,
    pub max_tokens: u64,
    pub image: bool,
    pub reasoning: bool,
    /// US dollars per million tokens, input then output.
    pub price: Option<(f64, f64)>,
}

impl ProviderModel {
    fn from_pi(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?.to_owned();
        let cost = value["cost"].as_object();
        Some(Self {
            name: value["name"].as_str().filter(|name| !name.is_empty()).unwrap_or(&id).to_owned(),
            context_window: value["contextWindow"].as_u64().unwrap_or(0),
            max_tokens: value["maxTokens"].as_u64().unwrap_or(0),
            image: value["input"].as_array().is_some_and(|input| input.iter().any(|kind| kind == "image")),
            reasoning: value["reasoning"].as_bool().unwrap_or(false),
            price: cost.map(|cost| (cost.get("input").and_then(Value::as_f64).unwrap_or(0.), cost.get("output").and_then(Value::as_f64).unwrap_or(0.))),
            id,
        })
    }

    /// Writes the fields this page edits over whatever the entry already has.
    fn to_pi(&self, existing: Option<&Value>) -> Value {
        let mut entry = existing.and_then(Value::as_object).cloned().unwrap_or_default();
        entry.insert("id".into(), json!(self.id));
        entry.insert("name".into(), json!(if self.name.trim().is_empty() { &self.id } else { &self.name }));
        entry.insert("input".into(), if self.image { json!(["text", "image"]) } else { json!(["text"]) });
        entry.insert("reasoning".into(), json!(self.reasoning));
        entry.insert("contextWindow".into(), json!(self.context_window));
        if self.max_tokens > 0 { entry.insert("maxTokens".into(), json!(self.max_tokens)); } else { entry.remove("maxTokens"); }
        match self.price {
            Some((input, output)) => {
                let mut cost = entry.get("cost").and_then(Value::as_object).cloned().unwrap_or_default();
                cost.insert("input".into(), json!(input));
                cost.insert("output".into(), json!(output));
                cost.entry("cacheRead").or_insert(json!(0));
                cost.entry("cacheWrite").or_insert(json!(0));
                entry.insert("cost".into(), Value::Object(cost));
            }
            None => { entry.remove("cost"); }
        }
        Value::Object(entry)
    }
}

#[derive(Clone, Debug)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api: Api,
    pub key: KeyState,
    /// Written by the magpie gateway; it rewrites the entry on its next sync, so it is read-only here.
    pub managed: bool,
    pub pi: bool,
    pub codex: Option<CodexRoute>,
    pub models: Vec<ProviderModel>,
    /// The masked key kept next to a Keychain secret.
    pub key_hint: Option<String>,
}

impl Provider {
    pub fn host(&self) -> String { host_of(&self.base_url) }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PiDefault {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CodexDefault {
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub provider: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Accounts {
    /// `Some(plan)` when Codex has a ChatGPT sign-in; the plan may be unknown.
    pub chatgpt: Option<Option<String>>,
    /// Services signed in through pi's `/login`.
    pub pi: Vec<String>,
    pub opencode: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub providers: Vec<Provider>,
    pub pi_default: PiDefault,
    pub codex_default: CodexDefault,
    pub accounts: Accounts,
    pub models_modified: Option<SystemTime>,
    pub errors: Vec<String>,
}

pub fn host_of(url: &str) -> String {
    let rest = url.trim().split_once("://").map_or(url.trim(), |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest).to_owned()
}

pub fn is_magpie(url: &str) -> bool {
    MAGPIE_HOSTS.contains(&host_of(url).as_str())
}

/// magpie writes its Pi entry as `magpie` with the key `magpie`; a provider the user added at the same address stays editable.
fn written_by_magpie(id: &str, url: &str, key: &str) -> bool {
    is_magpie(url) && (id == "magpie" || key == "magpie")
}

pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() { out.push(c); } else if !out.ends_with('-') { out.push('-'); }
    }
    let out = out.trim_matches('-').to_owned();
    if out.is_empty() { "provider".into() } else { out }
}

fn read_json(path: &Path) -> io::Result<Option<Value>> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(Some(json!({}))),
        Ok(text) => serde_json::from_str(&text).map(Some).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_toml(path: &Path) -> io::Result<Option<toml_edit::DocumentMut>> {
    match std::fs::read_to_string(path) {
        Ok(text) => text.parse().map(Some).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".bak");
    path.with_file_name(name)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(parent)?;
    let permissions = std::fs::metadata(path).ok().map(|meta| meta.permissions());
    if permissions.is_some() {
        std::fs::copy(path, backup_path(path))?;
    }
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    if let Some(permissions) = permissions {
        temp.as_file().set_permissions(permissions)?;
    }
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    let mut text = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
    text.push('\n');
    write_atomic(path, text.as_bytes())
}

fn effort_from(value: &str) -> Option<Effort> {
    match value {
        "none" | "off" => Some(Effort::Off),
        "ultra" => Some(Effort::Max),
        value => Effort::ALL.into_iter().find(|effort| effort.as_str() == value),
    }
}

fn codex_effort(effort: Effort) -> &'static str {
    match effort {
        Effort::Off => "none",
        Effort::Max => "ultra",
        other => other.as_str(),
    }
}

fn file_error(paths: &Paths, path: &Path, error: io::Error) -> String {
    format!("读不了 {}：{error}", paths.show(path))
}

fn write_error(paths: &Paths, path: &Path, error: io::Error) -> String {
    format!("写入 {} 失败：{error}", paths.show(path))
}

fn table_comment(item: &toml_edit::Item) -> String {
    item.as_table().and_then(|table| table.decor().prefix()).and_then(|raw| raw.as_str()).unwrap_or_default().to_owned()
}

pub fn read(paths: &Paths) -> Snapshot {
    let mut snapshot = Snapshot::default();
    let models_path = paths.pi_models();
    match read_json(&models_path) {
        Ok(Some(models)) => {
            snapshot.models_modified = std::fs::metadata(&models_path).and_then(|meta| meta.modified()).ok();
            for (id, entry) in models["providers"].as_object().into_iter().flatten() {
                let base_url = entry["baseUrl"].as_str().unwrap_or_default().to_owned();
                snapshot.providers.push(Provider {
                    id: id.clone(),
                    name: entry["name"].as_str().filter(|name| !name.is_empty()).unwrap_or(id).to_owned(),
                    api: entry["api"].as_str().and_then(Api::from_id).unwrap_or(Api::Completions),
                    key: KeyState::classify(entry["apiKey"].as_str().unwrap_or_default()),
                    managed: written_by_magpie(id, &base_url, entry["apiKey"].as_str().unwrap_or_default()),
                    pi: true,
                    codex: None,
                    models: entry["models"].as_array().into_iter().flatten().filter_map(ProviderModel::from_pi).collect(),
                    key_hint: None,
                    base_url,
                });
            }
        }
        Ok(None) => {}
        Err(error) => snapshot.errors.push(file_error(paths, &models_path, error)),
    }
    match read_json(&paths.pi_settings()) {
        Ok(Some(settings)) => {
            snapshot.pi_default = PiDefault {
                provider: settings["defaultProvider"].as_str().map(str::to_owned),
                model: settings["defaultModel"].as_str().map(str::to_owned),
                effort: settings["defaultThinkingLevel"].as_str().and_then(effort_from),
            };
        }
        Ok(None) => {}
        Err(error) => snapshot.errors.push(file_error(paths, &paths.pi_settings(), error)),
    }
    let config_path = paths.codex_config();
    match read_toml(&config_path) {
        Ok(Some(doc)) => {
            let text = |key: &str| doc.get(key).and_then(|item| item.as_str()).map(str::to_owned);
            snapshot.codex_default = CodexDefault {
                model: text("model"),
                effort: text("model_reasoning_effort").as_deref().and_then(effort_from),
                provider: text("model_provider"),
            };
            if let Some(tables) = doc.get("model_providers").and_then(|item| item.as_table_like()) {
                for (id, item) in tables.iter() {
                    let Some(table) = item.as_table_like() else { continue };
                    let field = |key: &str| table.get(key).and_then(|item| item.as_str()).map(str::to_owned);
                    let base_url = field("base_url").unwrap_or_default();
                    let marked = table.iter().any(|(_, value)| value.as_value()
                        .and_then(|value| value.decor().prefix()).and_then(|raw| raw.as_str()).is_some_and(|text| text.contains("magpie:")));
                    let managed = table_comment(item).contains("magpie:") || marked
                        || written_by_magpie(id, &base_url, &field("experimental_bearer_token").unwrap_or_default());
                    let key = if let Some(token) = field("experimental_bearer_token") {
                        KeyState::File(mask(&token))
                    } else if let Some(auth) = table.get("auth").and_then(|item| item.as_table_like()) {
                        let command = auth.get("command").and_then(|item| item.as_str()).unwrap_or_default().to_owned();
                        let args = auth.get("args").and_then(|item| item.as_array())
                            .map(|args| args.iter().filter_map(|arg| arg.as_str()).collect::<Vec<_>>().join(" ")).unwrap_or_default();
                        if command.ends_with("security") && args.contains("peregrine.") { KeyState::Keychain } else { KeyState::Command }
                    } else if let Some(name) = field("env_key") {
                        KeyState::Env(name)
                    } else {
                        KeyState::None
                    };
                    if let Some(provider) = snapshot.providers.iter_mut().find(|provider| provider.id == id) {
                        provider.codex = Some(CodexRoute::Table);
                        provider.managed |= managed;
                    } else {
                        snapshot.providers.push(Provider {
                            id: id.to_owned(),
                            name: field("name").unwrap_or_else(|| id.to_owned()),
                            api: Api::Responses,
                            key,
                            managed,
                            pi: false,
                            codex: Some(CodexRoute::Table),
                            models: Vec::new(),
                            key_hint: None,
                            base_url,
                        });
                    }
                }
            }
            // Codex's built-in provider pointed at a configured gateway counts as using it.
            if let Some(url) = text("openai_base_url") {
                let host = host_of(&url);
                let routed = snapshot.codex_default.provider.is_none();
                if routed && let Some(provider) = snapshot.providers.iter_mut().find(|provider| provider.host() == host) {
                    provider.codex = Some(CodexRoute::BaseUrl);
                }
            }
        }
        Ok(None) => {}
        Err(error) => snapshot.errors.push(file_error(paths, &config_path, error)),
    }
    for provider in &mut snapshot.providers {
        if provider.key == KeyState::Keychain { provider.key_hint = keychain_hint(paths, &provider.id); }
    }
    snapshot.accounts = read_accounts(paths);
    snapshot
}

fn read_accounts(paths: &Paths) -> Accounts {
    let mut accounts = Accounts::default();
    if let Ok(Some(auth)) = read_json(&paths.codex_auth()) {
        let tokens = auth["tokens"]["access_token"].is_string();
        let key = auth["OPENAI_API_KEY"].as_str().is_some_and(|key| !key.is_empty());
        if tokens {
            accounts.chatgpt = Some(auth["tokens"]["id_token"].as_str().and_then(plan_of));
        } else if key {
            accounts.chatgpt = Some(Some("API Key".into()));
        }
    }
    if let Ok(Some(auth)) = read_json(&paths.pi_auth()) {
        accounts.pi = auth.as_object().into_iter().flatten().map(|(id, _)| pi_service(id)).collect();
    }
    accounts.opencode = read_json(&paths.opencode_auth()).ok().flatten()
        .and_then(|auth| auth.as_object().map(|auth| !auth.is_empty())).unwrap_or(false);
    accounts
}

fn plan_of(token: &str) -> Option<String> {
    use base64::Engine as _;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    let plan = claims["https://api.openai.com/auth"]["chatgpt_plan_type"].as_str()?;
    let mut chars = plan.chars();
    Some(chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default())
}

fn pi_service(id: &str) -> String {
    match id {
        "anthropic" => "Anthropic".into(),
        "openai" | "openai-codex" => "ChatGPT".into(),
        "github-copilot" => "GitHub Copilot".into(),
        "google-gemini-cli" | "google" => "Google Gemini".into(),
        "google-antigravity" => "Antigravity".into(),
        other => other.into(),
    }
}

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

fn keychain_service(id: &str) -> String { format!("peregrine.{id}") }

fn keychain_command(id: &str) -> String {
    format!("!security find-generic-password -s {} -a {KEYCHAIN_ACCOUNT} -w", keychain_service(id))
}

pub(crate) fn keychain_set(paths: &Paths, id: &str, secret: &str) -> Result<(), String> {
    keychain_write(paths, id, secret, &mask(secret).replace('•', "*"))
}

pub(crate) fn keychain_set_hidden(paths: &Paths, id: &str, secret: &str) -> Result<(), String> {
    keychain_write(paths, id, secret, "OAuth")
}

fn keychain_write(paths: &Paths, id: &str, secret: &str, hint: &str) -> Result<(), String> {
    if !paths.keychain {
        return Err("这里用不了钥匙串，请把密钥存在配置文件里".into());
    }
    if secret.chars().any(char::is_control) {
        return Err("密钥里不能有换行或控制字符".into());
    }
    // The secret goes through stdin so it never shows up in the process list.
    let quote = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
    let line = format!("add-generic-password -U -s {} -a {} -l {} -j {} -w {}\n", quote(&keychain_service(id)), quote(KEYCHAIN_ACCOUNT),
        quote(&format!("Peregrine · {id}")), quote(hint), quote(secret));
    let mut child = Command::new("/usr/bin/security").arg("-i").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped())
        .spawn().map_err(|error| format!("打不开钥匙串：{error}"))?;
    child.stdin.take().ok_or("打不开钥匙串")?.write_all(line.as_bytes()).map_err(|error| format!("写入钥匙串失败：{error}"))?;
    let output = child.wait_with_output().map_err(|error| format!("写入钥匙串失败：{error}"))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() || stderr.contains("error") {
        return Err(format!("写入钥匙串失败：{}", stderr.trim()));
    }
    Ok(())
}

/// The masked key saved as the item's comment, so showing it never reads the secret.
fn keychain_hint(paths: &Paths, id: &str) -> Option<String> {
    if !paths.keychain { return None; }
    let output = Command::new("/usr/bin/security").args(["find-generic-password", "-s", &keychain_service(id), "-a", KEYCHAIN_ACCOUNT])
        .stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().find(|line| line.contains("\"icmt\""))?;
    let value = line.split_once("=\"")?.1.trim_end_matches('"');
    (!value.is_empty()).then(|| value.replace('*', "•"))
}

pub(crate) fn keychain_get(paths: &Paths, id: &str) -> Option<String> {
    keychain_password(paths, id).map(|key| key.trim().to_owned()).filter(|key| !key.is_empty())
}

/// security(1) terminates its output with a newline. Spaces belong to the password.
pub(crate) fn keychain_password(paths: &Paths, id: &str) -> Option<String> {
    if !paths.keychain { return None; }
    let output = Command::new("/usr/bin/security").args(["find-generic-password", "-s", &keychain_service(id), "-a", KEYCHAIN_ACCOUNT, "-w"])
        .stderr(Stdio::null()).output().ok()?;
    if !output.status.success() { return None; }
    let bytes = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    std::str::from_utf8(bytes).ok().filter(|value| !value.is_empty()).map(str::to_owned)
}

pub(crate) fn keychain_delete(paths: &Paths, id: &str) {
    let _ = keychain_delete_checked(paths, id);
}

/// A retry may find that an earlier deletion already succeeded. security(1)
/// returns the low byte of errSecItemNotFound (-25300) in that case.
pub(crate) fn keychain_delete_checked(paths: &Paths, id: &str) -> bool {
    paths.keychain && Command::new("/usr/bin/security")
        .args(["delete-generic-password", "-s", &keychain_service(id), "-a", KEYCHAIN_ACCOUNT])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status()
        .is_ok_and(|status| status.success() || status.code() == Some(44))
}

/// Resolves a key the way pi does: `!command`, `$NAME`, or the literal value.
fn resolve_pi_key(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw == NO_KEY { return None; }
    if let Some(command) = raw.strip_prefix('!') {
        let output = Command::new("/bin/sh").args(["-c", command]).stderr(Stdio::null()).output().ok()?;
        return output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()).filter(|key| !key.is_empty());
    }
    if raw.starts_with('$') && !raw.starts_with("$$") {
        return std::env::var(raw.trim_start_matches('$').trim_matches(|c| c == '{' || c == '}')).ok();
    }
    Some(raw.replace("$$", "$").replace("$!", "!"))
}

/// The key a provider uses now, from whichever file has it.
pub fn current_key(paths: &Paths, id: &str) -> Option<String> {
    if let Ok(Some(models)) = read_json(&paths.pi_models())
        && let Some(raw) = models["providers"][id]["apiKey"].as_str() {
        return resolve_pi_key(raw);
    }
    let doc = read_toml(&paths.codex_config()).ok().flatten()?;
    let table = doc.get("model_providers")?.get(id)?;
    if let Some(token) = table.get("experimental_bearer_token").and_then(|item| item.as_str()) {
        return Some(token.to_owned());
    }
    if let Some(name) = table.get("env_key").and_then(|item| item.as_str()) {
        return std::env::var(name).ok();
    }
    let auth = table.get("auth")?;
    let command = auth.get("command")?.as_str()?;
    let args: Vec<String> = auth.get("args").and_then(|item| item.as_array())
        .map(|args| args.iter().filter_map(|arg| arg.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    if command.ends_with("security") && args.iter().any(|arg| arg.starts_with("peregrine.")) {
        return keychain_get(paths, id);
    }
    let output = Command::new(command).args(args).stderr(Stdio::null()).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

// ---------------------------------------------------------------------------
// Writes
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ProviderSpec {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api: Api,
    /// `None` keeps the key the provider already has.
    pub key: Option<String>,
    pub store: KeyStore,
    pub pi: bool,
    pub codex: bool,
    pub models: Vec<ProviderModel>,
}

enum Secret {
    None,
    Keychain,
    Literal(String),
}

pub fn save_provider(paths: &Paths, spec: &ProviderSpec, editing: bool) -> Result<(), String> {
    if spec.id.is_empty() || spec.id.contains(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')) {
        return Err("供应商 ID 只能用字母、数字和连字符".into());
    }
    let url = spec.base_url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("Base URL 要以 http:// 或 https:// 开头".into());
    }
    let before = read(paths);
    let previous = before.providers.iter().find(|provider| provider.id == spec.id);
    if !editing && previous.is_some() {
        return Err(format!("已经有 ID 为 {} 的供应商", spec.id));
    }
    if previous.is_some_and(|provider| provider.managed) {
        return Err("这个供应商由 magpie 写入，请在 magpie 里改".into());
    }
    let new_key = spec.key.as_deref().map(str::trim).filter(|key| !key.is_empty()).map(str::to_owned);
    let secret = match (new_key, spec.store) {
        (Some(key), KeyStore::Keychain) => { keychain_set(paths, &spec.id, &key)?; Secret::Keychain }
        (Some(key), KeyStore::File) => Secret::Literal(key),
        (None, store) => match previous.map(|provider| &provider.key) {
            None | Some(KeyState::None) => Secret::None,
            Some(KeyState::Keychain) if store == KeyStore::Keychain => Secret::Keychain,
            Some(_) => {
                let key = current_key(paths, &spec.id).ok_or("读不到原来的密钥，请重新填写 API Key")?;
                if store == KeyStore::Keychain { keychain_set(paths, &spec.id, &key)?; Secret::Keychain } else { Secret::Literal(key) }
            }
        },
    };

    let models_path = paths.pi_models();
    let models_before = read_json(&models_path).map_err(|error| file_error(paths, &models_path, error))?;
    let mut models = models_before.clone().unwrap_or_else(|| json!({ "providers": {} }));
    if !models["providers"].is_object() { models["providers"] = json!({}); }
    let providers = models["providers"].as_object_mut().expect("providers is an object");
    if spec.pi {
        let mut entry = providers.get(&spec.id).and_then(Value::as_object).cloned().unwrap_or_default();
        entry.insert("name".into(), json!(spec.name.trim()));
        entry.insert("baseUrl".into(), json!(url));
        entry.insert("api".into(), json!(spec.api.id()));
        entry.insert("apiKey".into(), json!(match &secret {
            Secret::None => NO_KEY.to_owned(),
            Secret::Keychain => keychain_command(&spec.id),
            Secret::Literal(key) => key.clone(),
        }));
        let old: Vec<Value> = entry.get("models").and_then(Value::as_array).cloned().unwrap_or_default();
        let list: Vec<Value> = spec.models.iter().map(|model| model.to_pi(old.iter().find(|entry| entry["id"] == model.id.as_str()))).collect();
        entry.insert("models".into(), Value::Array(list));
        providers.insert(spec.id.clone(), Value::Object(entry));
    } else {
        providers.remove(&spec.id);
    }
    if models_before.as_ref() != Some(&models) && (spec.pi || models_before.is_some()) {
        write_json(&models_path, &models).map_err(|error| write_error(paths, &models_path, error))?;
    }

    let config_path = paths.codex_config();
    let doc_before = read_toml(&config_path).map_err(|error| file_error(paths, &config_path, error))?;
    let mut doc = doc_before.clone().unwrap_or_default();
    if spec.codex {
        if !doc.contains_key("model_providers") {
            let mut table = toml_edit::Table::new();
            table.set_implicit(true);
            doc.insert("model_providers", toml_edit::Item::Table(table));
        }
        let tables = doc["model_providers"].as_table_mut().ok_or("config.toml 里的 model_providers 不是表")?;
        if !tables.contains_key(&spec.id) { tables.insert(&spec.id, toml_edit::table()); }
        let table = tables[&spec.id].as_table_mut().ok_or("config.toml 里的供应商不是表")?;
        table["name"] = toml_edit::value(spec.name.trim());
        table["base_url"] = toml_edit::value(url);
        table["wire_api"] = toml_edit::value("responses");
        table.remove("experimental_bearer_token");
        table.remove("auth");
        table.remove("env_key");
        match &secret {
            Secret::None => {}
            Secret::Literal(key) => { table["experimental_bearer_token"] = toml_edit::value(key.as_str()); }
            Secret::Keychain => {
                let mut auth = toml_edit::InlineTable::new();
                auth.insert("command", "/usr/bin/security".into());
                let service = keychain_service(&spec.id);
                let args: toml_edit::Array = ["find-generic-password", "-s", service.as_str(), "-a", KEYCHAIN_ACCOUNT, "-w"].into_iter().collect();
                auth.insert("args", toml_edit::Value::Array(args));
                table["auth"] = toml_edit::Item::Value(toml_edit::Value::InlineTable(auth));
            }
        }
    } else {
        if let Some(tables) = doc.get_mut("model_providers").and_then(|item| item.as_table_mut()) { tables.remove(&spec.id); }
        if doc.get("model_provider").and_then(|item| item.as_str()) == Some(spec.id.as_str()) { doc.remove("model_provider"); }
    }
    let changed = doc_before.as_ref().map(|doc| doc.to_string()) != Some(doc.to_string());
    if changed && (spec.codex || doc_before.is_some()) {
        write_atomic(&config_path, doc.to_string().as_bytes()).map_err(|error| write_error(paths, &config_path, error))?;
    }
    if spec.store == KeyStore::File && previous.is_some_and(|provider| provider.key == KeyState::Keychain) {
        keychain_delete(paths, &spec.id);
    }
    Ok(())
}

/// Removes a provider from every file and moves defaults that used it to the fallbacks.
pub fn delete_provider(paths: &Paths, id: &str, pi_fallback: Option<(&str, &str)>, codex_fallback: Option<&str>) -> Result<(), String> {
    let before = read(paths);
    let provider = before.providers.iter().find(|provider| provider.id == id).ok_or("找不到这个供应商")?;
    if provider.managed { return Err("这个供应商由 magpie 写入，请在 magpie 里断开".into()); }
    let models_path = paths.pi_models();
    if let Some(mut models) = read_json(&models_path).map_err(|error| file_error(paths, &models_path, error))?
        && models["providers"].as_object_mut().and_then(|providers| providers.remove(id)).is_some() {
        write_json(&models_path, &models).map_err(|error| write_error(paths, &models_path, error))?;
    }
    if before.pi_default.provider.as_deref() == Some(id) {
        set_pi_default(paths, pi_fallback, None)?;
    }
    let config_path = paths.codex_config();
    if let Some(mut doc) = read_toml(&config_path).map_err(|error| file_error(paths, &config_path, error))? {
        let original = doc.to_string();
        if let Some(tables) = doc.get_mut("model_providers").and_then(|item| item.as_table_mut()) { tables.remove(id); }
        if doc.get("model_provider").and_then(|item| item.as_str()) == Some(id) {
            doc.remove("model_provider");
            match codex_fallback {
                Some(model) => { doc["model"] = toml_edit::value(model); }
                None => { doc.remove("model"); }
            }
        }
        if doc.to_string() != original {
            write_atomic(&config_path, doc.to_string().as_bytes()).map_err(|error| write_error(paths, &config_path, error))?;
        }
    }
    if provider.key == KeyState::Keychain { keychain_delete(paths, id); }
    Ok(())
}

fn edit_pi_models(paths: &Paths, provider: &str, edit: impl FnOnce(&mut Vec<Value>) -> Result<(), String>) -> Result<(), String> {
    let path = paths.pi_models();
    let mut models = read_json(&path).map_err(|error| file_error(paths, &path, error))?.ok_or("Pi 的 models.json 不存在")?;
    let entry = models["providers"].get_mut(provider).and_then(Value::as_object_mut).ok_or("Pi 的配置里没有这个供应商")?;
    let field = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default();
    if written_by_magpie(provider, field("baseUrl"), field("apiKey")) {
        return Err("这个供应商由 magpie 写入，请在 magpie 里改".into());
    }
    let list = entry.entry("models").or_insert_with(|| json!([]));
    if !list.is_array() { *list = json!([]); }
    edit(list.as_array_mut().expect("models is an array"))?;
    write_json(&path, &models).map_err(|error| write_error(paths, &path, error))
}

/// Adds a model, or replaces `previous` with it. A renamed default follows the new ID.
pub fn save_model(paths: &Paths, provider: &str, previous: Option<&str>, model: &ProviderModel) -> Result<(), String> {
    edit_pi_models(paths, provider, |list| {
        if list.iter().any(|entry| entry["id"] == model.id.as_str() && Some(model.id.as_str()) != previous) {
            return Err("这个供应商里已有同 ID 的模型".into());
        }
        match previous.and_then(|id| list.iter().position(|entry| entry["id"] == id)) {
            Some(index) => list[index] = model.to_pi(Some(&list[index])),
            None => list.push(model.to_pi(None)),
        }
        Ok(())
    })?;
    if let Some(previous) = previous.filter(|previous| *previous != model.id) {
        let pi = read(paths).pi_default;
        if pi.provider.as_deref() == Some(provider) && pi.model.as_deref() == Some(previous) {
            set_pi_default(paths, Some((provider, &model.id)), pi.effort)?;
        }
    }
    Ok(())
}

pub fn delete_model(paths: &Paths, provider: &str, id: &str, pi_fallback: Option<(&str, &str)>) -> Result<(), String> {
    edit_pi_models(paths, provider, |list| {
        list.retain(|entry| entry["id"] != id);
        Ok(())
    })?;
    let pi = read(paths).pi_default;
    if pi.provider.as_deref() == Some(provider) && pi.model.as_deref() == Some(id) {
        set_pi_default(paths, pi_fallback, pi.effort)?;
    }
    Ok(())
}

/// `None` removes Pi's default model so it picks one itself.
pub fn set_pi_default(paths: &Paths, model: Option<(&str, &str)>, effort: Option<Effort>) -> Result<(), String> {
    let path = paths.pi_settings();
    let before = read_json(&path).map_err(|error| file_error(paths, &path, error))?;
    let mut settings = before.clone().unwrap_or_else(|| json!({}));
    let object = settings.as_object_mut().ok_or("Pi 的 settings.json 不是对象")?;
    match model {
        Some((provider, model)) => {
            object.insert("defaultProvider".into(), json!(provider));
            object.insert("defaultModel".into(), json!(model));
        }
        None => {
            object.remove("defaultProvider");
            object.remove("defaultModel");
        }
    }
    if let Some(effort) = effort { object.insert("defaultThinkingLevel".into(), json!(effort.as_str())); }
    if before.as_ref() == Some(&settings) { return Ok(()); }
    write_json(&path, &settings).map_err(|error| write_error(paths, &path, error))
}

/// Sets Codex's new-chat model. `provider` names a `[model_providers]` table, or `None`
/// for a model from Codex's own catalog; a table Peregrine wrote then stops being selected.
pub fn set_codex_default(paths: &Paths, model: &str, effort: Option<Effort>, provider: Option<&str>) -> Result<(), String> {
    let path = paths.codex_config();
    let before = read_toml(&path).map_err(|error| file_error(paths, &path, error))?;
    let mut doc = before.clone().unwrap_or_default();
    doc["model"] = toml_edit::value(model);
    if let Some(effort) = effort { doc["model_reasoning_effort"] = toml_edit::value(codex_effort(effort)); }
    match provider {
        Some(provider) => { doc["model_provider"] = toml_edit::value(provider); }
        None => {
            let current = doc.get("model_provider").and_then(|item| item.as_str()).map(str::to_owned);
            let custom = current.as_deref().is_some_and(|id| read(paths).providers.iter().any(|provider| provider.id == id && !provider.managed));
            if custom { doc.remove("model_provider"); }
        }
    }
    if before.as_ref().map(|doc| doc.to_string()) == Some(doc.to_string()) { return Ok(()); }
    write_atomic(&path, doc.to_string().as_bytes()).map_err(|error| write_error(paths, &path, error))
}

/// OpenCode keeps its new-chat model as `provider/model` in its own config.
pub fn set_opencode_default(paths: &Paths, model: &str) -> Result<(), String> {
    let path = paths.opencode_config();
    let before = read_json(&path).map_err(|error| file_error(paths, &path, error))?;
    let mut config = before.clone().unwrap_or_else(|| json!({ "$schema": "https://opencode.ai/config.json" }));
    let object = config.as_object_mut().ok_or("OpenCode 的 opencode.json 不是对象")?;
    object.insert("model".into(), json!(model));
    if before.as_ref() == Some(&config) { return Ok(()); }
    write_json(&path, &config).map_err(|error| write_error(paths, &path, error))
}

pub fn opencode_default(paths: &Paths) -> Option<String> {
    read_json(&paths.opencode_config()).ok().flatten()?["model"].as_str().map(str::to_owned)
}

pub fn set_claude_default(paths: &Paths, model: &str) -> Result<(), String> {
    let path = paths.claude_settings();
    let before = read_json(&path).map_err(|error| file_error(paths, &path, error))?;
    let mut settings = before.clone().unwrap_or_else(|| json!({}));
    let object = settings.as_object_mut().ok_or("Claude Code 的 settings.json 不是对象")?;
    if model == "default" { object.remove("model"); } else { object.insert("model".into(), json!(model)); }
    if before.as_ref() == Some(&settings) || (before.is_none() && model == "default") { return Ok(()); }
    write_json(&path, &settings).map_err(|error| write_error(paths, &path, error))
}

// ---------------------------------------------------------------------------
// Talking to providers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Url,
    Key,
}

#[derive(Clone, Debug)]
pub struct FetchError {
    pub message: String,
    pub field: Option<Field>,
}

pub struct Fetched {
    pub models: Vec<ProviderModel>,
    pub elapsed: Duration,
}

/// `GET {base}/models` with the provider's auth header. curl reads the request from stdin,
/// so the key never appears in the process list, and it honors the usual proxy settings.
pub fn fetch_models(base_url: &str, api: Api, key: Option<&str>) -> Result<Fetched, FetchError> {
    let base = base_url.trim().trim_end_matches('/');
    let host = host_of(base);
    let fail = |message: String, field| FetchError { message, field };
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(fail("Base URL 要以 http:// 或 https:// 开头。".into(), Some(Field::Url)));
    }
    let quote = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
    let mut config = format!("url = {}\n", quote(&format!("{base}/models")));
    if let Some(key) = key.map(str::trim).filter(|key| !key.is_empty()) {
        if key.chars().any(char::is_control) {
            return Err(fail("API Key 里不能有换行或控制字符。".into(), Some(Field::Key)));
        }
        let header = match api {
            Api::Anthropic => format!("x-api-key: {key}"),
            Api::Google => format!("x-goog-api-key: {key}"),
            _ => format!("Authorization: Bearer {key}"),
        };
        config.push_str(&format!("header = {}\n", quote(&header)));
    }
    if api == Api::Anthropic { config.push_str("header = \"anthropic-version: 2023-06-01\"\n"); }
    let started = Instant::now();
    let mut child = Command::new("curl").args(["-sS", "--connect-timeout", "8", "--max-time", "20", "-K", "-", "-w", "\n%{http_code}"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
        .map_err(|error| fail(format!("没法发请求：{error}"), None))?;
    if let Some(mut stdin) = child.stdin.take() { let _ = stdin.write_all(config.as_bytes()); }
    let mut stdout = String::new();
    if let Some(mut out) = child.stdout.take() { let _ = out.read_to_string(&mut stdout); }
    let output = child.wait_with_output().map_err(|error| fail(format!("没法发请求：{error}"), None))?;
    let elapsed = started.elapsed();
    match output.status.code() {
        Some(0) => {}
        Some(6) => return Err(fail(format!("找不到 {host}。检查 Base URL 和网络后重试。"), Some(Field::Url))),
        Some(7) => return Err(fail(format!("连不上 {host}（拒绝连接）。检查 Base URL 和网络后重试。"), Some(Field::Url))),
        Some(28) => return Err(fail(format!("连不上 {host}（连接超时）。检查 Base URL 和网络后重试。"), Some(Field::Url))),
        Some(3) => return Err(fail("Base URL 格式不对。".into(), Some(Field::Url))),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(fail(format!("连不上 {host}：{}", stderr.trim().trim_start_matches("curl: ")), Some(Field::Url)));
        }
    }
    let (body, status) = stdout.rsplit_once('\n').unwrap_or(("", stdout.as_str()));
    let status: u16 = status.trim().parse().unwrap_or(0);
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let detail = parsed.as_ref().and_then(|value| value["error"]["message"].as_str().or(value["error"].as_str()).or(value["message"].as_str()))
        .map(|text| text.chars().take(120).collect::<String>());
    match status {
        200..=299 => {}
        401 | 403 => return Err(fail(format!("{status} {}：密钥不对或已失效。检查 API Key 后重试。",
            if status == 401 { "Unauthorized" } else { "Forbidden" }), Some(Field::Key))),
        404 => return Err(fail(format!("{host} 上没有 /models（404）。检查 Base URL，多数服务以 /v1 结尾。"), Some(Field::Url))),
        _ => return Err(fail(format!("{host} 返回 {status}{}", detail.map(|text| format!("：{text}")).unwrap_or_default()), None)),
    }
    let Some(value) = parsed else {
        return Err(fail(format!("{host} 返回的不是模型列表。检查 Base URL。"), Some(Field::Url)));
    };
    Ok(Fetched { models: parse_models(&value), elapsed })
}

pub fn parse_models(value: &Value) -> Vec<ProviderModel> {
    let list = value["data"].as_array().or(value["models"].as_array()).or(value.as_array());
    let number = |entry: &Value, keys: &[&str]| keys.iter().find_map(|key| {
        let mut item = entry;
        for part in key.split('.') { item = &item[part]; }
        item.as_u64().or_else(|| item.as_str().and_then(|text| text.parse().ok()))
    });
    let price = |item: &Value| item.as_f64().or_else(|| item.as_str().and_then(|text| text.parse().ok()));
    let mut out: Vec<ProviderModel> = Vec::new();
    for entry in list.into_iter().flatten() {
        let Some(id) = entry["id"].as_str().or(entry["name"].as_str()).map(|id| id.trim_start_matches("models/").to_owned()) else { continue };
        if out.iter().any(|model| model.id == id) { continue; }
        let name = entry["display_name"].as_str().or(entry["displayName"].as_str())
            .or(entry["name"].as_str().filter(|name| name.trim_start_matches("models/") != id)).unwrap_or(&id).to_owned();
        let modalities = [&entry["modalities"]["input"], &entry["modalities"], &entry["input_modalities"], &entry["architecture"]["input_modalities"]];
        let image = modalities.iter().any(|list| list.as_array().is_some_and(|list| list.iter().any(|kind| kind == "image")))
            || entry["architecture"]["modality"].as_str().is_some_and(|text| text.contains("image"));
        let reasoning = entry["reasoning"].as_bool().unwrap_or(false)
            || entry["supported_parameters"].as_array().is_some_and(|list| list.iter().any(|item| item == "reasoning"))
            || entry["thinking"].as_bool().unwrap_or(false);
        let pricing = &entry["pricing"];
        let cost = match (price(&pricing["prompt"]), price(&pricing["completion"])) {
            (Some(input), Some(output)) => Some((round_price(input * 1e6), round_price(output * 1e6))),
            _ => None,
        };
        out.push(ProviderModel {
            context_window: number(entry, &["context_window", "context_length", "contextWindow", "inputTokenLimit", "max_input_tokens", "top_provider.context_length"]).unwrap_or(128_000),
            max_tokens: number(entry, &["max_output_tokens", "outputTokenLimit", "max_tokens", "top_provider.max_completion_tokens"]).unwrap_or(0),
            image,
            reasoning,
            price: cost,
            name,
            id,
        });
    }
    out
}

fn round_price(value: f64) -> f64 { (value * 10_000.).round() / 10_000. }

/// Tests a configured provider with the key its config points at.
pub fn test_provider(paths: &Paths, provider: &Provider) -> Result<Fetched, FetchError> {
    let key = current_key(paths, &provider.id);
    fetch_models(&provider.base_url, provider.api, key.as_deref())
}

pub fn reveal(path: &Path) -> Result<(), String> {
    let target = if path.exists() { path.to_path_buf() } else { path.parent().map(Path::to_path_buf).unwrap_or_default() };
    Command::new("/usr/bin/open").arg("-R").arg(&target).status().map_err(|error| error.to_string())
        .and_then(|status| if status.success() { Ok(()) } else { Err("访达没有打开".into()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(dir: &Path) -> Paths {
        Paths { home: dir.to_path_buf(), pi: dir.join("pi"), codex: dir.join("codex"), opencode: dir.join("opencode"), opencode_config: dir.join("opencode-config"), keychain: false }
    }

    const MODELS: &str = r#"{
  "providers": {
    "magpie": {
      "api": "openai-completions",
      "apiKey": "mgp-secret-value-1234",
      "baseUrl": "http://127.0.0.1:3425/v1",
      "compat": { "sendSessionAffinityHeaders": true },
      "models": [
        { "id": "qoder/dfmodel", "name": "DeepSeek-Flash · Qoder", "contextWindow": 128000, "maxTokens": 8192, "input": ["text"], "reasoning": true, "thinkingLevelMap": { "high": "high" } }
      ],
      "name": "magpie"
    }
  }
}"#;

    const CONFIG: &str = r#"# magpie: points at magpie's local gateway
openai_base_url = "http://127.0.0.1:3425/backend-api/codex"
model = "gpt-6.2-sol"
model_reasoning_effort = "high"

[model_providers.magpie]
name = "magpie"
# magpie: for Codex threads started on magpie
base_url = "http://127.0.0.1:3425/v1"
wire_api = "responses"

[plugins."x@y"]
enabled = true
"#;

    fn seed(dir: &Path) -> Paths {
        let paths = paths(dir);
        std::fs::create_dir_all(&paths.pi).unwrap();
        std::fs::create_dir_all(&paths.codex).unwrap();
        std::fs::write(paths.pi_models(), MODELS).unwrap();
        std::fs::write(paths.pi_settings(), r#"{"defaultModel":"qoder/dfmodel","defaultProvider":"magpie","theme":"dark"}"#).unwrap();
        std::fs::write(paths.codex_config(), CONFIG).unwrap();
        paths
    }

    fn deepseek() -> ProviderSpec {
        ProviderSpec {
            id: "deepseek".into(), name: "DeepSeek".into(), base_url: "https://api.deepseek.com/v1".into(), api: Api::Completions,
            key: Some("sk-abcdef1234563f2a".into()), store: KeyStore::File, pi: true, codex: false,
            models: vec![ProviderModel { id: "deepseek-chat".into(), name: "DeepSeek V4".into(), context_window: 128_000, max_tokens: 8192,
                price: Some((0.27, 1.1)), ..Default::default() }],
        }
    }

    #[test]
    fn reads_magpie_from_both_agents_as_one_managed_provider() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = read(&seed(dir.path()));
        assert!(snapshot.errors.is_empty(), "{:?}", snapshot.errors);
        assert_eq!(snapshot.providers.len(), 1);
        let magpie = &snapshot.providers[0];
        assert!(magpie.managed && magpie.pi);
        assert_eq!(magpie.codex, Some(CodexRoute::BaseUrl));
        assert_eq!(magpie.key, KeyState::File("mgp••••1234".into()));
        assert_eq!(magpie.models[0].id, "qoder/dfmodel");
        assert!(magpie.models[0].reasoning && !magpie.models[0].image);
        assert_eq!(snapshot.pi_default.model.as_deref(), Some("qoder/dfmodel"));
        assert_eq!(snapshot.codex_default, CodexDefault { model: Some("gpt-6.2-sol".into()), effort: Some(Effort::High), provider: None });
    }

    #[test]
    fn a_provider_added_at_the_magpie_address_stays_editable() {
        let dir = tempfile::tempdir().unwrap();
        let paths = seed(dir.path());
        let mut local = deepseek();
        local.id = "qa".into();
        local.name = "QA本地".into();
        local.base_url = "http://127.0.0.1:3425/v1".into();
        local.key = None;
        save_provider(&paths, &local, false).unwrap();
        let snapshot = read(&paths);
        assert!(snapshot.providers.iter().find(|provider| provider.id == "magpie").unwrap().managed);
        assert!(!snapshot.providers.iter().find(|provider| provider.id == "qa").unwrap().managed, "added by the user at magpie's address");
        let model = ProviderModel { id: "qa-model".into(), name: "QA".into(), context_window: 1000, max_tokens: 100, image: false, reasoning: false, price: None };
        save_model(&paths, "qa", None, &model).unwrap();
        delete_model(&paths, "qa", "qa-model", None).unwrap();
        assert!(save_model(&paths, "magpie", None, &model).is_err(), "magpie's own entry stays read-only");
        delete_provider(&paths, "qa", None, None).unwrap();
        assert_eq!(read(&paths).providers.len(), 1);
    }

    #[test]
    fn adding_editing_and_deleting_a_provider_keeps_everything_else() {
        let dir = tempfile::tempdir().unwrap();
        let paths = seed(dir.path());
        save_provider(&paths, &deepseek(), false).unwrap();
        assert!(save_provider(&paths, &deepseek(), false).is_err(), "IDs are unique");
        let models: Value = serde_json::from_str(&std::fs::read_to_string(paths.pi_models()).unwrap()).unwrap();
        assert_eq!(models["providers"]["magpie"]["compat"]["sendSessionAffinityHeaders"], true, "unknown keys survive");
        assert_eq!(models["providers"]["magpie"]["models"][0]["thinkingLevelMap"]["high"], "high");
        assert_eq!(models["providers"]["deepseek"]["apiKey"], "sk-abcdef1234563f2a");
        assert_eq!(models["providers"]["deepseek"]["models"][0]["cost"]["output"], 1.1);
        assert_eq!(std::fs::read_to_string(backup_path(&paths.pi_models())).unwrap(), MODELS, "the original is backed up");
        assert_eq!(std::fs::read_to_string(paths.codex_config()).unwrap(), CONFIG, "Codex untouched when not selected");

        let snapshot = read(&paths);
        let provider = snapshot.providers.iter().find(|provider| provider.id == "deepseek").unwrap();
        assert!(!provider.managed && provider.pi && provider.codex.is_none());
        assert_eq!(provider.key, KeyState::File("sk-••••3f2a".into()));

        // Editing without a key keeps the old one; renaming the default model follows.
        set_pi_default(&paths, Some(("deepseek", "deepseek-chat")), Some(Effort::Medium)).unwrap();
        let mut edit = deepseek();
        edit.key = None;
        edit.name = "DeepSeek 官方".into();
        save_provider(&paths, &edit, true).unwrap();
        let renamed = ProviderModel { id: "deepseek-v4".into(), name: "DeepSeek V4".into(), context_window: 128_000, ..Default::default() };
        save_model(&paths, "deepseek", Some("deepseek-chat"), &renamed).unwrap();
        let models: Value = serde_json::from_str(&std::fs::read_to_string(paths.pi_models()).unwrap()).unwrap();
        assert_eq!(models["providers"]["deepseek"]["apiKey"], "sk-abcdef1234563f2a");
        assert_eq!(models["providers"]["deepseek"]["name"], "DeepSeek 官方");
        assert_eq!(models["providers"]["deepseek"]["models"][0]["id"], "deepseek-v4");
        let settings: Value = serde_json::from_str(&std::fs::read_to_string(paths.pi_settings()).unwrap()).unwrap();
        assert_eq!(settings["defaultModel"], "deepseek-v4");
        assert_eq!(settings["defaultThinkingLevel"], "medium");
        assert_eq!(settings["theme"], "dark");
        assert!(save_model(&paths, "deepseek", None, &renamed).is_err(), "duplicate model IDs are refused");
        assert!(save_model(&paths, "magpie", None, &renamed).is_err(), "magpie's models are read-only");

        delete_provider(&paths, "deepseek", Some(("magpie", "qoder/dfmodel")), None).unwrap();
        let snapshot = read(&paths);
        assert_eq!(snapshot.providers.len(), 1);
        assert_eq!(snapshot.pi_default.model.as_deref(), Some("qoder/dfmodel"), "the default falls back");
        assert!(delete_provider(&paths, "magpie", None, None).is_err());
    }

    #[test]
    fn codex_provider_tables_keep_comments_and_unrelated_tables() {
        let dir = tempfile::tempdir().unwrap();
        let paths = seed(dir.path());
        let mut spec = deepseek();
        spec.id = "relay".into();
        spec.name = "Relay".into();
        spec.api = Api::Responses;
        spec.codex = true;
        spec.pi = false;
        save_provider(&paths, &spec, false).unwrap();
        let text = std::fs::read_to_string(paths.codex_config()).unwrap();
        assert!(text.starts_with("# magpie: points at magpie's local gateway\n"), "{text}");
        assert!(text.contains("[plugins.\"x@y\"]"));
        assert!(text.contains("[model_providers.relay]"));
        assert!(text.contains("wire_api = \"responses\""));
        assert!(text.contains("experimental_bearer_token = \"sk-abcdef1234563f2a\""));
        set_codex_default(&paths, "relay-large", Some(Effort::Off), Some("relay")).unwrap();
        let snapshot = read(&paths);
        assert_eq!(snapshot.codex_default.provider.as_deref(), Some("relay"));
        assert_eq!(snapshot.codex_default.effort, Some(Effort::Off));
        let relay = snapshot.providers.iter().find(|provider| provider.id == "relay").unwrap();
        assert_eq!(relay.codex, Some(CodexRoute::Table));
        assert!(!relay.pi);
        // Choosing a catalog model again stops using the custom table.
        set_codex_default(&paths, "gpt-6.2-sol", None, None).unwrap();
        assert_eq!(read(&paths).codex_default.provider, None);
        delete_provider(&paths, "relay", None, Some("gpt-6.2-sol")).unwrap();
        let text = std::fs::read_to_string(paths.codex_config()).unwrap();
        assert!(!text.contains("relay"));
        assert!(text.contains("[model_providers.magpie]"));
    }

    #[test]
    fn parses_openai_openrouter_and_magpie_model_lists() {
        let list = json!({ "data": [
            { "id": "openai/gpt-6.2", "name": "GPT-6.2", "context_length": 500000, "pricing": { "prompt": "0.000002", "completion": "0.00001" },
              "architecture": { "input_modalities": ["text", "image"] }, "supported_parameters": ["reasoning"] },
            { "id": "auto/minimax-m4", "display_name": "MiniMax M4", "context_window": 1000000, "max_output_tokens": 128000,
              "modalities": { "input": ["text", "image"] }, "reasoning": true },
            { "id": "plain" },
        ]});
        let models = parse_models(&list);
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].price, Some((2., 10.)));
        assert!(models[0].image && models[0].reasoning);
        assert_eq!(models[1].name, "MiniMax M4");
        assert_eq!(models[1].max_tokens, 128_000);
        assert_eq!(models[2].context_window, 128_000);
        assert_eq!(slug(" DeepSeek 官方 API "), "deepseek-api");
        assert_eq!(mask("sk-short"), "••••");
    }

    #[test]
    fn classifies_where_a_key_lives() {
        assert_eq!(KeyState::classify("!security find-generic-password -s peregrine.x -a peregrine -w"), KeyState::Keychain);
        assert_eq!(KeyState::classify("${DEEPSEEK_KEY}"), KeyState::Env("DEEPSEEK_KEY".into()));
        assert_eq!(KeyState::classify("!op read x"), KeyState::Command);
        assert_eq!(KeyState::classify(NO_KEY), KeyState::None);
    }
}
