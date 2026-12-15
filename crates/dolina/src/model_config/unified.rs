use super::*;
use crate::agents::AgentKind;
use agent_core::{InjectedModelDef, InjectedProvider, ModelInfo, ModelInjection, WireApi};
use std::collections::{BTreeMap, BTreeSet};

pub type Route = (String, String);

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct UnifiedConfig {
    pub providers: Vec<Provider>,
    pub default_model: Option<Route>,
    pub follow_magpie: bool,
    pub hide_native: bool,
    pub hidden: BTreeSet<Route>,
    pub last: BTreeMap<String, Route>,
    pub selected: Option<String>,
    #[serde(skip)]
    pub offline: BTreeSet<String>,
    #[serde(skip)]
    pub errors: Vec<String>,
}

impl Paths {
    /// Account names only. Never copy the native token into our catalog.
    pub fn native_accounts(&self, agent: AgentKind) -> BTreeSet<String> {
        let path = match agent {
            AgentKind::Pi => self.pi_auth(),
            AgentKind::OpenCode => self.opencode_auth(),
            AgentKind::Codex => self.codex_auth(),
            _ => return Default::default(),
        };
        let Some(v) = read_json(&path).ok().flatten() else {
            return Default::default();
        };
        if agent == AgentKind::Codex {
            return (v["tokens"].is_object() && v["auth_mode"] != "apikey")
                .then(|| "codex".to_owned())
                .into_iter()
                .collect();
        }
        v.as_object()
            .into_iter()
            .flatten()
            .filter(|(_, a)| a["type"] == "oauth")
            .map(|(id, _)| id.clone())
            .collect()
    }
    pub fn directory(&self) -> PathBuf {
        if Some(&self.home) == dirs::home_dir().as_ref() {
            agent_core::data_dir()
        } else {
            self.home.join(".dolina")
        }
    }
    pub fn gateway(&self) -> PathBuf {
        if std::env::var_os("DOLINA_DATA_DIR").is_some() {
            self.directory()
        } else {
            self.home.join(".dolina")
        }
        .join("magpie.json")
    }
}

pub fn valid_url(s: &str) -> bool {
    !s.chars().any(|c| c.is_control() || c.is_whitespace())
        && reqwest::Url::parse(s).is_ok_and(|u| {
            matches!(u.scheme(), "https" | "http")
                && u.host().is_some()
                && u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none()
        })
}

#[derive(Deserialize)]
struct Gateway {
    url: String,
    v1: String,
    key: String,
    selected: Option<String>,
    models: Vec<ProviderModel>,
}

fn gateway(paths: &Paths) -> Option<Gateway> {
    let mut g: Gateway = serde_json::from_value(read_json(&paths.gateway()).ok()??).ok()?;
    let root = g.url.trim_end_matches('/');
    if g.key.trim().is_empty()
        || !valid_url(root)
        || g.v1.trim_end_matches('/') != format!("{root}/v1")
        || !matches!(
            reqwest::Url::parse(root).ok()?.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]")
        )
    {
        return None;
    }
    let mut ids = BTreeSet::new();
    g.models.retain(|m| !m.id.trim().is_empty() && ids.insert(m.id.clone()));
    g.selected = g.selected.filter(|id| ids.contains(id));
    for m in &mut g.models {
        if let Some(cost) = m.pricing.as_ref().and_then(agent_core::TokenPricing::per_million) {
            m.price = Some((cost.input, cost.output));
        }
    }
    Some(g)
}

fn load(paths: &Paths) -> Result<UnifiedConfig, String> {
    let path = paths.directory().join("models.json");
    match read_json(&path).map_err(|e| e.to_string())? {
        None => Ok(Default::default()),
        Some(v) => serde_json::from_value(v).map_err(|e| format!("模型目录损坏，未覆盖原文件：{e}")),
    }
}

