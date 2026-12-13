//! One short-lived, origin-bound transport per adapter invocation. Only the
//! connection pool is shared across invocations. No redirects or cookie jar.
use super::super::{Config, local_test_url, validate};
use peregrine_plugin_sdk::tasks::{Error, Registration, Request, Response, Transport};
use reqwest::{
    Url,
    blocking::Client,
    header::{self, HeaderValue},
};
use serde_json::Value;
use std::{
    io::Read,
    time::{Duration, Instant},
};

const JSON_LIMIT: usize = 4 * 1024 * 1024;
const IMAGE_LIMIT: usize = 2 * 1024 * 1024;
const FORM_LIMIT: usize = 64 * 1024;
type Result<T> = std::result::Result<T, Error>;

pub(super) struct Http(Client);

struct Call<'a> {
    client: &'a Client,
    adapter: &'a Registration,
    site: Url,
    cfg: &'a Config,
    secret: &'a str,
    valid: &'a dyn Fn() -> bool,
    deadline: Instant,
    remaining: u8,
    logins: u8,
    may_submit: bool,
}

impl Http {
    pub(super) fn new() -> Result<Self> {
        Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .no_proxy()
            .connect_timeout(Duration::from_millis(2500))
            .pool_max_idle_per_host(1)
            .build()
            .map(Self)
            .map_err(|_| Error::Network)
    }

    pub(super) fn invoke(
        &self,
        adapter: &Registration,
        cfg: &Config,
        secret: &str,
        write: bool,
        valid: &dyn Fn() -> bool,
        run: impl FnOnce(&mut dyn Transport) -> Result<Value>,
    ) -> Result<Value> {
        if !valid() {
            return Err(Error::Revoked);
        }
        validate(cfg).map_err(|_| Error::Invalid)?;
        if write && !cfg.allow_write {
            return Err(Error::Denied);
        }
        let mut site = Url::parse(&cfg.url).map_err(|_| Error::Invalid)?;
        let path = (adapter.site_path)(site.path());
        // A pasted login URL may replace the last path component with its
        // parent directory. Never broaden a nested deployment to the site root.
        let configured = site.path().trim_end_matches('/');
        if !safe_path(&path)
            || !path.ends_with('/')
            || path != format!("{configured}/")
                && !configured
                    .rsplit_once('/')
                    .is_some_and(|(dir, _)| path == format!("{dir}/"))
        {
            return Err(Error::Invalid);
        }
        site.set_path(&path);
        if site.path() != path {
            return Err(Error::Invalid);
        }
        let mut call = Call {
            client: &self.0,
            adapter,
            site,
            cfg,
            secret,
            valid,
            may_submit: write,
            // Up to 12 paginated reads plus login and one full read retry.
            remaining: 32,
            logins: if write { 1 } else { 2 },
            deadline: Instant::now() + Duration::from_secs(if write { 20 } else { 10 }),
        };
        let answer = run(&mut call);
        if !valid() {
            return Err(Error::Revoked);
        }
        if Instant::now() >= call.deadline {
            return Err(Error::Network);
        }
        answer
    }
}

// Keep configured percent-encoded names (e.g. non-ASCII tenant names), but
// don't permit separators, dots or secondary escapes after server decoding.
fn safe_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.contains("//")
        && !path.contains(['?', '#', '\\'])
        && path.split('/').all(|s| !matches!(s, "." | ".."))
        && !path.chars().any(|c| c.is_whitespace() || c.is_control())
        && path.split('%').skip(1).all(|tail| {
            tail.get(..2)
                .and_then(|s| u8::from_str_radix(s, 16).ok())
                .is_some_and(|b| {
                    !b.is_ascii_control() && !matches!(b, b'/' | b'\\' | b'.' | b'%' | b'?' | b'#')
                })
        })
}

