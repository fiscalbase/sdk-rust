use crate::models::Problem;
use reqwest::{
    Method, RequestBuilder, StatusCode, Url,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER},
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::time::{Duration, SystemTime};
use thiserror::Error;

#[cfg(test)]
mod tests;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub struct Response<T> {
    pub data: T,
    pub status: StatusCode,
    pub request_id: Option<String>,
    pub headers: HeaderMap,
}

#[derive(Debug, Error)]
#[error("Fiscalbase HTTP {status}: {message}")]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
    pub request_id: Option<String>,
    pub problem: Option<Problem>,
    /// Original response, including non-JSON intermediary failures.
    pub body: Vec<u8>,
    pub retry_after: Option<Duration>,
}

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    #[error("{0}")]
    Api(#[from] Box<ApiError>),
    #[error("invalid request: {0}")]
    InvalidRequest(&'static str),
    #[error("failed to encode request")]
    Encode(#[from] serde_json::Error),
    #[error("transport failed: {source}")]
    Transport {
        #[source]
        source: reqwest::Error,
        request_id: Option<String>,
    },
    #[error("operation timed out")]
    Timeout { request_id: Option<String> },
    #[error("invalid response: {message}")]
    Decode {
        status: StatusCode,
        request_id: Option<String>,
        message: String,
    },
    #[error("document list returned a repeated cursor")]
    RepeatedCursor,
}

impl Error {
    pub fn request_id(&self) -> Option<&str> {
        match self {
            Self::Api(e) => e.request_id.as_deref(),
            Self::Decode { request_id, .. }
            | Self::Transport { request_id, .. }
            | Self::Timeout { request_id } => request_id.as_deref(),
            _ => None,
        }
    }

    fn retryable(&self) -> bool {
        match self {
            Self::Api(e) => {
                matches!(e.status.as_u16(), 429 | 500 | 502 | 503 | 504)
                    || (e.status == StatusCode::CONFLICT
                        && e.problem.as_ref().is_some_and(|p| {
                            p.r#type == "idempotency_key_in_progress"
                                || p.code.as_deref() == Some("idempotency_key_in_progress")
                        }))
            }
            Self::Transport { source, .. } => {
                source.is_connect()
                    || source.is_body()
                    || source.is_request()
                    || source.is_timeout()
                    // reqwest classifies a truncated response body as a decode error.
                    // JSON and UTF-8 decoding happen separately after the bytes arrive.
                    || source.is_decode()
            }
            _ => false,
        }
    }
}

#[derive(Clone)]
pub struct Fiscalbase {
    pub(crate) http: reqwest::Client,
    base: Url,
    timeout: Duration,
    retries: u32,
}

pub struct ClientBuilder {
    key: String,
    timeout: Duration,
    retries: u32,
}

impl ClientBuilder {
    pub fn timeout(mut self, total: Duration) -> Self {
        self.timeout = total;
        self
    }

    pub fn max_retries(mut self, retries: u32) -> Self {
        self.retries = retries;
        self
    }

    pub fn build(self) -> Result<Fiscalbase> {
        let host = if self.key.starts_with("fb_sandbox_") {
            "https://api-sandbox.fiscalbase.io"
        } else if self.key.starts_with("fb_live_") || self.key.starts_with("fb_test_") {
            "https://api.fiscalbase.io"
        } else {
            return Err(Error::InvalidRequest("unknown API key prefix"));
        };
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", self.key))
            .map_err(|_| Error::InvalidRequest("invalid API key"))?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, auth);
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .user_agent(concat!("fiscalbase-rust/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|source| transport(source, None))?;
        Ok(Fiscalbase {
            http,
            base: Url::parse(host).expect("constant origin"),
            timeout: self.timeout,
            retries: self.retries,
        })
    }
}

impl Fiscalbase {
    pub fn new(key: impl Into<String>) -> Result<Self> {
        Self::builder(key).build()
    }

    pub fn builder(key: impl Into<String>) -> ClientBuilder {
        ClientBuilder {
            key: key.into(),
            timeout: Duration::from_secs(30),
            retries: 2,
        }
    }

    pub(crate) fn url(&self, segments: &[&str]) -> Result<Url> {
        if segments.iter().any(|s| matches!(*s, "" | "." | "..")) {
            return Err(Error::InvalidRequest("empty or relative path segment"));
        }
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("HTTP origin")
            .extend(segments);
        Ok(url)
    }

    pub(crate) async fn json<T: DeserializeOwned>(
        &self,
        req: RequestBuilder,
    ) -> Result<Response<T>> {
        self.execute(req, async |r| {
            let response = read_bytes(r).await?;
            response.decode(|b| serde_json::from_slice(&b))
        })
        .await
    }

    pub(crate) async fn text(&self, req: RequestBuilder) -> Result<Response<String>> {
        self.execute(req, async |r| {
            read_bytes(r).await?.decode(String::from_utf8)
        })
        .await
    }

    pub(crate) async fn bytes(&self, req: RequestBuilder) -> Result<Response<Vec<u8>>> {
        self.execute(req, read_bytes).await
    }

    pub(crate) async fn empty(&self, req: RequestBuilder) -> Result<Response<()>> {
        self.execute(req, async |r| Ok(wrap(r, |_| ()))).await
    }

    pub(crate) async fn stream(&self, req: RequestBuilder) -> Result<Response<reqwest::Response>> {
        self.execute(req, async |r| Ok(wrap(r, |r| r))).await
    }

    async fn execute<T, F, Fut>(&self, req: RequestBuilder, read: F) -> Result<Response<T>>
    where
        F: Fn(reqwest::Response) -> Fut,
        Fut: Future<Output = Result<Response<T>>>,
    {
        let mut req = req.build().map_err(|source| transport(source, None))?;
        let safe = *req.method() == Method::GET
            || (*req.method() == Method::POST
                && req.headers().contains_key("idempotency-key")
                && req
                    .headers()
                    .get(CONTENT_TYPE)
                    .is_some_and(|v| v == "application/json"));
        let mut last_id = None;
        let deadline = tokio::time::Instant::now()
            .checked_add(self.timeout)
            .ok_or(Error::InvalidRequest("timeout is too large"))?;
        let run = async {
            for attempt in 0..=self.retries {
                let next = if safe && attempt < self.retries {
                    req.try_clone()
                } else {
                    None
                };
                let result = match self.http.execute(req).await {
                    Ok(r) => {
                        last_id = request_id(r.headers());
                        if r.status().is_success() {
                            read(r).await
                        } else {
                            Err(http_error(r).await)
                        }
                    }
                    Err(source) => Err(transport(source, None)),
                };
                let err = match result {
                    Err(e) if e.retryable() => e,
                    result => return result,
                };
                let Some(next) = next else { return Err(err) };
                let backoff = Duration::from_millis(200 << attempt.min(4));
                let delay = match &err {
                    Error::Api(api) => api.retry_after.unwrap_or(backoff),
                    _ => backoff,
                };
                if delay >= deadline.saturating_duration_since(tokio::time::Instant::now()) {
                    return Err(err);
                }
                tokio::time::sleep(delay).await;
                req = next;
            }
            unreachable!("every final attempt returns")
        };
        tokio::time::timeout_at(deadline, run)
            .await
            .unwrap_or_else(|_| {
                Err(Error::Timeout {
                    request_id: last_id,
                })
            })
    }
}

fn request_id(headers: &HeaderMap) -> Option<String> {
    Some(headers.get("x-request-id")?.to_str().ok()?.to_owned())
}

fn transport(source: reqwest::Error, request_id: Option<String>) -> Error {
    Error::Transport {
        source: source.without_url(),
        request_id,
    }
}

fn wrap<T>(r: reqwest::Response, f: impl FnOnce(reqwest::Response) -> T) -> Response<T> {
    Response {
        status: r.status(),
        request_id: request_id(r.headers()),
        headers: r.headers().clone(),
        data: f(r),
    }
}

async fn read_bytes(r: reqwest::Response) -> Result<Response<Vec<u8>>> {
    let Response {
        data,
        status,
        headers,
        request_id,
    } = wrap(r, |r| r);
    let bytes = data
        .bytes()
        .await
        .map_err(|e| transport(e, request_id.clone()))?;
    Ok(Response {
        data: bytes.to_vec(),
        status,
        headers,
        request_id,
    })
}

impl Response<Vec<u8>> {
    fn decode<T, E: std::fmt::Display>(
        self,
        f: impl FnOnce(Vec<u8>) -> std::result::Result<T, E>,
    ) -> Result<Response<T>> {
        let Response {
            status,
            headers,
            request_id,
            data,
        } = self;
        let data = f(data).map_err(|e| Error::Decode {
            status,
            request_id: request_id.clone(),
            message: e.to_string(),
        })?;
        Ok(Response {
            status,
            headers,
            request_id,
            data,
        })
    }
}

async fn http_error(r: reqwest::Response) -> Error {
    let status = r.status();
    let header_id = request_id(r.headers());
    let retry_after = r
        .headers()
        .get(RETRY_AFTER)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| {
            s.parse::<u64>().ok().map(Duration::from_secs).or_else(|| {
                Some(
                    httpdate::parse_http_date(s)
                        .ok()?
                        .duration_since(SystemTime::now())
                        .unwrap_or_default(),
                )
            })
        });
    let body = r.bytes().await.unwrap_or_default().to_vec();
    let problem: Option<Problem> = serde_json::from_slice(&body).ok();
    let request_id = header_id.or_else(|| problem.as_ref()?.request_id.clone());
    let message = problem
        .as_ref()
        .map(|p| p.title.clone())
        .unwrap_or_else(|| status.to_string());
    Box::new(ApiError {
        status,
        message,
        problem,
        body,
        request_id,
        retry_after,
    })
    .into()
}

pub(crate) fn key_header(value: &str) -> Result<HeaderValue> {
    if value.trim().is_empty() {
        return Err(Error::InvalidRequest("empty header value"));
    }
    HeaderValue::from_str(value).map_err(|_| Error::InvalidRequest("invalid header value"))
}

pub(crate) fn wire_string(value: &impl Serialize) -> Result<String> {
    scalar(&serde_json::to_value(value)?)
}

fn scalar(v: &Value) -> Result<String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Bool(_) | Value::Number(_) => Ok(v.to_string()),
        _ => Err(Error::InvalidRequest("expected a scalar parameter")),
    }
}

/// OpenAPI form/explode arrays and deepObject maps, preserving repeated query keys.
pub(crate) fn query(url: &mut Url, options: &impl Serialize, names: &[&str]) -> Result<()> {
    let value = serde_json::to_value(options)?;
    for name in names {
        match value.get(name) {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) => {
                for item in items {
                    url.query_pairs_mut().append_pair(name, &scalar(item)?);
                }
            }
            Some(Value::Object(map)) => {
                for (k, v) in map {
                    url.query_pairs_mut()
                        .append_pair(&format!("{name}[{k}]"), &scalar(v)?);
                }
            }
            Some(v) => {
                url.query_pairs_mut().append_pair(name, &scalar(v)?);
            }
        }
    }
    Ok(())
}
