//! HTTP client pieces shared by the desktop sidecar (`engine.rs`) and the
//! mobile in-process engine (`engine_mobile.rs`): the command proxies in
//! `commands/` call these whichever of the two is compiled in.

/// The engine is local, so desktop requests must bypass environment proxies.
/// On iOS use Apple's NSURLSession transport. iOS release-mode apps have
/// reported errno 65 from raw-socket HTTP clients while system HTTP works;
/// NSURLSession was used as a workaround in a closely related report. The
/// PS5Upload failure is to loopback, so this remains a targeted mitigation
/// until it is confirmed on a device.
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

/// iOS engine transport backed by NSURLSession through Frakt's Foundation backend.
#[cfg(target_os = "ios")]
pub struct ClientBuilder(frakt::ClientBuilder);

#[cfg(target_os = "ios")]
impl ClientBuilder {
    pub fn timeout(self, timeout: std::time::Duration) -> Self {
        Self(self.0.timeout(timeout))
    }

    pub fn connect_timeout(self, timeout: std::time::Duration) -> Self {
        Self(self.0.connect_timeout(timeout))
    }

    pub fn build(self) -> Result<Client, Error> {
        self.0.build().map(|inner| Client { inner })
    }
}

#[cfg(target_os = "ios")]
pub fn engine_client_builder() -> ClientBuilder {
    ClientBuilder(frakt::Client::builder())
}

#[cfg(target_os = "ios")]
pub struct Client {
    inner: frakt::Client,
}

#[cfg(target_os = "ios")]
impl Client {
    pub fn get(&self, url: impl AsRef<str>) -> RequestBuilder {
        RequestBuilder {
            inner: self.inner.get(url.as_ref()),
        }
    }

    pub fn post(&self, url: impl AsRef<str>) -> RequestBuilder {
        RequestBuilder {
            inner: self.inner.post(url.as_ref()),
        }
    }

    pub fn put(&self, url: impl AsRef<str>) -> RequestBuilder {
        RequestBuilder {
            inner: self.inner.put(url.as_ref()),
        }
    }

    pub fn delete(&self, url: impl AsRef<str>) -> RequestBuilder {
        RequestBuilder {
            inner: self.inner.delete(url.as_ref()),
        }
    }
}

#[cfg(target_os = "ios")]
pub struct RequestBuilder {
    inner: Result<frakt::RequestBuilder, Error>,
}

#[cfg(target_os = "ios")]
impl RequestBuilder {
    pub fn header(
        mut self,
        name: impl TryInto<frakt::http::HeaderName>,
        value: impl Into<String>,
    ) -> Self {
        self.inner = self.inner.and_then(|request| request.header(name, value));
        self
    }

    pub fn json(mut self, value: impl serde::Serialize) -> Self {
        self.inner = self.inner.and_then(|request| request.json(value));
        self
    }

    pub fn body(mut self, body: impl Into<frakt::Body>) -> Self {
        self.inner = self.inner.map(|request| request.body(body));
        self
    }

    pub fn timeout(mut self, timeout: std::time::Duration) -> Self {
        self.inner = self.inner.map(|request| request.timeout(timeout));
        self
    }

    pub async fn send(self) -> Result<Response, Error> {
        // reqwest exposes HTTP error statuses as ordinary responses by
        // default; Frakt opts into errors by default. Keep the engine API's
        // existing status/body handling consistent with reqwest.
        self.inner?
            .error_for_status(false)
            .send()
            .await
            .map(|inner| Response { inner })
    }
}

#[cfg(target_os = "ios")]
pub struct Response {
    inner: frakt::Response,
}

#[cfg(target_os = "ios")]
impl Response {
    pub fn status(&self) -> StatusCode {
        self.inner.status()
    }

    pub fn headers(&self) -> &frakt::http::HeaderMap {
        self.inner.headers()
    }

    pub async fn text(self) -> Result<String, Error> {
        self.inner.text().await
    }

    pub async fn json<T: serde::de::DeserializeOwned>(self) -> Result<T, Error> {
        self.inner.json().await
    }

    pub async fn bytes(self) -> Result<Vec<u8>, Error> {
        self.inner.bytes().await.map(|bytes| bytes.to_vec())
    }

    pub fn bytes_stream(self) -> frakt::ResponseStream {
        self.inner.stream()
    }
}

#[cfg(target_os = "ios")]
pub use frakt::Error;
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
