//! OAuth for Peregrine-owned HTTP MCP services. The browser gets only an
//! authorization URL; the Agent, stage manifests and library never get tokens.
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener};
use std::path::Path;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{
    StatusCode, Url,
    blocking::{Client, Response},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

use super::{Result, approval, canonical, err};

pub(super) const LOGIN_REQUIRED: &str = "MCP 服务需要 OAuth 登录；请在设置中测试连接";
pub(super) const NEEDS_CLIENT: &str = "该服务未开放动态注册，请填写自己的 OAuth 客户端";
const MISSING_SECRET: &str = "需要重新登录，请重新填写 OAuth 客户端密钥";
const LIMIT: u64 = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);

fn client() -> Result<Client> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIMEOUT)
        .build()
        .map_err(|_| "无法创建 OAuth HTTP 客户端".into())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
}

fn endpoint(raw: &str, local: bool) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| "OAuth 地址无效")?;
    if url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https" || local && loopback(&url) && url.scheme() == "http")
        || !local && loopback(&url)
        || !local
            && url.host_str().is_some_and(|h| {
                h.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok()
            })
    {
        return Err("OAuth 地址必须使用受支持的 HTTPS 地址（本机测试除外）".into());
    }
    Ok(url)
}

fn json<T: DeserializeOwned>(response: Response) -> Result<T> {
    if !response.status().is_success() {
        return Err(format!(
            "OAuth 服务返回 HTTP {}",
            response.status().as_u16()
        ));
    }
    let mut buffer = Vec::new();
    response
        .take(LIMIT + 1)
        .read_to_end(&mut buffer)
        .map_err(|_| "读取 OAuth 响应失败")?;
    if buffer.len() as u64 > LIMIT {
        return Err("OAuth 响应超过大小限制".into());
    }
    serde_json::from_slice(&buffer).map_err(|_| "OAuth 响应格式无效".into())
}

// Parse parameter boundaries including quoted commas/escapes. Ignore non-Bearer
// challenges rather than interpreting credentials from unrelated schemes.
fn bearer_param(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
    for field in headers.get_all(reqwest::header::WWW_AUTHENTICATE) {
        let Ok(field) = field.to_str() else { continue };
        let mut bearer = false;
        let mut start = 0;
        let mut quoted = false;
        let mut escaped = false;
        for (index, ch) in field
            .char_indices()
            .chain(std::iter::once((field.len(), ',')))
        {
            if escaped {
                escaped = false;
                continue;
            }
            if quoted && ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == '"' {
                quoted = !quoted;
                continue;
            }
            if ch != ',' || quoted {
                continue;
            }
            let mut part = field[start..index].trim();
            start = index + 1;
            if let Some((scheme, tail)) = part.split_once(char::is_whitespace)
                && !scheme.contains('=')
                && !tail.trim_start().starts_with('=')
            {
                bearer = scheme.eq_ignore_ascii_case("Bearer");
                part = tail.trim_start();
            }
            if bearer
                && let Some((key, val)) = part.split_once('=')
                && key.trim().eq_ignore_ascii_case(name)
            {
                let val = val.trim();
                return Some(
                    val.strip_prefix('"')
                        .and_then(|s| s.strip_suffix('"'))
                        .unwrap_or(val)
                        .into(),
                );
            }
        }
    }
    None
}

fn well_known(base: &Url, key: &str, path: bool) -> Url {
    let mut url = base.clone();
    let tail = if path {
        base.path().trim_end_matches('/')
    } else {
        ""
    };
    url.set_path(&format!("/.well-known/{key}{tail}"));
    url.set_query(None);
    url
}

#[derive(Deserialize)]
struct ResourceMetadata {
    resource: String,
    authorization_servers: Vec<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
}

#[derive(Deserialize)]
struct IssuerMetadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: Option<String>,
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
    #[serde(default)]
    code_challenge_methods_supported: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OAuthClient {
    pub client_id: String,
    pub redirect_port: u16,
    // Omitting this on legacy clients preserves their serialized Keychain binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    redirect_uri: Option<String>,
    pub has_secret: bool,
    // A replacement, even one with the same ID and a rotated secret, gets
    // new Keychain entries. It cannot overwrite a working configuration.
    revision: String,
}

pub(super) fn default_redirect(port: u16) -> String {
    format!("http://127.0.0.1:{port}/oauth/callback")
}

pub(super) fn callback_url(raw: &str) -> Result<Url> {
    const INVALID: &str = "请输入本机 HTTP 地址，例如 http://localhost:53682/callback";
    let url = Url::parse(raw).map_err(|_| INVALID)?;
    if !raw.get(..7).is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
        || raw.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\')
        || !loopback(&url) || url.fragment().is_some() || !url.username().is_empty()
        || url.password().is_some() || url.port() == Some(0)
    {
        return Err(INVALID.into());
    }
    let mut keys = BTreeSet::new();
    for (key, _) in url.query_pairs() {
        if matches!(key.as_ref(), "state" | "code" | "iss" | "error" | "error_description" | "error_uri") || !keys.insert(key) {
            return Err("回调地址的查询参数不能重复或占用 OAuth 参数".into());
        }
    }
    Ok(url)
}

impl OAuthClient {
    pub(super) fn new(id: &str, redirect: &str, has_secret: bool) -> Result<Self> {
        let port = callback_url(redirect)?.port_or_known_default().ok_or("缺少回调端口")?;
        let client = Self {
            client_id: id.trim().into(),
            redirect_port: port,
            redirect_uri: Some(redirect.to_owned()),
            has_secret,
            revision: approval::token()?,
        };
        client.validate()?;
        Ok(client)
    }

    pub(super) fn redirect(&self) -> String {
        self.redirect_uri.clone().unwrap_or_else(|| default_redirect(self.redirect_port))
    }