impl Call<'_> {
    fn target(&self, path: &str) -> Result<Url> {
        if path.len() > 4096 || !path.starts_with(self.site.path()) || !safe_path(path) {
            return Err(Error::Denied);
        }
        let url = self.site.join(path).map_err(|_| Error::Invalid)?;
        if url.origin() != self.site.origin() || url.path() != path {
            return Err(Error::Denied);
        }
        Ok(url)
    }

    fn read(
        &self,
        requested: &Url,
        mut res: reqwest::blocking::Response,
        limit: usize,
    ) -> Result<Response> {
        let mut out = Response {
            status: res.status().as_u16(),
            ..Default::default()
        };
        if res.status().is_redirection() {
            if let Some(value) = res.headers().get(header::LOCATION) {
                let url = requested
                    .join(value.to_str().map_err(|_| Error::Service)?)
                    .map_err(|_| Error::Service)?;
                if url.origin() != self.site.origin()
                    || !url.username().is_empty()
                    || url.password().is_some()
                {
                    return Err(Error::Denied);
                }
                self.target(url.path())?;
                // A redirect is only a signal to the adapter. Strip all values.
                out.location = url.path().to_owned();
                if url.query().is_some() {
                    out.location.push('?')
                }
            }
            return Ok(out);
        }
        if !res.status().is_success() {
            return Ok(out);
        }
        if res.content_length().is_some_and(|len| len > limit as u64) {
            return Err(Error::Service);
        }
        out.content_type = res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|s| s.to_str().ok())
            .unwrap_or_default()
            .into();
        for field in res.headers().get_all(header::SET_COOKIE) {
            if field.len() > 4096 || out.cookies.len() >= 32 {
                return Err(Error::Service);
            }
            let raw = field.to_str().map_err(|_| Error::Service)?;
            if cookie_matches(&self.site, raw) {
                out.cookies.push(raw.into())
            }
        }
        res.by_ref()
            .take((limit + 1) as u64)
            .read_to_end(&mut out.body)
            .map_err(|_| Error::Network)?;
        if out.body.len() > limit {
            return Err(Error::Service);
        }
        Ok(out)
    }
}

fn cookie_matches(site: &Url, raw: &str) -> bool {
    raw.split(';').skip(1).all(|attr| {
        let (name, value) = attr.trim().split_once('=').unwrap_or((attr.trim(), ""));
        if name.trim().eq_ignore_ascii_case("secure") {
            site.scheme() == "https"
        } else if name.trim().eq_ignore_ascii_case("domain") {
            let domain = value.trim();
            site.host_str().is_some_and(|host| {
                host.eq_ignore_ascii_case(domain.strip_prefix('.').unwrap_or(domain))
            })
        } else {
            true
        }
    })
}

