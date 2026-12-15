//! Dolina owns the model catalog. Agent files are read only on explicit import.
use std::{
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const KEYCHAIN_ACCOUNT: &str = "dolina";
pub(crate) mod bridge;
mod unified;
pub use unified::*;

#[derive(Clone, Debug)]
pub struct Paths {
    pub home: PathBuf,
    pub pi: PathBuf,
    pub codex: PathBuf,
    pub opencode: PathBuf,
    /// OpenCode's config directory, `~/.config/opencode` unless `XDG_CONFIG_HOME` moves it.
    pub opencode_config: PathBuf,
    /// No plaintext fallback when the system credential store is unavailable.
    pub keychain: bool,
}

impl Paths {
    pub fn detect() -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        let env = |name| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        Self {
            pi: env("PI_CODING_AGENT_DIR").unwrap_or_else(|| home.join(".pi/agent")),
            codex: env("CODEX_HOME").unwrap_or_else(|| home.join(".codex")),
            opencode: env("XDG_DATA_HOME")
                .unwrap_or_else(|| home.join(".local/share"))
                .join("opencode"),
            opencode_config: env("XDG_CONFIG_HOME")
                .unwrap_or_else(|| home.join(".config"))
                .join("opencode"),
            keychain: cfg!(target_os = "macos") && std::env::var_os("DOLINA_NO_KEYCHAIN").is_none(),
            home,
        }
    }

    pub fn pi_models(&self) -> PathBuf {
        self.pi.join("models.json")
    }
    pub fn pi_auth(&self) -> PathBuf {
        self.pi.join("auth.json")
    }
    pub fn codex_config(&self) -> PathBuf {
        self.codex.join("config.toml")
    }
    pub fn codex_auth(&self) -> PathBuf {
        self.codex.join("auth.json")
    }
    pub fn opencode_auth(&self) -> PathBuf {
        self.opencode.join("auth.json")
    }
    pub fn opencode_config(&self) -> PathBuf {
        self.opencode_config.join("opencode.json")
    }
    pub fn claude_settings(&self) -> PathBuf {
        std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.home.join(".claude"))
            .join("settings.json")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyState {
    None,
    Pending,
    Keychain(String),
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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<agent_core::Effort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pricing: Option<agent_core::TokenPricing>,
}

impl ProviderModel {
    fn from_pi(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?.to_owned();
        let cost = value["cost"].as_object();
        Some(Self {
            name: value["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .unwrap_or(&id)
                .to_owned(),
            context_window: value["contextWindow"].as_u64().unwrap_or(0),
            max_tokens: value["maxTokens"].as_u64().unwrap_or(0),
            image: value["input"]
                .as_array()
                .is_some_and(|input| input.iter().any(|kind| kind == "image")),
            reasoning: value["reasoning"].as_bool().unwrap_or(false),
            price: cost.map(|cost| {
                (
                    cost.get("input").and_then(Value::as_f64).unwrap_or(0.),
                    cost.get("output").and_then(Value::as_f64).unwrap_or(0.),
                )
            }),
            id,
            ..Default::default()
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api: Api,
    pub key: KeyState,
    /// Written by the magpie gateway; it rewrites the entry on its next sync, so it is read-only here.
    pub managed: bool,
    pub models: Vec<ProviderModel>,
    /// The masked key kept next to a Keychain secret.
    pub key_hint: Option<String>,
}

pub fn host_of(url: &str) -> String {
    let rest = url.trim().split_once("://").map_or(url.trim(), |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest).to_owned()
}

pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_owned();
    if out.is_empty() { "provider".into() } else { out }
}

fn read_json(path: &Path) -> io::Result<Option<Value>> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(Some(json!({}))),
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_toml(path: &Path) -> io::Result<Option<toml_edit::DocumentMut>> {
    match std::fs::read_to_string(path) {
        Ok(text) => text
            .parse()
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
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

fn keychain_service(id: &str) -> String {
    format!("dolina.{id}")
}

pub(crate) fn keychain_set(paths: &Paths, id: &str, secret: &str) -> Result<(), String> {
    keychain_write(paths, id, secret, &mask(secret).replace('•', "*"))
}

pub(crate) fn keychain_set_hidden(paths: &Paths, id: &str, secret: &str) -> Result<(), String> {
    keychain_write(paths, id, secret, "OAuth")
}

fn keychain_write(paths: &Paths, id: &str, secret: &str, hint: &str) -> Result<(), String> {
    if !paths.keychain {
        return Err("系统凭据库不可用，未保存密钥".into());
    }
    if secret.chars().any(char::is_control) {
        return Err("密钥里不能有换行或控制字符".into());
    }
    // The secret goes through stdin so it never shows up in the process list.
    let quote = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
    let line = format!(
        "add-generic-password -U -s {} -a {} -l {} -j {} -w {}\n",
        quote(&keychain_service(id)),
        quote(KEYCHAIN_ACCOUNT),
        quote(&format!("Dolina · {id}")),
        quote(hint),
        quote(secret)
    );
    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("打不开钥匙串：{error}"))?;
    child
        .stdin
        .take()
        .ok_or("打不开钥匙串")?
        .write_all(line.as_bytes())
        .map_err(|error| format!("写入钥匙串失败：{error}"))?;
    let output = child
        .wait_with_output()
        .map_err(|error| format!("写入钥匙串失败：{error}"))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() || stderr.contains("error") {
        return Err(format!("写入钥匙串失败：{}", stderr.trim()));
    }
    Ok(())
}

/// The masked key saved as the item's comment, so showing it never reads the secret.
pub(crate) fn keychain_get(paths: &Paths, id: &str) -> Option<String> {
    keychain_password(paths, id)
        .map(|key| key.trim().to_owned())
        .filter(|key| !key.is_empty())
}

/// security(1) terminates its output with a newline. Spaces belong to the password.
pub(crate) fn keychain_password(paths: &Paths, id: &str) -> Option<String> {
    if !paths.keychain {
        return None;
    }
    let output = Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            &keychain_service(id),
            "-a",
            KEYCHAIN_ACCOUNT,
            "-w",
        ])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let bytes = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    std::str::from_utf8(bytes)
        .ok()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub(crate) fn keychain_delete(paths: &Paths, id: &str) {
    let _ = keychain_delete_checked(paths, id);
}

/// A retry may find that an earlier deletion already succeeded. security(1)
/// returns the low byte of errSecItemNotFound (-25300) in that case.
pub(crate) fn keychain_delete_checked(paths: &Paths, id: &str) -> bool {
    paths.keychain
        && Command::new("/usr/bin/security")
            .args([
                "delete-generic-password",
                "-s",
                &keychain_service(id),
                "-a",
                KEYCHAIN_ACCOUNT,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success() || status.code() == Some(44))
}

/// Resolves a key the way pi does: `!command`, `$NAME`, or the literal value.
pub struct ProviderSpec {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api: Api,
    /// `None` keeps the key the provider already has.
    pub key: Option<String>,
    pub models: Vec<ProviderModel>,
}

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
    if !valid_url(base) {
        return Err(fail(
            "Base URL 要以 http:// 或 https:// 开头。".into(),
            Some(Field::Url),
        ));
    }
    let quote = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
    let base = if api == Api::Anthropic && !base.ends_with("/v1") {
        format!("{base}/v1")
    } else if api == Api::Google && !base.ends_with("/v1beta") && !base.ends_with("/v1") {
        format!("{base}/v1beta")
    } else {
        base.to_owned()
    };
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
    if api == Api::Anthropic {
        config.push_str("header = \"anthropic-version: 2023-06-01\"\n");
    }
    let started = Instant::now();
    let mut child = Command::new("curl")
        .args([
            "-q",
            "--globoff",
            "-sS",
            "--connect-timeout",
            "8",
            "--max-time",
            "20",
            "-K",
            "-",
            "-w",
            "\n%{http_code}",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| fail(format!("没法发请求：{error}"), None))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(config.as_bytes());
    }
    let mut stdout = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout);
    }
    let output = child
        .wait_with_output()
        .map_err(|error| fail(format!("没法发请求：{error}"), None))?;
    let elapsed = started.elapsed();
    match output.status.code() {
        Some(0) => {}
        Some(6) => {
            return Err(fail(
                format!("找不到 {host}。检查 Base URL 和网络后重试。"),
                Some(Field::Url),
            ));
        }
        Some(7) => {
            return Err(fail(
                format!("连不上 {host}（拒绝连接）。检查 Base URL 和网络后重试。"),
                Some(Field::Url),
            ));
        }
        Some(28) => {
            return Err(fail(
                format!("连不上 {host}（连接超时）。检查 Base URL 和网络后重试。"),
                Some(Field::Url),
            ));
        }
        Some(3) => return Err(fail("Base URL 格式不对。".into(), Some(Field::Url))),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(fail(
                format!("连不上 {host}：{}", stderr.trim().trim_start_matches("curl: ")),
                Some(Field::Url),
            ));
        }
    }
    let (body, status) = stdout.rsplit_once('\n').unwrap_or(("", stdout.as_str()));
    let status: u16 = status.trim().parse().unwrap_or(0);
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let detail = parsed
        .as_ref()
        .and_then(|value| {
            value["error"]["message"]
                .as_str()
                .or(value["error"].as_str())
                .or(value["message"].as_str())
        })
        .map(|text| text.chars().take(120).collect::<String>());
    match status {
        200..=299 => {}
        401 | 403 => {
            return Err(fail(
                format!(
                    "{status} {}：密钥不对或已失效。检查 API Key 后重试。",
                    if status == 401 { "Unauthorized" } else { "Forbidden" }
                ),
                Some(Field::Key),
            ));
        }
        404 => {
            return Err(fail(
                format!("{host} 上没有 /models（404）。检查 Base URL，多数服务以 /v1 结尾。"),
                Some(Field::Url),
            ));
        }
        _ => {
            return Err(fail(
                format!(
                    "{host} 返回 {status}{}",
                    detail.map(|text| format!("：{text}")).unwrap_or_default()
                ),
                None,
            ));
        }
    }
    let Some(value) = parsed else {
        return Err(fail(
            format!("{host} 返回的不是模型列表。检查 Base URL。"),
            Some(Field::Url),
        ));
    };
    Ok(Fetched {
        models: parse_models(&value),
        elapsed,
    })
}

pub fn parse_models(value: &Value) -> Vec<ProviderModel> {
    let list = value["data"]
        .as_array()
        .or(value["models"].as_array())
        .or(value.as_array());
    let number = |entry: &Value, keys: &[&str]| {
        keys.iter().find_map(|key| {
            let mut item = entry;
            for part in key.split('.') {
                item = &item[part];
            }
            item.as_u64()
                .or_else(|| item.as_str().and_then(|text| text.parse().ok()))
        })
    };
    let price = |item: &Value| {
        item.as_f64()
            .or_else(|| item.as_str().and_then(|text| text.parse().ok()))
    };
    let mut out: Vec<ProviderModel> = Vec::new();
    for entry in list.into_iter().flatten() {
        let Some(id) = entry["id"]
            .as_str()
            .or(entry["name"].as_str())
            .map(|id| id.trim_start_matches("models/").to_owned())
        else {
            continue;
        };
        if out.iter().any(|model| model.id == id) {
            continue;
        }
        let name = entry["display_name"]
            .as_str()
            .or(entry["displayName"].as_str())
            .or(entry["name"]
                .as_str()
                .filter(|name| name.trim_start_matches("models/") != id))
            .unwrap_or(&id)
            .to_owned();
        let modalities = [
            &entry["modalities"]["input"],
            &entry["modalities"],
            &entry["input_modalities"],
            &entry["architecture"]["input_modalities"],
        ];
        let image = modalities.iter().any(|list| {
            list.as_array()
                .is_some_and(|list| list.iter().any(|kind| kind == "image"))
        }) || entry["architecture"]["modality"]
            .as_str()
            .is_some_and(|text| text.contains("image"));
        let reasoning = entry["reasoning"].as_bool().unwrap_or(false)
            || entry["supported_parameters"]
                .as_array()
                .is_some_and(|list| list.iter().any(|item| item == "reasoning"))
            || entry["thinking"].as_bool().unwrap_or(false);
        let pricing = &entry["pricing"];
        let cost = match (price(&pricing["prompt"]), price(&pricing["completion"])) {
            (Some(input), Some(output)) => Some((round_price(input * 1e6), round_price(output * 1e6))),
            _ => None,
        };
        out.push(ProviderModel {
            context_window: number(
                entry,
                &[
                    "context_window",
                    "context_length",
                    "contextWindow",
                    "inputTokenLimit",
                    "max_input_tokens",
                    "top_provider.context_length",
                ],
            )
            .unwrap_or(128_000),
            max_tokens: number(
                entry,
                &[
                    "max_output_tokens",
                    "outputTokenLimit",
                    "max_tokens",
                    "top_provider.max_completion_tokens",
                ],
            )
            .unwrap_or(0),
            image,
            reasoning,
            price: cost,
            name,
            id,
            ..Default::default()
        });
    }
    out
}

fn round_price(value: f64) -> f64 {
    (value * 10_000.).round() / 10_000.
}

/// Tests a configured provider with the key its config points at.
pub fn test_provider(paths: &Paths, provider: &Provider) -> Result<Fetched, FetchError> {
    let key = secret(paths, provider).map_err(|message| FetchError {
        message,
        field: Some(Field::Key),
    })?;
    fetch_models(&provider.base_url, provider.api, key.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