// All writers re-read under this lock, including background gateway synchronization.
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub fn change(
    paths: &Paths,
    edit: impl FnOnce(&mut UnifiedConfig) -> Result<(), String>,
) -> Result<UnifiedConfig, String> {
    let _guard = LOCK.lock().map_err(|_| "模型目录不可用")?;
    let mut c = load(paths)?;
    let before = serde_json::to_value(&c).map_err(|e| e.to_string())?;
    edit(&mut c)?;
    let after = serde_json::to_value(&c).map_err(|e| e.to_string())?;
    if before != after {
        write_json(&paths.directory().join("models.json"), &after).map_err(|e| e.to_string())?;
    }
    Ok(c)
}

pub fn read(paths: &Paths) -> UnifiedConfig {
    let mut connected = false;
    let mut c = change(paths, |c| {
        // Read the snapshot under the same lock as the cache write. A delayed
        // background read must never overwrite a more recent selection.
        if let Some(g) = gateway(paths) {
            connected = true;
            let first = c.provider("magpie").is_none();
            c.providers.retain(|p| !p.managed);
            c.providers.insert(
                0,
                Provider {
                    id: "magpie".into(),
                    name: "Magpie".into(),
                    base_url: g.v1,
                    api: Api::Completions,
                    managed: true,
                    key: KeyState::None,
                    key_hint: None,
                    models: g.models,
                },
            );
            c.selected = g.selected;
            // Forget removed routes, but keep following even if Magpie briefly
            // has no current model during a catalog refresh.
            if c.follow_magpie {
                c.default_model = None;
            }
            c.prune();
            if first && c.default_model.is_none() {
                c.follow_magpie = true;
            }
            if c.follow_magpie {
                c.default_model = c.selected.clone().map(|id| ("pg-magpie".into(), id));
                if let Some(r) = &c.default_model {
                    c.hidden.remove(r);
                }
            }
        }
        Ok(())
    })
    .unwrap_or_else(|e| UnifiedConfig {
        errors: vec![e],
        ..Default::default()
    });
    if c.provider("magpie").is_some() && !connected {
        c.offline.insert("magpie".into());
    }
    c
}

pub fn secret(paths: &Paths, p: &Provider) -> Result<Option<String>, String> {
    if p.managed {
        return gateway(paths)
            .filter(|g| g.v1 == p.base_url)
            .map(|g| Some(g.key))
            .ok_or("Magpie 离线".into());
    }
    match &p.key {
        KeyState::Pending => Err("需填写密钥".into()),
        KeyState::None => Ok(None),
        KeyState::Keychain(id) => keychain_get(paths, id)
            .map(Some)
            .ok_or("无法从系统凭据库读取密钥".into()),
    }
}

pub fn current_key(paths: &Paths, id: &str) -> Option<String> {
    secret(paths, read(paths).provider(id)?).ok().flatten()
}

impl Provider {
    pub fn pending(&self) -> bool {
        self.key == KeyState::Pending
    }
    pub fn accepts(&self, a: AgentKind) -> bool {
        matches!(a, AgentKind::Pi | AgentKind::Codex | AgentKind::Claude | AgentKind::OpenCode | AgentKind::Gemini)
    }
    pub fn info(&self, m: &ProviderModel) -> ModelInfo {
        ModelInfo {
            provider: format!("pg-{}", self.id),
            id: m.id.clone(),
            name: m.name.clone(),
            context_window: m.context_window,
            reasoning: m.reasoning,
            supported_efforts: m.efforts.clone(),
            cost: m.pricing.as_ref().and_then(agent_core::TokenPricing::per_million).unwrap_or_default(),
            input_modalities: if m.image {
                vec!["text".into(), "image".into()]
            } else {
                vec!["text".into()]
            },
            ..Default::default()
        }
    }
}

