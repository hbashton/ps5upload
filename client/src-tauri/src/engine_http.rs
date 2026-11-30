//! HTTP client pieces shared by the desktop sidecar (`engine.rs`) and the
//! mobile in-process engine (`engine_mobile.rs`): the command proxies in
//! `commands/` call these whichever of the two is compiled in.

/// The engine is local, so desktop requests must bypass environment proxies.
/// iOS native commands dispatch directly to the in-process router; only the
/// WebView and external PS5 connections use IP networking.
#[cfg(not(target_os = "ios"))]
pub fn engine_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder().no_proxy()
}

#[cfg(not(target_os = "ios"))]
pub use reqwest::{Error, RequestBuilder, Response, StatusCode};
#[cfg(not(target_os = "ios"))]
pub type Client = reqwest::Client;
#[cfg(not(target_os = "ios"))]
pub use reqwest::header;

/// iOS requests to the in-process engine dispatch to Axum directly. Other
/// requests (for example release checks and downloads) continue through NSURLSession.
#[cfg(target_os = "ios")]
pub struct ClientBuilder {
    inner: frakt::ClientBuilder,
    timeout: Option<std::time::Duration>,
}

#[cfg(target_os = "ios")]
impl ClientBuilder {
    pub fn timeout(self, timeout: std::time::Duration) -> Self {
        Self {
            inner: self.inner.timeout(timeout),
            timeout: Some(timeout),
        }
    }

    pub fn connect_timeout(self, timeout: std::time::Duration) -> Self {
        Self {
            inner: self.inner.connect_timeout(timeout),
            timeout: self.timeout,
        }
    }

    pub fn build(self) -> Result<Client, Error> {
        self.inner
            .build()
            .map(|inner| Client {
                inner,
                timeout: self.timeout,
            })
            .map_err(Error::from_network)
    }
}

#[cfg(target_os = "ios")]
pub fn engine_client_builder() -> ClientBuilder {
    ClientBuilder {
        inner: frakt::Client::builder(),
        timeout: None,
    }
}

#[cfg(target_os = "ios")]
pub struct Client {
    inner: frakt::Client,
    timeout: Option<std::time::Duration>,
}

#[cfg(target_os = "ios")]
impl Client {
    pub fn get(&self, url: impl AsRef<str>) -> RequestBuilder {
        RequestBuilder::new(
            "GET",
            url.as_ref(),
            self.inner.get(url.as_ref()),
            self.timeout,
        )
    }

    pub fn post(&self, url: impl AsRef<str>) -> RequestBuilder {
        RequestBuilder::new(
            "POST",
            url.as_ref(),
            self.inner.post(url.as_ref()),
            self.timeout,
        )
    }

    pub fn put(&self, url: impl AsRef<str>) -> RequestBuilder {
        RequestBuilder::new(
            "PUT",
            url.as_ref(),
            self.inner.put(url.as_ref()),
            self.timeout,
        )
    }

    pub fn delete(&self, url: impl AsRef<str>) -> RequestBuilder {
        RequestBuilder::new(
            "DELETE",
            url.as_ref(),
            self.inner.delete(url.as_ref()),
            self.timeout,
        )
    }
}

#[cfg(target_os = "ios")]
pub struct RequestBuilder {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    inner: Result<frakt::RequestBuilder, Error>,
    timeout: Option<std::time::Duration>,
}

#[cfg(target_os = "ios")]
impl RequestBuilder {
    fn new(
        method: &str,
        url: &str,
        inner: Result<frakt::RequestBuilder, frakt::Error>,
        timeout: Option<std::time::Duration>,
    ) -> Self {
        Self {
            method: method.to_string(),
            url: url.to_string(),
            headers: Vec::new(),
            body: Vec::new(),
            inner: inner.map_err(Error::from_network),
            timeout,
        }
    }

    pub fn header(
        mut self,
        name: impl TryInto<frakt::http::HeaderName>,
        value: impl Into<String>,
    ) -> Self {
        let name = match name.try_into() {
            Ok(name) => name,
            Err(_) => {
                self.inner = Err(Error::InvalidHeader);
                return self;
            }
        };
        let value = value.into();
        self.headers
            .push((name.as_str().to_string(), value.clone()));
        self.inner = self
            .inner
            .and_then(|request| request.header(name, value).map_err(Error::from_network));
        self
    }

