use super::{Result, catalog, err};
use crate::model_config::{self, Api, Paths, Provider};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Mode {
    #[default]
    Off,
    Local,
    MiniLm,
    Provider(Remote),
}

impl Mode {
    pub fn enabled(&self) -> bool {
        !matches!(self, Self::Off)
    }

    pub fn remote(&self) -> Option<&Remote> {
        if let Self::Provider(remote) = self {
            Some(remote)
        } else {
            None
        }
    }
}

pub(crate) fn read_mode<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Mode, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Mode(Mode),
        Legacy(bool),
    }
    Ok(match Saved::deserialize(d)? {
        Saved::Mode(mode) => mode,
        Saved::Legacy(true) => Mode::Local,
        Saved::Legacy(false) => Mode::Off,
    })
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub(crate) struct Remote {
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub dim: usize,
}

pub(crate) fn providers() -> Vec<Provider> {
    providers_at(&Paths::detect())
}

fn providers_at(paths: &Paths) -> Vec<Provider> {
    model_config::read(paths)
        .providers
        .into_iter()
        .filter(|p| !p.managed && !p.pending() && p.api == Api::Completions && endpoint(p).is_ok())
        .collect()
}

pub(crate) fn local(url: &str) -> bool {
    reqwest::Url::parse(url)
        .is_ok_and(|u| matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
}

pub(crate) fn endpoint(p: &Provider) -> Result<String> {
    let mut u = reqwest::Url::parse(&p.base_url).map_err(err)?;
    if u.host().is_none()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || !(u.scheme() == "https" || u.scheme() == "http" && local(&p.base_url))
    {
        return Err("请使用 HTTPS 或本机 HTTP 接口".into());
    }
    u.set_path(&format!("{}/embeddings", u.path().trim_end_matches('/')));
    Ok(u.to_string())
}

#[derive(Deserialize)]
struct Response {
    data: Vec<Vector>,
}
#[derive(Deserialize)]
struct Vector {
    index: usize,
    embedding: Vec<f32>,
}

impl Remote {
    pub fn identity(&self) -> String {
        serde_json::to_string(self).expect("serializable embedding settings")
    }

    pub fn request(&self, texts: &[String], query: bool) -> Result<Vec<Vec<f32>>> {
        self.request_at(&Paths::detect(), texts, query)
    }

    fn request_at(&self, paths: &Paths, texts: &[String], query: bool) -> Result<Vec<Vec<f32>>> {
        let p = providers_at(paths)
            .into_iter()
            .find(|p| p.id == self.provider)
            .ok_or("供应商已移除，请重新选择")?;
        if endpoint(&p)? != self.endpoint {
            return Err("供应商地址已变化，请重新确认".into());
        }
        let client = catalog::client()?;
        let key = model_config::current_key(paths, &p.id);
        let mut output = Vec::with_capacity(texts.len());
        for batch in texts.chunks(64) {
            let mut attempt = 0;
            let response = loop {
                let mut req = client
                    .post(&self.endpoint)
                    .json(&serde_json::json!({"model": self.model,"input":batch}));
                if query {
                    req = req.timeout(Duration::from_secs(3));
                }
                if let Some(key) = &key {
                    req = req.bearer_auth(key);
                }
                let resp = req.send().map_err(err)?;
                let code = resp.status();
                if code.is_success() {
                    break resp;
                }
                if query || attempt == 3 || !(code.is_server_error() || code.as_u16() == 429) {
                    return Err(format!("供应商接口返回 {code}，请检查模型和地址"));
                }
                std::thread::sleep(Duration::from_millis(200 << attempt));
                attempt += 1;
            };
            let mut rows = response.json::<Response>().map_err(err)?.data;
            rows.sort_by_key(|r| r.index);
            if rows.len() != batch.len() {
                return Err("供应商返回的向量数量不符".into());
            }
            for (index, row) in rows.into_iter().enumerate() {
                if row.index != index
                    || row.embedding.is_empty()
                    || (self.dim != 0 && row.embedding.len() != self.dim)
                    || row.embedding.iter().any(|v| !v.is_finite())
                {
                    return Err("供应商返回了无效向量或维度已变化".into());
                }
                output.push(row.embedding);
            }
        }
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn retries_throttled_batches_and_only_contacts_the_approved_endpoint() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().into(),
            pi: dir.path().join("pi"),
            codex: dir.path().join("codex"),
            opencode: dir.path().join("oc"),
            opencode_config: dir.path().join("oc-config"),
            keychain: false,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let configure = |base: &str| {
            super::super::write_json(
                &paths.directory().join("models.json"),
                &json!({
                    "providers": [{"id":"fixture","name":"fixture","api":"Completions","base_url":base,
                        "key":"None","managed":false,"models":[]}]
                }),
            )
            .unwrap()
        };
        configure(&base);
        let saved = Remote {
            provider: "fixture".into(),
            model: "test".into(),
            endpoint: format!("{base}/embeddings"),
            dim: 2,
        };
        let worker = std::thread::spawn(move || {
            for (status, expected) in [
                ("429 Too Many Requests", 64),
                ("503 Service Unavailable", 64),
                ("200 OK", 64),
                ("200 OK", 1),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut r = BufReader::new(&stream);
                let mut header = String::new();
                while !header.ends_with("\r\n\r\n") {
                    assert!(r.read_line(&mut header).unwrap() > 0);
                }
                assert!(header.starts_with("POST /v1/embeddings "));
                let size: usize = header
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|s| s.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut body = vec![0; size];
                r.read_exact(&mut body).unwrap();
                let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let items = body["input"].as_array().unwrap();
                assert_eq!(items.len(), expected);
                let data = items.iter().enumerate().rev().map(|(i,text)|json!({"index":i,"embedding":[text.as_str().unwrap().parse::<usize>().unwrap(),1]})).collect::<Vec<_>>();
                let reply = json!({"data":data}).to_string();
                write!(stream,"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",reply.len()).unwrap();
            }
        });
        let texts = (0..65).map(|n| n.to_string()).collect::<Vec<_>>();
        let result = saved.request_at(&paths, &texts, false).unwrap();
        worker.join().unwrap();
        assert_eq!(
            result,
            (0..65).map(|n| vec![n as f32, 1.]).collect::<Vec<_>>()
        );
        configure("http://127.0.0.1:1/v2");
        assert!(
            saved
                .request_at(&paths, &texts, true)
                .unwrap_err()
                .contains("地址已变化")
        );
    }

    #[test]
    fn saved_embedding_settings_accept_legacy_switch_and_remote_roundtrip() {
        for (value, expected) in [(true, Mode::Local), (false, Mode::Off)] {
            let library: super::super::Library =
                serde_json::from_value(json!({"semantic":value})).unwrap();
            assert_eq!(library.embedding, expected);
        }
        let config = Remote {
            provider: "test".into(),
            model: "embed".into(),
            endpoint: "http://127.0.0.1/v1/embeddings".into(),
            dim: 3,
        };
        let library = super::super::Library {
            embedding: Mode::Provider(config),
            ..Default::default()
        };
        let saved = serde_json::to_value(&library).unwrap();
        assert!(saved.get("semantic").is_none());
        assert_eq!(
            serde_json::from_value::<super::super::Library>(saved)
                .unwrap()
                .embedding,
            library.embedding
        );
    }
}