impl UnifiedConfig {
    pub fn provider(&self, id: &str) -> Option<&Provider> {
        self.providers.iter().find(|p| p.id == id)
    }
    pub fn why(&self, a: AgentKind, m: &ModelInfo) -> Option<&'static str> {
        if let Some(native) = m.provider.strip_prefix("native:") {
            return (native.split(':').next() != Some(a.descriptor().id)).then_some("仅限原生账号所属智能体");
        }
        let id = m.provider.strip_prefix("pg-")?;
        let Some(p) = self.provider(id) else {
            return Some("供应商已移除");
        };
        if p.pending() {
            return Some("需填写密钥");
        }
        if self.offline.contains(id) {
            return Some(if p.managed { "Magpie 离线" } else { "连接失败" });
        }
        if !p.models.iter().any(|x| x.id == m.id) {
            return Some("模型已移除");
        }
        if p.accepts(a) {
            return None;
        }
        Some("此插件智能体不支持统一模型")
    }
    pub fn inject(&self, paths: &Paths, a: AgentKind, m: &ModelInfo) -> Result<ModelInjection, String> {
        if let Some(reason) = self.why(a, m) {
            return Err(reason.into());
        }
        let mut providers = vec![];
        for p in &self.providers {
            let id = format!("pg-{}", p.id);
            let active = id == m.provider;
            if !active
                && (!matches!(a, AgentKind::Pi | AgentKind::OpenCode)
                    || !p.accepts(a)
                    || p.pending()
                    || self.offline.contains(&p.id))
            {
                continue;
            }
            let api_key = match secret(paths, p) {
                Ok(k) => k,
                Err(_) if !active => continue,
                Err(e) => return Err(e),
            };
            let api = match p.api {
                Api::Completions => WireApi::OpenaiCompletions,
                Api::Responses => WireApi::OpenaiResponses,
                Api::Google => WireApi::GoogleGenerativeAi,
                Api::Anthropic => WireApi::AnthropicMessages,
            };
            let base = p.base_url.trim_end_matches('/');
            let google = (p.api == Api::Google && !base.ends_with("/v1beta") && !base.ends_with("/v1"))
                .then(|| format!("{base}/v1beta"));
            let base = google.as_deref().unwrap_or(base);
            let root = if a == AgentKind::Gemini && (p.managed || p.api == Api::Google) {
                // The Gemini SDK appends its own API version to the gateway root.
                base.strip_suffix("/v1beta").or_else(|| base.strip_suffix("/v1")).unwrap_or(base)
            } else if p.managed || p.api == Api::Anthropic {
                base.trim_end_matches("/v1")
            } else {
                base
            };
            providers.push(InjectedProvider {
                id,
                name: p.name.clone(),
                managed: p.managed,
                api,
                api_key,
                base_url: root.into(),
                v1_url: if p.api == Api::Anthropic {
                    format!("{root}/v1")
                } else {
                    base.into()
                },
                models: p
                    .models
                    .iter()
                    .map(|x| InjectedModelDef {
                        id: x.id.clone(),
                        name: x.name.clone(),
                        image: x.image,
                        reasoning: x.reasoning,
                        pricing: x.pricing.clone(),
                        context_window: x.context_window,
                        max_tokens: x.max_tokens,
                    })
                    .collect(),
            });
        }
        let injection = ModelInjection {
            provider_id: m.provider.clone(),
            model_id: m.id.clone(),
            providers,
        };
        injection.active_provider().ok_or("没有可用供应商")?;
        Ok(injection)
    }
    fn prune(&mut self) {
        let exists = |r: &Route| {
            r.0.strip_prefix("pg-").is_none_or(|id| {
                self.providers
                    .iter()
                    .any(|p| p.id == id && p.models.iter().any(|m| m.id == r.1))
            })
        };
        self.hidden.retain(exists);
        self.last.retain(|_, r| exists(r));
        if self.default_model.as_ref().is_some_and(|r| !exists(r)) {
            self.default_model = None;
            self.follow_magpie = false;
        }
    }
}