    pub fn json(mut self, value: impl serde::Serialize) -> Self {
        match serde_json::to_vec(&value) {
            Ok(body) => {
                if !self
                    .headers
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                {
                    self = self.header(frakt::http::header::CONTENT_TYPE, "application/json");
                }
                self = self.body(body);
            }
            Err(error) => self.inner = Err(Error::Serialize(error.to_string())),
        }
        self
    }

    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        let body = body.into();
        self.body = body.clone();
        self.inner = self.inner.map(|request| request.body(body));
        self
    }

    pub fn timeout(mut self, timeout: std::time::Duration) -> Self {
        self.timeout = Some(timeout);
        self.inner = self.inner.map(|request| request.timeout(timeout));
        self
    }

    pub async fn send(self) -> Result<Response, Error> {
        if is_in_process_engine_url(&self.url) {
            let request = ps5upload_engine::InProcessRequest {
                method: self.method,
                uri: self.url,
                headers: self.headers,
                body: self.body,
            };
            let dispatch = ps5upload_engine::dispatch_in_process(request);
            let inner = match self.timeout {
                Some(timeout) => tokio::time::timeout(timeout, dispatch)
                    .await
                    .map_err(|_| Error::Timeout)?,
                None => dispatch.await,
            }
            .map_err(|error| Error::Dispatch(error.to_string()))?;
            return Ok(Response::from_in_process(inner));
        }

        // Keep NSURLSession for non-engine URLs. iOS commands also use this
        // client for update metadata and package downloads.
        let inner = self
            .inner?
            .error_for_status(false)
            .send()
            .await
            .map_err(Error::from_network)?;
        Ok(Response::from_network(inner))
    }
}

#[cfg(target_os = "ios")]
fn is_in_process_engine_url(url: &str) -> bool {
    let Ok(uri) = url.parse::<http::Uri>() else {
        return false;
    };
    let Some(host) = uri.host() else {
        return false;
    };
    if host != "127.0.0.1" && !host.eq_ignore_ascii_case("localhost") {
        return false;
    }
    let engine_port = std::env::var("PS5UPLOAD_ENGINE_PORT")
        .ok()
        .and_then(|port| port.parse::<u16>().ok())
        .unwrap_or(19113);
    uri.port_u16() == Some(engine_port)
}

#[cfg(target_os = "ios")]
enum ResponseBody {
    InProcess(ps5upload_engine::InProcessResponse),
    Network(frakt::Response),
}

#[cfg(target_os = "ios")]
pub struct Response {
    body: ResponseBody,
    status: StatusCode,
    headers: frakt::http::HeaderMap,
}