impl Transport for Call<'_> {
    fn base_path(&self) -> &str {
        self.site.path()
    }
    fn account(&self) -> &str {
        &self.cfg.account
    }
    fn secret(&self) -> &str {
        self.secret
    }
    fn allow_write(&self) -> bool {
        self.cfg.allow_write
    }
    fn write_id(&self) -> &str {
        &self.cfg.write_id
    }
    fn local(&self) -> bool {
        local_test_url(&self.cfg.url)
    }

    fn send(&mut self, req: Request<'_>) -> Result<Response> {
        if !(self.valid)() {
            return Err(Error::Revoked);
        }
        self.remaining = self.remaining.checked_sub(1).ok_or(Error::Denied)?;
        let target = self.target(req.path)?;
        let (max, timeout, accept) = if req.image {
            if req.form.is_some() {
                return Err(Error::Invalid);
            }
            (IMAGE_LIMIT, 3, "image/png, image/jpeg, image/webp")
        } else {
            (
                JSON_LIMIT,
                if req.form.is_some() { 8 } else { 4 },
                "application/json",
            )
        };
        if req.limit == 0 || req.limit > max || req.timeout.is_zero() {
            return Err(Error::Invalid);
        }
        let mut builder = if let Some(form) = req.form {
            if form.len() > 128
                || form
                    .iter()
                    .any(|(k, v)| k.len() > 128 || v.len() > FORM_LIMIT)
                || form.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() > FORM_LIMIT
            {
                return Err(Error::Invalid);
            }
            let relative = &req.path[self.site.path().len()..];
            if self.adapter.login_paths.contains(&relative) {
                self.logins = self.logins.checked_sub(1).ok_or(Error::Denied)?;
            } else if !std::mem::take(&mut self.may_submit) {
                return Err(Error::Denied);
            }
            self.client
                .post(target.clone())
                .header("X-Requested-With", "XMLHttpRequest")
                .form(form)
        } else {
            self.client.get(target.clone())
        };
        if let Some(value) = req.cookie {
            if value.len() > 4096 {
                return Err(Error::Invalid);
            }
            let mut value = HeaderValue::from_str(value).map_err(|_| Error::Invalid)?;
            value.set_sensitive(true);
            builder = builder.header(header::COOKIE, value);
        }
        if let Some(path) = req.referer {
            builder = builder.header(header::REFERER, self.target(path)?.as_str());
        }
        let now = Instant::now();
        let allowed = req
            .timeout
            .min(Duration::from_secs(timeout))
            .min(self.deadline.saturating_duration_since(now));
        if allowed.is_zero() {
            return Err(Error::Network);
        }
        let result = builder
            .header(header::ACCEPT, accept)
            .timeout(allowed)
            .send()
            .map_err(|_| Error::Network)
            .and_then(|res| self.read(&target, res, req.limit));
        if !(self.valid)() {
            return Err(Error::Revoked);
        }
        if now.elapsed() >= allowed {
            return Err(Error::Network);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    const ADAPTER: Registration = Registration {
        plugin: "fixture",
        source: "inbox",
        revision: "1",
        fingerprints: &[],
        site_path: |p| p.trim_end_matches("sign-in").to_owned(),
        login_paths: &["sign-in"],
        create: || unreachable!(),
    };

    fn get(path: &str) -> Request<'_> {
        Request {
            path,
            cookie: None,
            form: None,
            referer: None,
            timeout: Duration::from_secs(2),
            limit: JSON_LIMIT,
            image: false,
        }
    }

    // Only a loopback address allocated by the OS. Accept exactly one request.
    fn respond(response: &'static str) -> (Config, thread::JoinHandle<String>) {
        let socket = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let cfg = Config {
            url: format!("http://{}/service/sign-in", socket.local_addr().unwrap()),
            account: "fixture".into(),
            allow_write: true,
            write_id: "8".into(),
            ..Default::default()
        };
        let thread = thread::spawn(move || {
            let (stream, _) = socket.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            let mut n = 0;
            while !request.ends_with("\r\n\r\n") {
                let len = request.len();
                assert_ne!(reader.read_line(&mut request).unwrap(), 0);
                if let Some(v) = request[len..]
                    .to_ascii_lowercase()
                    .strip_prefix("content-length:")
                {
                    n = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0u8; n];
            reader.read_exact(&mut body).unwrap();
            reader.get_mut().write_all(response.as_bytes()).unwrap();
            request.push_str(std::str::from_utf8(&body).unwrap());
            request
        });
        (cfg, thread)
    }

    #[test]
    fn exact_login_path_and_write_budget_are_checked_before_post() {
        let http = Http::new().unwrap();
        let form = [("k".into(), "a&b".into())];
        for (write, path) in [(false, "/service/sign-in"), (true, "/service/update")] {
            let (cfg, server) = respond("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
            http.invoke(&ADAPTER, &cfg, "secret", write, &|| true, |port| {
                assert_eq!(port.base_path(), "/service/");
                let mut post = |p| {
                    port.send(Request {
                        form: Some(&form),
                        referer: Some("/service/sign-in"),
                        ..get(p)
                    })
                };
                if !write {
                    assert_eq!(post("/service/update").err(), Some(Error::Denied))
                }
                assert_eq!(post(path)?.body, b"{}");
                if write {
                    assert_eq!(post(path).err(), Some(Error::Denied))
                }
                Ok(Value::Null)
            })
            .unwrap();
            let req = server.join().unwrap();
            assert!(req.starts_with(&format!("POST {path} ")));
            assert!(req.ends_with("k=a%26b"));
            assert!(!req.contains("secret"));
        }
    }

    #[test]
    fn paths_referers_and_cookie_scope_are_confined_to_the_site() {
        let http = Http::new().unwrap();
        let (cfg, server) = respond(
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nSet-Cookie: id=ok; Domain=127.0.0.1\r\nSet-Cookie: id=ignore; Secure\r\nSet-Cookie: id=other; Domain=invalid.test\r\n\r\n{}",
        );
        http.invoke(&ADAPTER, &cfg, "secret", false, &|| true, |port| {
            for path in [
                "/missing",
                "/service2/x",
                "//other",
                "/service/../x",
                "/service/%2e%2e/x",
                "/service/a%2fb",
                "/service/a\\b",
                "/service/a?b",
                "/service/a#x",
            ] {
                assert_eq!(port.send(get(path)).err(), Some(Error::Denied));
            }
            let p = "/service/view";
            assert_eq!(
                port.send(Request {
                    referer: Some("/other/"),
                    ..get(p)
                })
                .err(),
                Some(Error::Denied)
            );
            assert_eq!(
                port.send(Request {
                    image: true,
                    limit: IMAGE_LIMIT + 1,
                    ..get(p)
                })
                .err(),
                Some(Error::Invalid)
            );
            assert_eq!(port.send(get(p))?.cookies, ["id=ok; Domain=127.0.0.1"]);
            Ok(Value::Null)
        })
        .unwrap();
        assert!(server.join().unwrap().starts_with("GET /service/view "));
    }

    #[test]
    fn no_redirect_following_and_no_unbounded_streams() {
        let http = Http::new().unwrap();
        for (reply, expected) in [
            (
                "HTTP/1.1 302 Found\r\nLocation: sign-in?private=ignored\r\n\r\n",
                Ok("/service/sign-in?"),
            ),
            (
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/service/\r\n\r\n",
                Err(Error::Denied),
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 1024\r\n\r\n",
                Err(Error::Service),
            ),
            (
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
                Err(Error::Service),
            ),
        ] {
            let (cfg, server) = respond(reply);
            let result = http.invoke(&ADAPTER, &cfg, "secret", false, &|| true, |port| {
                port.send(Request {
                    limit: 2,
                    ..get("/service/view")
                })
                .map(|r| Value::String(r.location))
            });
            assert_eq!(result, expected.map(Value::from));
            server.join().unwrap();
        }
    }

    #[test]
    fn losing_a_write_receipt_does_not_return_the_submission_budget() {
        // Close the socket after reading the full request, before any HTTP reply.
        let (cfg, server) = respond("");
        Http::new()
            .unwrap()
            .invoke(&ADAPTER, &cfg, "secret", true, &|| true, |port| {
                let mut submit = || {
                    port.send(Request {
                        form: Some(&[("action".into(), "complete".into())]),
                        ..get("/service/update")
                    })
                };
                assert_eq!(submit().err(), Some(Error::Network));
                assert_eq!(submit().err(), Some(Error::Denied));
                Ok(Value::Null)
            })
            .unwrap();
        assert!(server.join().unwrap().ends_with("action=complete"));
    }

    #[test]
    fn no_late_result_after_revocation() {
        let http = Http::new().unwrap();
        let (cfg, server) = respond("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
        let active = Cell::new(true);
        assert_eq!(
            http.invoke(&ADAPTER, &cfg, "secret", false, &|| active.get(), |port| {
                port.send(get("/service/view"))?;
                active.set(false);
                assert_eq!(port.send(get("/service/view")).err(), Some(Error::Revoked));
                Ok(Value::Bool(true))
            }),
            Err(Error::Revoked)
        );
        server.join().unwrap();
    }
}