pub fn save_provider(paths: &Paths, s: &ProviderSpec, editing: bool) -> Result<(), String> {
    if !valid_url(&s.base_url) || s.id == "magpie" || s.id != slug(&s.id) || s.models.is_empty() {
        return Err("请检查地址、供应商和模型".into());
    }
    let mut old = None;
    let mut added = None;
    let result = change(paths, |c| {
        let existing = c.provider(&s.id);
        if existing.is_some() != editing {
            return Err("供应商已变更，请刷新".into());
        }
        let mut key = existing.map_or(KeyState::None, |p| p.key.clone());
        let mut key_hint = existing.and_then(|p| p.key_hint.clone());
        if let Some(value) = s.key.as_deref().filter(|v| !v.trim().is_empty()) {
            let id = format!("model.{}.{}", s.id, uuid::Uuid::new_v4());
            keychain_set(paths, &id, value)?;
            added = Some(id.clone());
            old = Some(key);
            key = KeyState::Keychain(id);
            key_hint = Some(mask(value));
        } else if key == KeyState::Pending
            || (key != KeyState::None && existing.is_some_and(|p| p.base_url != s.base_url))
        {
            return Err("请重新填写 API Key".into());
        }
        let p = Provider {
            id: s.id.clone(),
            name: s.name.clone(),
            base_url: s.base_url.clone(),
            api: s.api,
            managed: false,
            key,
            key_hint,
            models: s.models.clone(),
        };
        if !editing && c.default_model.is_none() {
            c.default_model = Some((format!("pg-{}", p.id), p.models[0].id.clone()));
            c.follow_magpie = false;
        }
        if let Some(slot) = c.providers.iter_mut().find(|x| x.id == s.id) {
            *slot = p
        } else {
            c.providers.push(p)
        }
        c.prune();
        Ok(())
    });
    if result.is_err() {
        if let Some(id) = added {
            keychain_delete(paths, &id)
        }
    } else if let Some(KeyState::Keychain(id)) = old {
        keychain_delete(paths, &id)
    }
    result.map(drop)
}

pub fn save_model(paths: &Paths, id: &str, previous: Option<&str>, m: &ProviderModel) -> Result<(), String> {
    change(paths, |c| {
        let p = c
            .providers
            .iter_mut()
            .find(|p| p.id == id && !p.managed)
            .ok_or("不能编辑该供应商")?;
        if m.id.is_empty() || p.models.iter().any(|x| x.id == m.id && previous != Some(&x.id)) {
            return Err("模型 ID 无效或重复".into());
        }
        if let Some(old) = previous {
            *p.models.iter_mut().find(|x| x.id == old).ok_or("模型已移除")? = m.clone();
            let r = (format!("pg-{id}"), old.to_string());
            if c.default_model.as_ref() == Some(&r) {
                c.default_model = Some((r.0.clone(), m.id.clone()))
            }
            if c.hidden.remove(&r) {
                c.hidden.insert((r.0.clone(), m.id.clone()));
            }
            for v in c.last.values_mut() {
                if *v == r {
                    v.1 = m.id.clone()
                }
            }
        } else {
            p.models.push(m.clone())
        }
        Ok(())
    })
    .map(drop)
}

pub fn remove(paths: &Paths, id: &str, model: Option<&str>) -> Result<(), String> {
    let mut key = None;
    change(paths, |c| {
        let i = c
            .providers
            .iter()
            .position(|p| p.id == id && !p.managed)
            .ok_or("不能删除该供应商")?;
        if let Some(m) = model {
            c.providers[i].models.retain(|x| x.id != m)
        } else {
            key = Some(c.providers.remove(i).key)
        }
        c.prune();
        Ok(())
    })?;
    if let Some(KeyState::Keychain(k)) = key {
        keychain_delete(paths, &k)
    }
    Ok(())
}