#[cfg(target_os = "ios")]
impl Response {
    fn from_in_process(inner: ps5upload_engine::InProcessResponse) -> Self {
        let status =
            StatusCode::from_u16(inner.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut headers = frakt::http::HeaderMap::new();
        for (name, value) in inner.headers() {
            if let (Ok(name), Ok(value)) = (
                frakt::http::HeaderName::from_bytes(name.as_bytes()),
                frakt::http::HeaderValue::from_str(value),
            ) {
                headers.append(name, value);
            }
        }
        Self {
            body: ResponseBody::InProcess(inner),
            status,
            headers,
        }
    }

    fn from_network(inner: frakt::Response) -> Self {
        let status = inner.status();
        let headers = inner.headers().clone();
        Self {
            body: ResponseBody::Network(inner),
            status,
            headers,
        }
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn headers(&self) -> &frakt::http::HeaderMap {
        &self.headers
    }

    pub async fn text(self) -> Result<String, Error> {
        match self.body {
            ResponseBody::InProcess(inner) => {
                String::from_utf8(inner.bytes().await.map_err(Error::Dispatch)?)
                    .map_err(|error| Error::Decode(error.to_string()))
            }
            ResponseBody::Network(inner) => inner.text().await.map_err(Error::from_network),
        }
    }

    pub async fn json<T: serde::de::DeserializeOwned>(self) -> Result<T, Error> {
        match self.body {
            ResponseBody::InProcess(inner) => {
                serde_json::from_slice(&inner.bytes().await.map_err(Error::Dispatch)?)
                    .map_err(|error| Error::Decode(error.to_string()))
            }
            ResponseBody::Network(inner) => inner.json().await.map_err(Error::from_network),
        }
    }

    pub async fn bytes(self) -> Result<Vec<u8>, Error> {
        match self.body {
            ResponseBody::InProcess(inner) => inner.bytes().await.map_err(Error::Dispatch),
            ResponseBody::Network(inner) => inner
                .bytes()
                .await
                .map(|bytes| bytes.to_vec())
                .map_err(Error::from_network),
        }
    }

    pub fn bytes_stream(
        self,
    ) -> std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<Vec<u8>, Error>> + Send + 'static>>
    {
        use futures_util::StreamExt;
        match self.body {
            ResponseBody::InProcess(inner) => Box::pin(
                inner
                    .into_stream()
                    .map(|result| result.map_err(Error::Dispatch)),
            ),
            ResponseBody::Network(inner) => Box::pin(inner.stream().map(|result| {
                result
                    .map(|bytes| bytes.to_vec())
                    .map_err(Error::from_network)
            })),
        }
    }
}

#[cfg(target_os = "ios")]
#[derive(Debug)]
pub enum Error {
    InvalidHeader,
    Serialize(String),
    Dispatch(String),
    Decode(String),
    Timeout,
    Network(frakt::Error),
}

#[cfg(target_os = "ios")]
impl Error {
    fn from_network(error: frakt::Error) -> Self {
        match error {
            frakt::Error::Timeout => Self::Timeout,
            error => Self::Network(error),
        }
    }
}

#[cfg(target_os = "ios")]
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidHeader => f.write_str("invalid HTTP header"),
            Self::Serialize(error) => write!(f, "request JSON serialization failed: {error}"),
            Self::Dispatch(error) => write!(f, "in-process engine request failed: {error}"),
            Self::Decode(error) => write!(f, "engine response decode failed: {error}"),
            Self::Timeout => f.write_str("engine request timed out"),
            Self::Network(error) => write!(f, "{error}"),
        }
    }
}

#[cfg(target_os = "ios")]
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Network(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(target_os = "ios")]
pub type StatusCode = frakt::http::StatusCode;
#[cfg(target_os = "ios")]
pub use frakt::http::header;

#[cfg(target_os = "ios")]
pub fn is_timeout(error: &Error) -> bool {
    matches!(error, Error::Timeout)
}

#[cfg(not(target_os = "ios"))]
pub fn is_timeout(error: &Error) -> bool {
    error.is_timeout()
}

/// The text of an engine error body for a message. The engine sends what used to be a plain-text
/// refusal (a malformed request, a guard) as `{"error": .., "code": ..}`; that reads as its text,
/// as it always did. Any other body stays as it is: the renderer matches tokens in it.
pub fn plain_error_text(body: &str) -> String {
    if let Ok(serde_json::Value::Object(o)) = serde_json::from_str(body) {
        if o.len() == 2 && o.get("code").is_some_and(|c| c.is_string()) {
            if let Some(text) = o.get("error").and_then(|e| e.as_str()) {
                return text.to_string();
            }
        }
    }
    body.to_string()
}

/// `e` followed by each underlying cause. reqwest's Display stops at "error
/// sending request for url (…)", which hides whether the connection was
/// refused, timed out, or was sent to a proxy — the one detail a bug report
/// about an unreachable engine needs.
pub fn error_chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        source = cause.source();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::plain_error_text;

    #[test]
    fn a_normalized_refusal_reads_as_its_text_and_anything_else_stays_raw() {
        assert_eq!(
            plain_error_text(r#"{"error":"Missing field `path`","code":"unprocessable_entity"}"#),
            "Missing field `path`"
        );
        for raw in [
            "plain text",
            "",
            r#"{"error":"x"}"#,
            r#"{"error":"x","reason":"console_rest_mode"}"#,
            r#"{"error":"x","code":"a","reason":"b"}"#,
        ] {
            assert_eq!(plain_error_text(raw), raw);
        }
    }
}