    fn validate(&self) -> Result<()> {
        if self.client_id.trim().is_empty() || self.client_id.chars().any(char::is_control) {
            return Err("请输入有效的 OAuth 客户端 ID".into());
        }
        if self.redirect_port == 0 {
            return Err("回调端口必须在 1 到 65535 之间".into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ClientAuth {
    #[default]
    Registered,
    None,
    ClientSecretBasic,
    ClientSecretPost,
}

impl ClientAuth {
    fn custom(secret: bool, methods: Option<&[String]>) -> Result<Self> {
        let supports = |name| methods.is_some_and(|list| list.iter().any(|s| s == name));
        if !secret && (methods.is_none() || supports("none")) {
            Ok(Self::None)
        } else if secret && (methods.is_none() || supports("client_secret_basic")) {
            Ok(Self::ClientSecretBasic)
        } else if secret && supports("client_secret_post") {
            Ok(Self::ClientSecretPost)
        } else {
            Err("这个服务要求的客户端认证方式暂不支持".into())
        }
    }

    fn needs_secret(self) -> bool {
        matches!(self, Self::ClientSecretBasic | Self::ClientSecretPost)
    }
}

pub(super) struct Pending {
    pub(super) dynamic_registration: bool,
    listener: TcpListener,
    browser: Url,
    redirect: String,
    verifier: String,
    state: String,
    binding: Credential,
    secret: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Credential {
    resource: String,
    issuer: String,
    token_endpoint: String,
    client_id: String,
    #[serde(default)]
    client: ClientAuth,
    refresh_token: Option<String>,
    access_token: String,
    expires: Option<u64>,
    #[serde(default)]
    refresh_at: Option<u64>,
}

#[derive(Deserialize)]
struct ClientRegistration {
    client_id: String,
    token_endpoint_auth_method: Option<String>,
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    token_type: String,
    expires_in: Option<u64>,
}

impl Credential {
    fn set_tokens(&mut self, tokens: Tokens) -> Result<()> {
        if tokens.access_token.is_empty()
            || !tokens.token_type.eq_ignore_ascii_case("Bearer")
            || tokens
                .access_token
                .bytes()
                .any(|b| !(33..=126).contains(&b))
        {
            return Err("OAuth 服务没有返回有效的 Bearer 令牌".into());
        }
        self.access_token = tokens.access_token;
        if let Some(refresh) = tokens.refresh_token {
            self.refresh_token = Some(refresh);
        }
        let issued_at = now();
        self.expires = tokens.expires_in.map(|age| issued_at.saturating_add(age));
        self.refresh_at = tokens
            .expires_in
            .map(|age| issued_at.saturating_add(age - (age / 5).min(30)));
        Ok(())
    }

    pub(super) fn header(&self) -> String {
        format!("Bearer {}", self.access_token)
    }

    fn request_tokens<'a>(
        &'a self,
        mut form: Vec<(&'a str, &'a str)>,
        secret: Option<&'a str>,
    ) -> Result<Response> {
        let resource = Url::parse(&self.resource).map_err(err)?;
        let url = endpoint(&self.token_endpoint, loopback(&resource))?;
        let mut request = client()?.post(url);
        form.push(("resource", &self.resource));
        if self.client == ClientAuth::ClientSecretBasic {
            let encode =
                |s: &str| form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
            request = request.basic_auth(
                encode(&self.client_id),
                Some(encode(secret.ok_or(MISSING_SECRET)?)),
            );
        } else {
            form.push(("client_id", &self.client_id));
            if self.client == ClientAuth::ClientSecretPost {
                form.push(("client_secret", secret.ok_or(MISSING_SECRET)?));
            }
        }
        request
            .form(&form)
            .send()
            .map_err(|_| "无法连接 OAuth 令牌服务".into())
    }

    fn refresh(&mut self, secret: Option<&str>) -> Result<()> {
        let refresh = self.refresh_token.as_deref().ok_or(LOGIN_REQUIRED)?;
        let response = self.request_tokens(
            vec![("grant_type", "refresh_token"), ("refresh_token", refresh)],
            secret,
        )?;
        if matches!(
            response.status(),
            StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED
        ) {
            return Err(LOGIN_REQUIRED.into());
        }
        self.set_tokens(json(response)?)
    }
}

fn get_document<T: DeserializeOwned>(http: &Client, url: Url) -> Result<Option<T>> {
    let reply = http
        .get(url)
        .send()
        .map_err(|_| "无法连接 OAuth 元数据地址")?;
    match reply.status() {
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => Ok(None),
        _ => json(reply).map(Some),
    }
}

pub(super) fn prepare(
    raw: &str,
    custom: Option<&OAuthClient>,
    secret: Option<String>,
) -> Result<Pending> {
    let raw_url = Url::parse(raw).map_err(err)?;
    let local = loopback(&raw_url);
    let url = endpoint(raw, local)?;
    let http = client()?;
    let challenge = http
        .post(url.clone())
        .header("accept", "application/json, text/event-stream")
        .json(
            &serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-03-26","capabilities":{},
            "clientInfo":{"name":"Peregrine","version":env!("CARGO_PKG_VERSION")}}}),
        )
        .send()
        .map_err(|_| "无法读取 MCP 授权要求")?;
    let advertised = bearer_param(challenge.headers(), "resource_metadata");
    let mut scope = bearer_param(challenge.headers(), "scope");
    let mut metadata_urls = vec![];
    if let Some(advertised) = advertised {
        metadata_urls.push(endpoint(&advertised, local)?);
    }
    for fallback in [
        well_known(&url, "oauth-protected-resource", true),
        well_known(&url, "oauth-protected-resource", false),
    ] {
        if !metadata_urls.contains(&fallback) {
            metadata_urls.push(fallback);
        }
    }
    let mut metadata = None;
    for candidate in metadata_urls {
        if let Some(value) = get_document::<ResourceMetadata>(&http, candidate)? {
            metadata = Some(value);
            break;
        }
    }
    let metadata = metadata.ok_or("该服务未发布 OAuth Protected Resource Metadata")?;
    if endpoint(&metadata.resource, local)? != url {
        return Err("OAuth 资源标识与已添加的 MCP 地址不匹配".into());
    }
    if scope.is_none() && !metadata.scopes_supported.is_empty() {
        scope = Some(metadata.scopes_supported.join(" "));
    }
    let issuer = endpoint(
        metadata
            .authorization_servers
            .first()
            .ok_or("MCP 未声明 OAuth 授权服务器")?,
        local,
    )?;
    if issuer.query().is_some() {
        return Err("OAuth issuer 不能带查询参数".into());
    }
    let mut oidc = issuer.clone();
    oidc.set_path(&format!(
        "{}/.well-known/openid-configuration",
        issuer.path().trim_end_matches('/')
    ));
    let mut server = None;
    let mut candidates = vec![
        well_known(&issuer, "oauth-authorization-server", true),
        well_known(&issuer, "openid-configuration", true),
    ];
    if !candidates.contains(&oidc) {
        candidates.push(oidc);
    }
    for candidate in candidates {
        if let Some(value) = get_document::<IssuerMetadata>(&http, candidate)? {
            server = Some(value);
            break;
        }
    }
    let server = server.ok_or("没有找到 OAuth 授权服务器元数据")?;
    if endpoint(&server.issuer, local)? != issuer
        || !server
            .code_challenge_methods_supported
            .iter()
            .any(|method| method == "S256")
    {
        return Err("OAuth issuer 不匹配，或服务不支持 PKCE S256".into());
    }
    let mut browser = endpoint(&server.authorization_endpoint, local)?;
    let token_endpoint = endpoint(&server.token_endpoint, local)?;
    if let Some(config) = custom {
        config.validate()?;
        if config.has_secret != secret.as_ref().is_some_and(|s| !s.is_empty()) {
            return Err(MISSING_SECRET.into());
        }
    } else if server.registration_endpoint.is_none() {
        return Err(NEEDS_CLIENT.into());
    }
    let custom_redirect = custom.map(OAuthClient::redirect);
    let callback = custom_redirect.as_deref().map(callback_url).transpose()?;
    let ip = match callback.as_ref().and_then(Url::host_str) {
        Some("[::1]") => IpAddr::V6(Ipv6Addr::LOCALHOST),
        _ => IpAddr::V4(Ipv4Addr::LOCALHOST),
    };
    let port = callback.as_ref().and_then(Url::port_or_known_default).unwrap_or(0);
    let listener = TcpListener::bind((ip, port)).map_err(|e| {
        if port != 0 && e.kind() == std::io::ErrorKind::AddrInUse {
            format!("回调端口 {port} 被占用，请释放端口或更换已登记的回调端口")
        } else {
            format!("无法监听本机回调端口：{e}")
        }
    })?;
    listener.set_nonblocking(true).map_err(err)?;
    let port = listener.local_addr().map_err(err)?.port();
    let redirect = custom_redirect.unwrap_or_else(|| default_redirect(port));
    let (client_id, auth) = if let Some(config) = custom {
        (
            config.client_id.clone(),
            ClientAuth::custom(
                config.has_secret,
                server.token_endpoint_auth_methods_supported.as_deref(),
            )?,
        )
    } else {
        let register = endpoint(
            server
                .registration_endpoint
                .as_deref()
                .ok_or(NEEDS_CLIENT)?,
            local,
        )?;
        let registration: ClientRegistration = json(http.post(register).json(&serde_json::json!({
        "client_name":"Peregrine", "redirect_uris":[redirect.as_str()],
        "token_endpoint_auth_method":"none", "grant_types":["authorization_code","refresh_token"],
        "response_types":["code"]
    })).send().map_err(|_| "OAuth 客户端注册请求失败")?)?;
        if registration.client_id.is_empty()
            || registration
                .token_endpoint_auth_method
                .is_some_and(|auth| auth != "none")
        {
            return Err("授权服务器未注册可用的公共 OAuth 客户端".into());
        }
        (registration.client_id, ClientAuth::Registered)
    };
    let state = approval::token()?;
    let verifier = approval::token()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let resource = url.to_string();
    if browser.query_pairs().any(|(key, _)| {
        matches!(
            key.as_ref(),
            "client_id"
                | "redirect_uri"
                | "state"
                | "code_challenge"
                | "code_challenge_method"
                | "scope"
                | "resource"
                | "response_type"
        )
    }) {
        return Err("OAuth 授权地址预置了保留参数".into());
    }
    {
        let mut query = browser.query_pairs_mut();
        query.extend_pairs([
            ("client_id", client_id.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("response_type", "code"),
            ("state", state.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("resource", resource.as_str()),
        ]);
        if let Some(scope) = scope.filter(|s| !s.is_empty()) {
            query.append_pair("scope", &scope);
        }
    }
    Ok(Pending {
        dynamic_registration: server.registration_endpoint.is_some(),
        listener,
        browser,
        redirect,
        verifier,
        state,
        secret,
        binding: Credential {
            resource,
            issuer: issuer.into(),
            token_endpoint: token_endpoint.into(),
            client_id,
            client: auth,
            refresh_token: None,
            access_token: String::new(),
            expires: None,
            refresh_at: None,
        },
    })
}

impl Pending {
    pub(super) fn url(&self) -> &str {
        self.browser.as_str()
    }

    fn callback(&self, cancel: &AtomicBool) -> Result<String> {
        let redirect = callback_url(&self.redirect)?;
        let deadline = Instant::now() + Duration::from_secs(180);
        while !cancel.load(Ordering::Acquire) && Instant::now() < deadline {
            match self.listener.accept() {
                Ok((mut stream, address)) => {
                    if !address.ip().is_loopback() {
                        continue;
                    }
                    stream.set_nonblocking(false).map_err(err)?;
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                    let mut line = String::new();
                    let _ = BufReader::new(&stream).take(8192).read_line(&mut line);
                    let params = line.split_ascii_whitespace().collect::<Vec<_>>();
                    let callback = match params.as_slice() {
                        ["GET", target, "HTTP/1.1" | "HTTP/1.0"]
                            if target.split_once('?').is_some_and(|(path, _)| path == redirect.path()) =>
                        {
                            redirect.join(target).ok().filter(|url| url.origin() == redirect.origin() && url.fragment().is_none())
                        }
                        _ => None,
                    };
                    let mut fields = BTreeMap::new();
                    let unique = callback.as_ref().is_some_and(|url| {
                        url.query_pairs().all(|(key, value)| {
                            fields
                                .insert(key.into_owned(), value.into_owned())
                                .is_none()
                        })
                    });
                    let valid = unique
                        && redirect.query_pairs().all(|(key, val)| fields.get(key.as_ref()).is_some_and(|v| v == val.as_ref()))
                        && fields.get("state") == Some(&self.state)
                        && fields
                            .get("iss")
                            .is_none_or(|issuer| issuer == &self.binding.issuer)
                        && !cancel.load(Ordering::Acquire);
                    let code = valid
                        .then(|| fields.get("code").cloned())
                        .flatten()
                        .filter(|s| !s.is_empty());
                    let (status, body) = if valid && fields.contains_key("error") {
                        (
                            "400 Bad Request",
                            "Authorization declined. Return to Peregrine.",
                        )
                    } else if code.is_some() {
                        ("200 OK", "Authorization received. Return to Peregrine.")
                    } else {
                        ("400 Bad Request", "Invalid OAuth callback.")
                    };
                    let _ = write!(
                        &mut stream,
                        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    if valid && fields.contains_key("error") {
                        return Err("OAuth 登录未获授权".into());
                    }
                    if let Some(code) = code {
                        return Ok(code);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(60))
                }
                Err(_) => return Err("OAuth 本机回调监听失败".into()),
            }
        }
        Err("OAuth 登录已取消或超时".into())
    }

    pub(super) fn finish(mut self, cancel: &AtomicBool) -> Result<Credential> {
        let code = self.callback(cancel)?;
        if cancel.load(Ordering::Acquire) {
            return Err("OAuth 登录已取消".into());
        }
        let response = self.binding.request_tokens(
            vec![
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", self.redirect.as_str()),
                ("code_verifier", &self.verifier),
            ],
            self.secret.as_deref(),
        )?;
        self.binding.set_tokens(json(response)?)?;
        Ok(self.binding)
    }
}

struct Cached {
    credential: Credential,
    invalid: bool,
}

#[derive(Default)]
enum Stored {
    #[default]
    Unloaded,
    Missing,
    Credential(Box<Cached>),
}

type Vault = Arc<Mutex<Stored>>;

static VAULTS: Mutex<BTreeMap<String, Vault>> = Mutex::new(BTreeMap::new());

#[derive(Clone)]
pub(super) struct Binding {
    id: String,
    secret_id: Option<String>,
    resource: String,
    vault: Vault,
}

impl Binding {
    pub(super) fn new(
        root: &Path,
        name: &str,
        url: &str,
        custom: Option<&OAuthClient>,
    ) -> Result<Self> {
        let resource = Url::parse(url).map_err(err)?.to_string();
        let mut digest = Sha256::new();
        digest.update(canonical(root).as_os_str().as_encoded_bytes());
        digest.update([0]);
        digest.update(resource.as_bytes());
        if let Some(config) = custom {
            digest.update([0]);
            digest.update(serde_json::to_vec(config).map_err(err)?);
        }
        let suffix = URL_SAFE_NO_PAD.encode(digest.finalize());
        let id = format!("mcp.{name}.oauth.{suffix}");
        let secret_id = custom
            .filter(|config| config.has_secret)
            .map(|_| format!("mcp.{name}.oauth-client.{suffix}"));
        let mut vaults = VAULTS.lock().map_err(err)?;
        let vault = vaults.entry(id.clone()).or_default().clone();
        Ok(Self {
            id,
            secret_id,
            resource,
            vault,
        })
    }

    pub(super) fn secret(&self) -> Result<Option<String>> {
        let Some(id) = &self.secret_id else {
            return Ok(None);
        };
        let paths = crate::model_config::Paths::detect();
        let value = crate::model_config::keychain_get(&paths, id).ok_or(MISSING_SECRET)?;
        let secret: String = serde_json::from_str(&value).map_err(|_| MISSING_SECRET)?;
        if secret.is_empty() {
            return Err(MISSING_SECRET.into());
        }
        Ok(Some(secret))
    }

    pub(super) fn store_secret(&self, secret: Option<&str>) -> Result<()> {
        match (&self.secret_id, secret) {
            (Some(id), Some(secret)) if !secret.is_empty() => {
                let paths = crate::model_config::Paths::detect();
                let value = serde_json::to_string(secret).map_err(|_| "OAuth 客户端密钥无效")?;
                crate::model_config::keychain_set_hidden(&paths, id, &value)
                    .map_err(|_| "无法把 OAuth 客户端密钥写入钥匙串".into())
            }
            (None, None) => Ok(()),
            _ => Err(MISSING_SECRET.into()),
        }
    }

    pub(super) fn remove(&self) {
        self.forget();
        if let Some(id) = &self.secret_id {
            crate::model_config::keychain_delete(&crate::model_config::Paths::detect(), id);
        }
    }

    fn persist(&self, credential: &Credential) -> Result<()> {
        let paths = crate::model_config::Paths::detect();
        let secret = serde_json::to_string(credential).map_err(|_| "OAuth 令牌序列化失败")?;
        crate::model_config::keychain_set_hidden(&paths, &self.id, &secret)
            .map_err(|_| "无法把 OAuth 令牌写入钥匙串；不会保存为明文".into())
    }

    pub(super) fn save(&self, credential: Credential) -> Result<()> {
        let mut vault = self.vault.lock().map_err(err)?;
        if credential.resource != self.resource {
            return Err("OAuth 令牌资源不匹配".into());
        }
        self.persist(&credential)?;
        *vault = Stored::Credential(Box::new(Cached {
            credential,
            invalid: false,
        }));
        Ok(())
    }

    pub(super) fn forget(&self) {
        let Ok(mut vault) = self.vault.lock() else {
            return;
        };
        *vault = Stored::Missing;
        crate::model_config::keychain_delete(&crate::model_config::Paths::detect(), &self.id);
    }

    pub(super) fn header(&self) -> Result<Option<String>> {
        let mut vault = self.vault.lock().map_err(err)?;
        if matches!(*vault, Stored::Unloaded) {
            let paths = crate::model_config::Paths::detect();
            let Some(value) = crate::model_config::keychain_get(&paths, &self.id) else {
                *vault = Stored::Missing;
                return Ok(None);
            };
            let credential: Credential =
                serde_json::from_str(&value).map_err(|_| LOGIN_REQUIRED)?;
            if credential.resource != self.resource {
                return Err(LOGIN_REQUIRED.into());
            }
            *vault = Stored::Credential(Box::new(Cached {
                credential,
                invalid: false,
            }));
        }
        let Stored::Credential(entry) = &mut *vault else {
            return Ok(None);
        };
        let time = now();
        let expired = entry
            .credential
            .expires
            .is_some_and(|expires| expires <= time);
        let approaching = entry.credential.refresh_token.is_some()
            && entry
                .credential
                .refresh_at
                .is_some_and(|refresh| refresh <= time);
        if entry.invalid || expired || approaching {
            // Serialize refresh for each account/resource so a rotated refresh token
            // cannot be consumed by two sessions at once.
            let secret = if entry.credential.client.needs_secret() {
                self.secret()?
            } else {
                None
            };
            entry.credential.refresh(secret.as_deref())?;
            entry.invalid = false;
            self.persist(&entry.credential)?;
        }
        Ok(Some(entry.credential.header()))
    }

    pub(super) fn invalidate(&self, observed: &str) {
        if let Ok(mut vault) = self.vault.lock()
            && let Stored::Credential(entry) = &mut *vault
            && entry.credential.header() == observed
        {
            entry.invalid = true;
        }
    }
}

/// A settings change schedules one interactive login for the next managed connection.
/// Coordinate concurrent projects by configuration revision. Only publish a token
/// while the same enabled configuration still exists, before opening the upstream.
pub(super) fn login_after_change(root: &Path, server: &super::Mcp, check: &dyn Fn() -> Result<()>, open: impl FnOnce(&str) -> Result<()>) -> Result<()> {
    let Some(revision) = &server.options.relogin else { return Ok(()) };
    let super::Transport::Http { url } = &server.transport else { return Err("OAuth 客户端需要 HTTP 服务".into()) };
    static IN_PROGRESS: Mutex<std::collections::BTreeSet<String>> = Mutex::new(std::collections::BTreeSet::new());
    if !IN_PROGRESS.lock().map_err(err)?.insert(revision.clone()) { return Err("正在等待浏览器完成 OAuth 登录".into()); }
    let result = (|| {
        if !super::Library::load(root)?.mcp.iter().any(|s| s == server && s.on) { return Err("服务配置已变化".into()); }
        let binding = Binding::new(root, &server.name, url, server.oauth_client.as_ref())?;
        let pending = prepare(url, server.oauth_client.as_ref(), binding.secret()?)?;
        let dynamic = pending.dynamic_registration;
        check()?;
        open(pending.url())?;
        let credential = pending.finish(&AtomicBool::new(false))?;
        check()?;
        super::Library::update(root, |state| {
            let live = state.mcp.iter_mut().find(|s| **s == *server && s.on).ok_or("服务配置已变化")?;
            binding.save(credential)?;
            live.options.relogin = None;
            live.options.dynamic_registration = Some(dynamic);
            Ok(())
        })
    })();
    IN_PROGRESS.lock().map_err(err)?.remove(revision);
    result
}

/// Persist a fresh client before publishing its configuration. Library::update
/// retires the old connection and credentials only after library.json is durable.
pub(super) fn replace_client(
    root: &Path,
    server: &super::Mcp,
    replacement: Option<(&str, &str, Option<&str>)>,
) -> Result<()> {
    let super::Transport::Http { url } = &server.transport else {
        return Err("OAuth 客户端需要 HTTP 服务".into());
    };
    if server.secret_name.is_some() {
        return Err("该服务已使用自定义请求头认证".into());
    }
    let config = replacement
        .map(|(id, redirect, secret)| OAuthClient::new(id, redirect, secret.is_some()))
        .transpose()?;
    let binding = Binding::new(root, &server.name, url, config.as_ref())?;
    let mut staged_secret = false;
    let result = super::Library::update(root, |state| {
        let entry = state
            .mcp
            .iter_mut()
            .find(|item| **item == *server)
            .ok_or("服务配置已变化")?;
        if let Some((_, _, secret)) = replacement {
            binding.store_secret(secret)?;
            staged_secret = secret.is_some();
        }
        entry.options.relogin = Some(approval::token()?);
        entry.oauth_client = config;
        Ok(())
    });
    if staged_secret && result.is_err() {
        binding.remove();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::net::TcpStream;

    type Form = BTreeMap<String, String>;

    struct Fixture {
        origin: String,
        tokens: Arc<Mutex<Vec<Form>>>,
        stop: Arc<AtomicBool>,
        worker: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(worker) = self.worker.take() {
                worker.join().unwrap();
            }
        }
    }

    impl Fixture {
        fn new() -> Self {
            Self::server(true, None)
        }

        fn server(dcr: bool, methods: Option<Vec<&'static str>>) -> Self {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let stop = Arc::new(AtomicBool::new(false));
            let tokens = Arc::new(Mutex::new(Vec::new()));
            let end = stop.clone();
            let exchanges = tokens.clone();
            let address = origin.clone();
            let worker = std::thread::spawn(move || {
                while !end.load(Ordering::Acquire) {
                    let Ok((mut conn, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    };
                    conn.set_nonblocking(false).unwrap();
                    conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    let mut reader = BufReader::new(&mut conn);
                    let mut first = String::new();
                    reader.read_line(&mut first).unwrap();
                    let path = first.split_whitespace().nth(1).unwrap();
                    let mut length = 0;
                    let mut authorized = false;
                    let mut authorization = None;
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).unwrap();
                        if header.trim().is_empty() {
                            break;
                        }
                        if let Some((name, value)) = header.split_once(':') {
                            if name.eq_ignore_ascii_case("content-length") {
                                length = value.trim().parse().unwrap();
                            }
                            if name.eq_ignore_ascii_case("authorization") {
                                authorization = Some(value.trim().to_owned());
                                authorized = matches!(
                                    value.trim(),
                                    "Bearer first-access" | "Bearer second-access"
                                );
                            }
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let mut headers = String::new();
                    let (status, payload) = match path {
                        "/mcp" if !authorized => {
                            headers = format!(
                                "WWW-Authenticate: Basic realm=\"fixture\", Bearer resource_metadata=\"{address}/resource\", scope=\"sample:read\"\r\n"
                            );
                            ("401 Unauthorized", json!({}))
                        }
                        "/mcp" => {
                            let frame: Value = serde_json::from_slice(&body).unwrap();
                            let result = match frame["method"].as_str().unwrap() {
                                "initialize" => {
                                    json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}}})
                                }
                                "tools/list" => {
                                    json!({"tools":[{"name":"read","annotations":{"readOnlyHint":true}}]})
                                }
                                "notifications/initialized" => json!({}),
                                other => panic!("unexpected method: {other}"),
                            };
                            (
                                "200 OK",
                                json!({"jsonrpc":"2.0","id":frame["id"],"result":result}),
                            )
                        }
                        "/resource" => (
                            "200 OK",
                            json!({"resource":format!("{address}/mcp"),
                            "authorization_servers":[format!("{address}/tenant")],"scopes_supported":["unused"]}),
                        ),
                        "/.well-known/oauth-authorization-server/tenant" => {
                            let mut metadata = json!({
                                "issuer":format!("{address}/tenant"),"authorization_endpoint":format!("{address}/authorize"),
                                "token_endpoint":format!("{address}/token"),
                                "code_challenge_methods_supported":["S256"]
                            });
                            if dcr {
                                metadata["registration_endpoint"] =
                                    json!(format!("{address}/register"));
                            }
                            if let Some(methods) = &methods {
                                metadata["token_endpoint_auth_methods_supported"] = json!(methods);
                            }
                            ("200 OK", metadata)
                        }
                        "/register" => {
                            assert!(dcr);
                            let body: Value = serde_json::from_slice(&body).unwrap();
                            assert_eq!(body["token_endpoint_auth_method"], "none");
                            assert!(
                                body["redirect_uris"][0]
                                    .as_str()
                                    .unwrap()
                                    .starts_with("http://127.0.0.1:")
                            );
                            (
                                "201 Created",
                                json!({"client_id":"fixture","token_endpoint_auth_method":"none"}),
                            )
                        }
                        "/token" => {
                            let mut form = Url::parse(&format!(
                                "https://fixture.example/?{}",
                                String::from_utf8(body).unwrap()
                            ))
                            .unwrap()
                            .query_pairs()
                            .into_owned()
                            .collect::<Form>();
                            assert_eq!(form["resource"], format!("{address}/mcp"));
                            if let Some(value) = authorization {
                                form.insert("@Authorization".into(), value);
                            }
                            let tokens = match form["grant_type"].as_str() {
                                "authorization_code" => {
                                    json!({"access_token":"first-access","refresh_token":"first-refresh",
                                    "token_type":"Bearer","expires_in":3600})
                                }
                                "refresh_token" => {
                                    json!({"access_token":"second-access","refresh_token":"second-refresh",
                                    "token_type":"bearer","expires_in":3600})
                                }
                                _ => panic!("unexpected OAuth grant"),
                            };
                            exchanges.lock().unwrap().push(form);
                            ("200 OK", tokens)
                        }
                        _ => ("404 Not Found", json!({})),
                    };
                    let payload = payload.to_string();
                    write!(conn, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\n\r\n{payload}", payload.len()).unwrap();
                }
            });
            Self {
                origin,
                tokens,
                stop,
                worker: Some(worker),
            }
        }
    }

    fn browser_callback(url: &Url, state: &str, code: &str) -> u16 {
        let mut conn = TcpStream::connect(url.socket_addrs(|| None).unwrap().as_slice()).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut target = url.clone();
        target.query_pairs_mut().append_pair("state", state).append_pair("code", code);
        write!(conn, "GET {}?{} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n", target.path(), target.query().unwrap()).unwrap();
        let mut response = String::new();
        BufReader::new(conn).read_line(&mut response).unwrap();
        response.split_whitespace().nth(1).unwrap().parse().unwrap()
    }

    #[test]
    fn oauth_discovers_registers_checks_state_exchanges_pkce_and_rotates_token() {
        use super::super::{Transport, bridge};
        let fixture = Fixture::new();
        let resource = format!("{}/mcp", fixture.origin);
        let root = tempfile::tempdir().unwrap();
        let transport = Transport::Http {
            url: resource.clone(),
        };
        assert_eq!(
            bridge::probe(&transport, root.path(), None).unwrap_err(),
            LOGIN_REQUIRED
        );
        let pending = prepare(&resource, None, None).unwrap();
        let browser = Url::parse(pending.url()).unwrap();
        assert_eq!(browser.path(), "/authorize");
        let query: Form = browser.query_pairs().into_owned().collect();
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(query["resource"], resource);
        assert_eq!(query["scope"], "sample:read");
        assert!(!browser.as_str().contains("code_verifier"));
        let redirect = Url::parse(&query["redirect_uri"]).unwrap();
        let worker = std::thread::spawn(move || pending.finish(&AtomicBool::new(false)));
        assert_eq!(
            browser_callback(&redirect, "invalid-state", "fake-code"),
            400
        );
        assert!(fixture.tokens.lock().unwrap().is_empty());
        assert_eq!(
            browser_callback(&redirect, &query["state"], "real-code"),
            200
        );
        let mut credential = worker.join().unwrap().unwrap();
        {
            let tokens = fixture.tokens.lock().unwrap();
            assert_eq!(tokens.len(), 1);
            assert_eq!(tokens[0]["code"], "real-code");
            assert_eq!(tokens[0]["redirect_uri"], query["redirect_uri"]);
            assert_eq!(
                URL_SAFE_NO_PAD.encode(Sha256::digest(tokens[0]["code_verifier"].as_bytes())),
                query["code_challenge"]
            );
        }
        let tools = bridge::probe(&transport, root.path(), Some(("Authorization", &credential.header()))).unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "read");
        assert!(tools[0].read_only);
        credential.refresh(None).unwrap();
        assert_eq!(credential.header(), "Bearer second-access");
        let tokens = fixture.tokens.lock().unwrap();
        assert_eq!(tokens[1]["refresh_token"], "first-refresh");
        assert_eq!(credential.refresh_token.as_deref(), Some("second-refresh"));
        assert!(!tokens[1].contains_key("code"));
    }

    #[test]
    fn custom_clients_use_registered_callback_and_same_authentication_on_refresh() {
        use base64::engine::general_purpose::STANDARD;
        let key = "a:b +&";
        let client_id = "custom:app";
        for (methods, secret, basic) in [
            (Some(vec!["none"]), None, false),
            (None, Some(key), true),
            (
                Some(vec!["client_secret_post", "client_secret_basic"]),
                Some(key),
                true,
            ),
            (Some(vec!["client_secret_post"]), Some(key), false),
        ] {
            let fixture = Fixture::server(false, methods);
            let resource = format!("{}/mcp", fixture.origin);
            assert_eq!(prepare(&resource, None, None).err().unwrap(), NEEDS_CLIENT);
            let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let config = OAuthClient::new(client_id, &format!("http://localhost:{port}/integrations/sign-in?app=desktop"), secret.is_some()).unwrap();
            let pending = prepare(&resource, Some(&config), secret.map(str::to_owned)).unwrap();
            let params: Form = pending.browser.query_pairs().into_owned().collect();
            assert_eq!(params["client_id"], client_id);
            assert!(!params.contains_key("client_secret"));
            assert_eq!(
                params["redirect_uri"],
                format!("http://localhost:{port}/integrations/sign-in?app=desktop")
            );
            let redirect = Url::parse(&params["redirect_uri"]).unwrap();
            let work = std::thread::spawn(move || pending.finish(&AtomicBool::new(false)));
            let mut wrong = redirect.clone();
            wrong.set_path("/oauth/callback");
            assert_eq!(browser_callback(&wrong, &params["state"], "login"), 400);
            wrong = redirect.clone();
            wrong.set_query(None);
            assert_eq!(browser_callback(&wrong, &params["state"], "login"), 400);
            assert_eq!(browser_callback(&redirect, &params["state"], "login"), 200);
            let mut credential = work.join().unwrap().unwrap();
            if secret.is_some() {
                assert_eq!(credential.refresh(None).unwrap_err(), MISSING_SECRET);
            }
            credential.refresh(secret).unwrap();
            assert_eq!(credential.refresh_token.as_deref(), Some("second-refresh"));
            let requests = fixture.tokens.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[0]["redirect_uri"], params["redirect_uri"]);
            for form in requests.iter() {
                if basic {
                    let header = format!("Basic {}", STANDARD.encode("custom%3Aapp:a%3Ab+%2B%26"));
                    assert_eq!(form.get("@Authorization"), Some(&header));
                    assert!(!form.contains_key("client_id"));
                    assert!(!form.contains_key("client_secret"));
                } else {
                    assert!(!form.contains_key("@Authorization"));
                    assert_eq!(form["client_id"], client_id);
                    assert_eq!(form.get("client_secret").map(String::as_str), secret);
                }
            }
        }
    }