pub fn candidates(paths: &Paths) -> Vec<(&'static str, Provider)> {
    let mut out = vec![];
    let mut add = |source, id: &str, name: &str, url: &str, api, models| {
        if valid_url(url) && id != "magpie" {
            out.push((
                source,
                Provider {
                    id: slug(id),
                    name: name.into(),
                    base_url: url.into(),
                    api,
                    models,
                    managed: false,
                    key: KeyState::Pending,
                    key_hint: None,
                },
            ));
        }
    };
    if let Ok(Some(v)) = read_json(&paths.pi_models()) {
        for (id, p) in v["providers"].as_object().into_iter().flatten() {
            if let (Some(url), Some(api)) = (p["baseUrl"].as_str(), p["api"].as_str().and_then(Api::from_id)) {
                add(
                    "Pi",
                    id,
                    p["name"].as_str().unwrap_or(id),
                    url,
                    api,
                    p["models"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(ProviderModel::from_pi)
                        .collect(),
                );
            }
        }
    }
    if let Ok(Some(doc)) = read_toml(&paths.codex_config()) {
        let text = |k: &str| doc.get(k).and_then(|x| x.as_str());
        let selected = |id: &str| {
            text("model")
                .filter(|_| text("model_provider").unwrap_or("openai") == id)
                .map(|id| ProviderModel {
                    id: id.into(),
                    name: id.into(),
                    ..Default::default()
                })
                .into_iter()
                .collect()
        };
        if let Some(url) = text("openai_base_url") {
            add("Codex", "openai", "OpenAI", url, Api::Responses, selected("openai"))
        }
        for (id, p) in doc
            .get("model_providers")
            .and_then(|v| v.as_table_like())
            .into_iter()
            .flat_map(|v| v.iter())
        {
            if let Some(url) = p.get("base_url").and_then(|x| x.as_str()) {
                add(
                    "Codex",
                    id,
                    p.get("name").and_then(|x| x.as_str()).unwrap_or(id),
                    url,
                    Api::Responses,
                    selected(id),
                );
            }
        }
    }
    if let Ok(Some(v)) = read_json(&paths.opencode_config()) {
        for (id, p) in v["provider"].as_object().into_iter().flatten() {
            let Some(url) = p["options"]["baseURL"].as_str() else {
                continue;
            };
            let api = match p["npm"].as_str() {
                Some("@ai-sdk/anthropic") => Api::Anthropic,
                Some("@ai-sdk/openai") => Api::Responses,
                Some("@ai-sdk/google") => Api::Google,
                Some("@ai-sdk/openai-compatible") | None => Api::Completions,
                _ => continue,
            };
            let models = p["models"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(id, m)| ProviderModel {
                    id: id.clone(),
                    name: m["name"].as_str().unwrap_or(id).into(),
                    context_window: m["limit"]["context"].as_u64().unwrap_or_default(),
                    max_tokens: m["limit"]["output"].as_u64().unwrap_or_default(),
                    ..Default::default()
                })
                .collect();
            add("OpenCode", id, p["name"].as_str().unwrap_or(id), url, api, models);
        }
    }
    out
}

pub fn install_bundle(paths: &Paths) -> Result<PathBuf, String> {
    let root = paths
        .gateway()
        .parent()
        .ok_or("找不到插件路径")?
        .join("magpie-agent-dolina");
    for (name, body) in [
        (
            "README.zh-CN.md",
            include_bytes!("../../../../plugins/magpie-dolina/README.zh-CN.md").as_slice(),
        ),
        (
            "README.md",
            include_bytes!("../../../../plugins/magpie-dolina/README.md").as_slice(),
        ),
        (
            "package.json",
            include_bytes!("../../../../plugins/magpie-dolina/package.json").as_slice(),
        ),
        (
            "agent.js",
            include_bytes!("../../../../plugins/magpie-dolina/agent.js").as_slice(),
        ),
    ] {
        let file = root.join(name);
        if std::fs::read(&file).ok().as_deref() != Some(body) {
            write_atomic(&file, body).map_err(|e| e.to_string())?;
        }
    }
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (tempfile::TempDir, Paths) {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().to_owned();
        let paths = Paths {
            pi: home.join("pi"),
            codex: home.join("codex"),
            opencode: home.join("data"),
            opencode_config: home.join("opencode"),
            home,
            keychain: false,
        };
        (root, paths)
    }
    fn write(path: PathBuf, data: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }
    fn link(paths: &Paths, selected: &str) {
        write(paths.gateway(),&json!({"url":"http://127.0.0.1:4321","v1":"http://127.0.0.1:4321/v1","key":"isolated-token","selected":selected,
        "models":[{"id":"a/b","name":"B","context_window":200000},{"id":"a/c","name":"C"}]}).to_string());
    }
    #[test]
    fn first_launch_prepares_a_complete_magpie_plugin_without_touching_the_connection() {
        let (_tmp, paths) = fixture();
        let gateway = paths.gateway();
        assert!(!gateway.parent().unwrap().exists());
        let root = install_bundle(&paths).unwrap();
        assert_eq!(root.parent(), gateway.parent());
        assert!(!gateway.exists());
        let manifest = read_json(&root.join("package.json")).unwrap().unwrap();
        assert!(root.join(manifest["magpie"]["agent"].as_str().unwrap()).is_file());
        assert!(root.join("README.zh-CN.md").is_file());
        assert!(manifest["magpie"]["icon"].as_str().unwrap().starts_with("data:image/"));
        let readme = root.join("README.md");
        assert!(std::fs::read_to_string(&readme).unwrap().contains("Dolina"));

        // Upgrade a previously installed two-file bundle in place.
        std::fs::remove_file(&readme).unwrap();
        link(&paths, "a/b");
        let previous = std::fs::read(&gateway).unwrap();
        assert_eq!(install_bundle(&paths).unwrap(), root);
        assert!(readme.is_file());
        assert_eq!(std::fs::read(gateway).unwrap(), previous);
    }

    #[test]
    fn magpie_refresh_reconciles_removed_routes_and_keeps_following() {
        let (_tmp, p) = fixture();
        link(&p, "a/b");
        let first = read(&p);
        let old = first.default_model.unwrap();
        change(&p, |c| {
            c.last.insert("pi".into(), old.clone());
            c.hidden.insert(("pg-magpie".into(), "a/c".into()));
            Ok(())
        }).unwrap();
        let mut data = read_json(&p.gateway()).unwrap().unwrap();
        data["models"] = json!([]);
        write(p.gateway(), &data.to_string());
        let empty = read(&p);
        assert!(empty.follow_magpie && empty.default_model.is_none() && empty.selected.is_none());
        assert!(empty.last.is_empty() && empty.hidden.is_empty());
        let old_model = first.providers[0].info(&first.providers[0].models[0]);
        assert!(empty.inject(&p, AgentKind::Pi, &old_model).is_err());

        data["models"] = json!([{"id":"new"}, {"id":"new"}, {"id":""}]);
        data["selected"] = json!("new");
        write(p.gateway(), &data.to_string());
        let added = read(&p);
        assert_eq!(added.providers[0].models.len(), 1);
        assert_eq!(added.default_model.unwrap().1, "new");
        change(&p, |c| {
            c.follow_magpie = false;
            Ok(())
        }).unwrap();
        link(&p, "a/c");
        let pinned = read(&p);
        assert!(!pinned.follow_magpie && pinned.default_model.is_none());
    }

    #[test]
    fn magpie_metadata_refreshes_without_changing_the_route() {
        use agent_core::Effort;
        let (_tmp, p) = fixture();
        link(&p, "a/b");
        let before = read(&p);
        let mut data = read_json(&p.gateway()).unwrap().unwrap();
        data["models"][0] = json!({
            "id":"a/b", "image":true, "reasoning":true, "efforts":["off","low","high"],
            "pricing":{"prompt":"0.0000003","completion":"0","input_cache_read":"0.00000003",
                       "input_cache_write":"0.0000012"}
        });
        write(p.gateway(), &data.to_string());
        let c = read(&p);
        assert_eq!(c.default_model, before.default_model);
        let provider = &c.providers[0];
        let model = provider.info(&provider.models[0]);
        assert_eq!(model.supported_efforts, [Effort::Off, Effort::Low, Effort::High]);
        assert_eq!(model.cost, agent_core::ModelCost { input: 0.3, output: 0., cache_read: 0.03, cache_write: 1.2 });
        assert_eq!(provider.models[0].price, Some((0.3, 0.)));
        assert_eq!(provider.models[1].price, None);
        let inj = c.inject(&p, AgentKind::Pi, &model).unwrap();
        let price = inj.active_provider().unwrap().models[0].pricing.as_ref().unwrap();
        assert_eq!(price.per_million(), Some(model.cost));
        link(&p, "a/b");
        let refreshed = read(&p);
        let current = &refreshed.providers[0].models[0];
        assert!(current.price.is_none() && current.pricing.is_none() && current.efforts.is_empty());
    }

    #[test]
    fn follows_only_when_requested_and_never_caches_token() {
        let (_tmp, p) = fixture();
        link(&p, "a/b");
        let c = read(&p);
        assert_eq!(c.default_model, Some(("pg-magpie".into(), "a/b".into())));
        link(&p, "a/c");
        assert_eq!(read(&p).default_model.unwrap().1, "a/c");
        change(&p, |c| {
            c.follow_magpie = false;
            Ok(())
        })
        .unwrap();
        link(&p, "a/b");
        assert_eq!(read(&p).default_model.unwrap().1, "a/c");
        let provider = &c.providers[0];
        let m = provider.info(&provider.models[0]);
        for a in [AgentKind::Pi, AgentKind::Codex, AgentKind::OpenCode, AgentKind::Claude, AgentKind::Gemini] {
            let inj = c.inject(&p, a, &m).unwrap();
            let launch = agent_core::Launch {
                cwd: p.home.clone(),
                resume: None,
                extra_dirs: vec![],
                mode: a.descriptor().default_mode,
                extensions: agent_core::ExtensionSet {
                    model_injection: Some(inj),
                    ..Default::default()
                },
            };
            assert!(
                !serde_json::to_string(&launch.extensions)
                    .unwrap()
                    .contains("isolated-token")
            );
            let command = a.adapter().command(Path::new("/bin/test"), &launch);
            assert!(!command.args.join(" ").contains("isolated-token"));
            let env = command.env.into_iter().collect::<BTreeMap<_, _>>();
            match a {
                AgentKind::Gemini => {
                    assert_eq!(env["GOOGLE_GEMINI_BASE_URL"], "http://127.0.0.1:4321");
                    assert_eq!(env["GEMINI_API_KEY"], "isolated-token");
                    assert_eq!(command.args.last(), Some(&m.id));
                }
                AgentKind::Pi => {
                    assert_eq!(env["DOLINA_PI_KEY_0"], "isolated-token");
                    assert!(env["DOLINA_PI_PROVIDERS"].contains("pg-magpie"))
                }
                AgentKind::Claude => assert_eq!(env["ANTHROPIC_BASE_URL"], "http://127.0.0.1:4321"),
                AgentKind::Codex => assert_eq!(env["DOLINA_CODEX_API_KEY"], "isolated-token"),
                AgentKind::OpenCode => assert_eq!(
                    serde_json::from_str::<Value>(&env["OPENCODE_CONFIG_CONTENT"]).unwrap()["model"],
                    "pg-magpie/a/b"
                ),
                _ => unreachable!(),
            }
        }
        std::fs::remove_file(p.gateway()).unwrap();
        let cached = read(&p);
        assert_eq!(cached.providers.len(), 1);
        assert!(cached.inject(&p, AgentKind::Pi, &m).is_err());
        for path in [p.directory().join("models.json"), p.directory().join("models.json.bak")] {
            assert!(!std::fs::read_to_string(path).unwrap().contains("isolated-token"));
        }
    }
    #[test]
    fn import_uses_only_metadata_and_keychain_failure_is_closed() {
        let (_tmp, p) = fixture();
        let pi = r#"{"providers":{"a":{"baseUrl":"https://p.example/v1","api":"openai-completions","apiKey":"old-secret","models":[{"id":"b/c"}]}}}"#;
        write(p.pi_models(), pi);
        write(
            p.codex_config(),
            "model='b/c'\nmodel_provider='b'\n[model_providers.b]\nbase_url='https://b.example/v1'\nexperimental_bearer_token='old-secret'",
        );
        write(
            p.opencode_config(),
            r#"{"provider":{"c":{"options":{"baseURL":"https://c.example/v1","apiKey":"old-secret"},"models":{"b/c":{}}}}}"#,
        );
        assert!(read(&p).providers.is_empty());
        let choices = candidates(&p);
        assert_eq!(choices.len(), 3);
        let c = change(&p, |c| {
            c.providers = choices.into_iter().map(|(_, v)| v).collect();
            Ok(())
        })
        .unwrap();
        for v in &c.providers {
            assert!(v.pending());
            assert_eq!(v.models[0].id, "b/c");
            assert!(c.inject(&p, AgentKind::Pi, &v.info(&v.models[0])).is_err());
        }
        let spec = ProviderSpec {
            id: "a".into(),
            name: "A".into(),
            api: Api::Completions,
            base_url: "https://p.example/v1".into(),
            models: c.providers[0].models.clone(),
            key: Some("new-secret".into()),
        };
        assert!(save_provider(&p, &spec, true).is_err());
        assert!(
            !std::fs::read_to_string(p.directory().join("models.json"))
                .unwrap()
                .contains("secret")
        );
        assert_eq!(std::fs::read_to_string(p.pi_models()).unwrap(), pi);
    }
    #[test]
    fn same_model_id_stays_bound_to_provider_and_protocol() {
        let (_tmp, p) = fixture();
        for (id, api) in [
            ("a", Api::Completions),
            ("b", Api::Responses),
            ("c", Api::Anthropic),
            ("d", Api::Google),
        ] {
            save_provider(
                &p,
                &ProviderSpec {
                    id: id.into(),
                    name: id.into(),
                    api,
                    base_url: "http://localhost:11434/v1".into(),
                    models: vec![ProviderModel {
                        id: "same".into(),
                        ..Default::default()
                    }],
                    key: None,
                },
                false,
            )
            .unwrap();
        }
        // The first choice becomes usable immediately. Adding other providers
        // with the same model ID must not change the billing source.
        assert_eq!(read(&p).default_model, Some(("pg-a".into(), "same".into())));
        let r = ("pg-b".to_string(), "same".to_string());
        let c = change(&p, |c| {
            c.default_model = Some(r.clone());
            c.hidden.insert(("pg-a".into(), "same".into()));
            Ok(())
        })
        .unwrap();
        let ids = |a| {
            c.providers
                .iter()
                .filter(|p| p.accepts(a))
                .map(|p| p.id.clone())
                .collect::<String>()
        };
        assert_eq!(ids(AgentKind::Pi), "abcd");
        assert_eq!(ids(AgentKind::Codex), "abcd");
        assert_eq!(ids(AgentKind::Claude), "abcd");
        assert_eq!(ids(AgentKind::OpenCode), "abcd");
        assert_eq!(ids(AgentKind::Gemini), "abcd");
        let google = c.provider("d").unwrap();
        let model = google.info(&google.models[0]);
        let injection = c.inject(&p, AgentKind::Gemini, &model).unwrap();
        assert_eq!(injection.providers.len(), 1);
        assert_eq!(injection.providers[0].base_url, "http://localhost:11434");
        remove(&p, "a", None).unwrap();
        assert_eq!(read(&p).default_model, Some(r));
        remove(&p, "b", None).unwrap();
        assert!(read(&p).default_model.is_none());
        write(p.directory().join("models.json"), "{");
        assert!(remove(&p, "c", None).is_err());
        assert_eq!(std::fs::read_to_string(p.directory().join("models.json")).unwrap(), "{");
    }
}
