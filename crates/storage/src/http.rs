use std::io::Read;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::Value;
use ureq::http::{Method, Request, Response};
use ureq::{Agent, Body, RequestExt as _};
use url::Url;

use crate::{Error, Result};

const JSON_LIMIT: u64 = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(1800);
/// The slowest download worth waiting for, in bytes per second.
const SLOWEST: u64 = 64 * 1024;

pub(crate) struct Http {
    agent: Agent,
    pub(crate) origin: Url,
    pub(crate) token: Option<String>,
}

impl Http {
    /// HTTPS everywhere except the loopback demo.
    pub(crate) fn new(origin: &str) -> Result<Self> {
        let origin = Url::parse(origin).map_err(|_| Error::Protocol("invalid Storage Craft address"))?;
        let demo = origin.scheme() == "http" && origin.host_str() == Some("127.0.0.1");
        if (origin.scheme() != "https" && !demo) || origin.path() != "/" || origin.query().is_some() || !origin.username().is_empty() {
            return Err(Error::Protocol("invalid Storage Craft address"));
        }
        let agent = Agent::config_builder()
            .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
            .http_status_as_error(false)
            // A redirect could carry the credential to another host.
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .build()
            .new_agent();
        Ok(Self { agent, origin, token: None })
    }

    pub(crate) fn url(&self, path: &str, query: &[(&str, &str)]) -> Url {
        let mut url = self.origin.clone();
        url.set_path(path);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        url
    }

    fn send(
        &self,
        method: Method,
        url: &Url,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
        signed: bool,
        timeout: Duration,
    ) -> Result<Response<Body>> {
        let mut request = Request::builder().method(method).uri(url.as_str());
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if signed {
            let token = self.token.as_ref().ok_or(Error::SignIn)?;
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let invalid = |_| Error::Protocol("invalid request");
        let mut response = match body {
            Some(bytes) => request.body(bytes).map_err(invalid)?.with_agent(&self.agent).configure().timeout_global(Some(timeout)).run(),
            None => request.body(()).map_err(invalid)?.with_agent(&self.agent).configure().timeout_global(Some(timeout)).run(),
        }
        .map_err(|error| Error::Offline(error.to_string()))?;
        let status = response.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(response);
        }
        if status == 401 {
            return Err(Error::SignIn);
        }
        let problem: Value = read_json(&mut response, 64 * 1024).unwrap_or_default();
        let text = |key: &str| problem[key].as_str().map(str::to_owned);
        Err(Error::Refused {
            status,
            code: text("error").unwrap_or_default(),
            message: text("message").unwrap_or_else(|| format!("Storage Craft answered with status {status}.")),
        })
    }

    pub(crate) fn json<T: DeserializeOwned>(&self, method: Method, path: &str, query: &[(&str, &str)], body: Option<&Value>) -> Result<T> {
        self.json_with(method, path, query, body, &[], true)
    }

    pub(crate) fn json_with<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
        headers: &[(&str, &str)],
        signed: bool,
    ) -> Result<T> {
        let text = body.map(Value::to_string);
        let mut all = headers.to_vec();
        if text.is_some() {
            all.push(("content-type", "application/json"));
        }
        // A POST without a body still needs a content length.
        let empty = (method == Method::POST).then_some(&[][..]);
        let bytes = text.as_deref().map(str::as_bytes).or(empty);
        let mut response = self.send(method, &self.url(path, query), &all, bytes, signed, TIMEOUT)?;
        read_json(&mut response, JSON_LIMIT)
    }

    pub(crate) fn put(&self, path: &str, bytes: &[u8]) -> Result<()> {
        self.send(Method::PUT, &self.url(path, &[]), &[("content-type", "application/octet-stream")], Some(bytes), true, TIMEOUT)?;
        Ok(())
    }

    /// Returns the version from the `ETag` and the file's bytes. `size` sets how long a large file may take.
    pub(crate) fn download(&self, path: &str, size: u64) -> Result<(Option<String>, impl Read + use<>)> {
        let response = self.send(Method::GET, &self.url(path, &[]), &[], None, true, TIMEOUT + Duration::from_secs(size / SLOWEST))?;
        let version =
            response.headers().get("etag").and_then(|tag| tag.to_str().ok()).map(|tag| tag.trim_start_matches("W/").trim_matches('"').to_owned());
        Ok((version, response.into_body().into_with_config().limit(u64::MAX).reader()))
    }
}

fn read_json<T: DeserializeOwned>(response: &mut Response<Body>, limit: u64) -> Result<T> {
    let bytes = response.body_mut().with_config().limit(limit).read_to_vec().map_err(|error| Error::Offline(error.to_string()))?;
    // A response without a body reads as null.
    serde_json::from_slice(if bytes.is_empty() { b"null" } else { &bytes }).map_err(|_| Error::Protocol("unreadable response"))
}