    #[test]
    fn custom_redirect_keeps_original_spelling_and_legacy_keychain_binding() {
        let legacy = r#"{"client_id":"client","redirect_port":42345,"has_secret":true,"revision":"rev1"}"#;
        let config: OAuthClient = serde_json::from_str(legacy).unwrap();
        assert_eq!(serde_json::to_string(&config).unwrap(), legacy);
        assert_eq!(config.redirect(), "http://127.0.0.1:42345/oauth/callback");
        for raw in ["http://[::1]:42345/done", "http://localhost:80/return?app=desktop", "http://127.0.0.1"] {
            let config = OAuthClient::new("client", raw, false).unwrap();
            let saved = serde_json::to_string(&config).unwrap();
            assert_eq!(serde_json::from_str::<OAuthClient>(&saved).unwrap().redirect(), raw);
        }
        for raw in ["", "http://localhost:0/", "http://localhost:65536", "https://localhost/cb", "http://host.example/cb", "http://user@localhost/cb", "http://localhost/#fragment", "http://localhost/?state=a", "http://localhost/?x=1&x=2"] {
            assert!(callback_url(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn custom_ipv6_callback_exchanges_exact_registered_uri() {
        let fixture = Fixture::server(false, None);
        let port = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
        let raw = format!("http://[::1]:{port}/app/return?lang=zh");
        let config = OAuthClient::new("client", &raw, false).unwrap();
        let pending = prepare(&format!("{}/mcp", fixture.origin), Some(&config), None).unwrap();
        let params: Form = pending.browser.query_pairs().into_owned().collect();
        assert_eq!(params["redirect_uri"], raw);
        let work = std::thread::spawn(move || pending.finish(&AtomicBool::new(false)));
        assert_eq!(browser_callback(&Url::parse(&raw).unwrap(), &params["state"], "login"), 200);
        work.join().unwrap().unwrap();
        assert_eq!(fixture.tokens.lock().unwrap()[0]["redirect_uri"], raw);
    }

    #[test]
    fn custom_client_reports_occupied_port_missing_secret_and_unsupported_auth() {
        let fixture = Fixture::server(false, Some(vec!["private_key_jwt"]));
        let resource = format!("{}/mcp", fixture.origin);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let config = OAuthClient::new("fixture", &default_redirect(port), true).unwrap();
        assert!(
            prepare(&resource, Some(&config), Some("key".into()))
                .err()
                .unwrap()
                .contains(&format!("端口 {port} 被占用"))
        );
        drop(listener);
        assert_eq!(
            prepare(&resource, Some(&config), None).err().unwrap(),
            MISSING_SECRET
        );
        assert!(
            prepare(&resource, Some(&config), Some("key".into()))
                .err()
                .unwrap()
                .contains("认证方式暂不支持")
        );
        assert!(fixture.tokens.lock().unwrap().is_empty());
    }

    #[test]
    fn saved_legacy_credential_refreshes_as_a_registered_client() {
        let fixture = Fixture::new();
        let mut credential: Credential = serde_json::from_value(json!({
            "resource":format!("{}/mcp", fixture.origin), "issuer":fixture.origin,
            "token_endpoint":format!("{}/token", fixture.origin), "client_id":"legacy",
            "refresh_token":"old-refresh", "access_token":"old-access", "expires":0
        }))
        .unwrap();
        credential.refresh(None).unwrap();
        assert_eq!(credential.header(), "Bearer second-access");
        let requests = fixture.tokens.lock().unwrap();
        assert_eq!(requests[0]["client_id"], "legacy");
        assert!(!requests[0].contains_key("client_secret"));
        assert!(!requests[0].contains_key("@Authorization"));
    }

    #[test]
    fn replacing_a_client_retires_the_old_token_and_rejects_a_stale_edit() {
        use super::super::{Library, Transport};
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let url = "https://fixture.example/mcp";
        Library::update(root, |state| {
            state.add_mcp("sample", Transport::parse(url)?)
        })
        .unwrap();
        let server = || Library::load(root).unwrap().mcp.remove(0);
        let original = server();
        assert!(original.oauth_client.is_none());
        let binding = Binding::new(root, "sample", url, None).unwrap();
        let credential: Credential = serde_json::from_value(json!({
            "resource":url,"issuer":"https://fixture.example", "token_endpoint":"https://fixture.example/token",
            "client_id":"registered","access_token":"old","expires":null
        })).unwrap();
        *binding.vault.lock().unwrap() = Stored::Credential(Box::new(Cached {
            credential,
            invalid: false,
        }));
        assert_eq!(binding.header().unwrap().as_deref(), Some("Bearer old"));
        replace_client(root, &original, Some(("new", &default_redirect(42001), None))).unwrap();
        let changed = server();
        assert_eq!(changed.oauth_client.as_ref().unwrap().client_id, "new");
        assert!(binding.header().unwrap().is_none());
        assert!(replace_client(root, &original, None).is_err());
        replace_client(root, &changed, None).unwrap();
        assert!(server().oauth_client.is_none());
        assert!(binding.header().unwrap().is_none());
    }

    #[test]
    fn oauth_cancellation_does_not_exchange_and_production_refuses_unsafe_urls() {
        let fixture = Fixture::new();
        let flow = prepare(&format!("{}/mcp", fixture.origin), None, None).unwrap();
        assert!(flow.finish(&AtomicBool::new(true)).is_err());
        assert!(fixture.tokens.lock().unwrap().is_empty());
        for url in [
            "http://login.example.com/token",
            "http://127.0.0.1:8080/token",
            "https://user:secret@login.example.com/token",
            "https://192.168.0.1/token",
            "https://login.example.com/token#fragment",
            "file:///tmp/token",
        ] {
            assert!(endpoint(url, false).is_err(), "accepted {url}");
        }
        assert!(endpoint("https://login.example.com/tenant", false).is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "uses isolated temporary entries in the macOS Keychain"]
    fn custom_client_keychain_reopen_refresh_and_remove() {
        use super::super::{Library, Transport};
        let fixture = Fixture::server(false, Some(vec!["client_secret_post"]));
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let url = format!("{}/mcp", fixture.origin);
        Library::update(root, |state| {
            state.add_mcp("fixture", Transport::parse(&url)?)
        })
        .unwrap();
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let original = Library::load(root).unwrap().mcp.remove(0);
        let secret = " keychain:local-only &+ ";
        replace_client(root, &original, Some(("local-client", &format!("http://localhost:{port}/return"), Some(secret)))).unwrap();
        let saved = Library::load(root).unwrap().mcp.remove(0);
        let binding = Binding::new(root, "fixture", &url, saved.oauth_client.as_ref()).unwrap();
        struct Cleanup(Binding);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                self.0.remove();
            }
        }
        let _cleanup = Cleanup(binding.clone());
        login_after_change(root, &saved, &|| Ok(()), |url| {
            let params: Form = Url::parse(url).unwrap().query_pairs().into_owned().collect();
            let redirect = Url::parse(&params["redirect_uri"]).unwrap();
            std::thread::spawn(move || assert_eq!(browser_callback(&redirect, &params["state"], "code"), 200));
            Ok(())
        }).unwrap();
        assert!(Library::load(root).unwrap().mcp[0].options.relogin.is_none());
        *binding.vault.lock().unwrap() = Stored::Unloaded;
        assert_eq!(
            binding.header().unwrap().as_deref(),
            Some("Bearer first-access")
        );
        binding.invalidate("Bearer first-access");
        assert_eq!(
            binding.header().unwrap().as_deref(),
            Some("Bearer second-access")
        );
        assert_eq!(fixture.tokens.lock().unwrap()[1]["client_secret"], secret);
        let library = std::fs::read_to_string(root.join("library.json")).unwrap();
        assert!(!library.contains(secret) && !library.contains("second-access"));
        Library::update(root, |state| {
            state.mcp.clear();
            Ok(())
        })
        .unwrap();
        *binding.vault.lock().unwrap() = Stored::Unloaded;
        assert!(binding.header().unwrap().is_none());
        assert_eq!(binding.secret().unwrap_err(), MISSING_SECRET);
    }
}
