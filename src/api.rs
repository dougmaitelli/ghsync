use anyhow::{bail, ensure, Context, Result};
use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS};
use reqwest::{
    blocking::{Client, Response},
    header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, LINK, USER_AGENT},
    redirect::Policy,
    Method, StatusCode, Url,
};
use serde_json::Value;
use std::{collections::HashSet, env, process::Command, time::Duration};

const SEGMENT: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}')
    .add(b'\\')
    .add(b'&')
    .add(b'+')
    .add(b':')
    .add(b'=')
    .add(b';')
    .add(b'[')
    .add(b']')
    .add(b'^')
    .add(b'|');

pub fn seg(s: &str) -> String {
    utf8_percent_encode(s, SEGMENT).to_string()
}

pub struct Api {
    base: Url,
    client: Client,
}

impl Api {
    pub fn github() -> Result<Self> {
        let token = ["GH_TOKEN", "GITHUB_TOKEN"]
            .into_iter()
            .filter_map(|name| env::var(name).ok())
            .find(|s| !s.trim().is_empty())
            .or_else(|| {
                let out = Command::new("gh")
                    .args(["auth", "token", "--hostname", "github.com"])
                    .output()
                    .ok()?;
                out.status
                    .success()
                    .then(|| String::from_utf8(out.stdout).ok())
                    .flatten()
            })
            .context("set GH_TOKEN or GITHUB_TOKEN, or sign in with `gh auth login`")?;
        Self::new("https://api.github.com", token.trim())
    }

    pub fn new(base: &str, token: &str) -> Result<Self> {
        let mut headers = HeaderMap::new();
        let mut auth =
            HeaderValue::from_str(&format!("Bearer {token}")).context("invalid token header")?;
        auth.set_sensitive(true);
        headers.insert(AUTHORIZATION, auth);
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        );
        headers.insert(
            USER_AGENT,
            HeaderValue::from_static(concat!("ghsync/", env!("CARGO_PKG_VERSION"))),
        );
        headers.insert(
            "x-github-api-version",
            HeaderValue::from_static("2022-11-28"),
        );
        Ok(Self {
            base: Url::parse(base)?,
            client: Client::builder()
                .default_headers(headers)
                .redirect(Policy::none())
                .timeout(Duration::from_secs(30))
                .build()?,
        })
    }

    fn request(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Response> {
        let url = self.base.join(path)?;
        ensure!(
            url.origin() == self.base.origin(),
            "refusing cross-origin API request"
        );
        let mut req = self.client.request(method.clone(), url);
        if let Some(json) = body {
            req = req.json(json);
        }
        req.send().with_context(|| format!("{method} {path}"))
    }

    fn check(response: Response) -> Result<Response> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let path = response.url().path().to_owned();
        let retry = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(|v| format!("; retry after {v}s"))
            .or_else(|| {
                (response
                    .headers()
                    .get("x-ratelimit-remaining")?
                    .to_str()
                    .ok()?
                    == "0")
                    .then(|| {
                        format!(
                            "; rate limit resets at Unix time {}",
                            response
                                .headers()
                                .get("x-ratelimit-reset")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("unknown")
                        )
                    })
            })
            .unwrap_or_default();
        let message = response
            .json::<Value>()
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_owned))
            .unwrap_or_default();
        bail!("GitHub {status} at {path}: {message}{retry}")
    }

    pub fn get(&self, path: &str) -> Result<Value> {
        Ok(Self::check(self.request(Method::GET, path, None)?)?.json()?)
    }

    pub fn optional(&self, path: &str) -> Result<Option<Value>> {
        let response = self.request(Method::GET, path, None)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(Self::check(response)?.json()?))
    }

    pub fn pages(&self, path: &str) -> Result<Vec<Value>> {
        let mut url = self.base.join(path)?;
        if !url.query_pairs().any(|(k, _)| k == "per_page") {
            url.query_pairs_mut().append_pair("per_page", "100");
        }
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        loop {
            ensure!(
                seen.insert(url.clone()),
                "repeated pagination link at {}",
                url.path()
            );
            let res = Self::check(self.request(Method::GET, url.as_str(), None)?)?;
            let next = res
                .headers()
                .get(LINK)
                .map(HeaderValue::to_str)
                .transpose()?
                .and_then(|links| {
                    links
                        .split(',')
                        .filter_map(|link| link.trim().split_once(';'))
                        .find_map(|(href, rel)| {
                            rel.split(';')
                                .any(|p| p.trim() == "rel=\"next\"")
                                .then(|| href.trim().trim_matches(['<', '>']).to_owned())
                        })
                });
            items.extend(res.json::<Vec<Value>>()?);
            match next {
                Some(next) => url = url.join(&next)?,
                None => return Ok(items),
            }
        }
    }

    pub fn send(&self, method: &str, path: &str, body: &Value) -> Result<Value> {
        let response = Self::check(self.request(method.parse()?, path, Some(body))?)?;
        let bytes = response.bytes()?;
        Ok(if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        })
    }
}
