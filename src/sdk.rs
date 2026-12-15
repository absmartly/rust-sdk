use crate::context::Context;
use crate::context_publisher::DefaultContextPublisher;
use crate::models::{ContextData, ContextOptions, PublishParams};
use log::warn;
use reqwest::Client as HttpClient;

#[derive(Debug, Clone)]
pub struct Config {
    pub endpoint: String,
    pub api_key: String,
    pub application: String,
    pub environment: String,
    pub agent: Option<String>,
    pub timeout_ms: Option<u64>,
    pub retries: Option<u32>,
}

impl Config {
    pub fn new(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
        application: impl Into<String>,
        environment: impl Into<String>,
    ) -> Self {
        Self {
            endpoint: endpoint.into(),
            api_key: api_key.into(),
            application: application.into(),
            environment: environment.into(),
            agent: None,
            timeout_ms: Some(3000),
            retries: Some(5),
        }
    }

    pub fn with_agent(mut self, agent: impl Into<String>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    pub fn with_timeout(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }

    pub fn with_retries(mut self, retries: u32) -> Self {
        self.retries = Some(retries);
        self
    }
}

#[derive(Debug, Clone, Default)]
pub struct ClientBuilder {
    endpoint: Option<String>,
    api_key: Option<String>,
    application: Option<String>,
    environment: Option<String>,
    agent: Option<String>,
    timeout_ms: Option<u64>,
    retries: Option<u32>,
    application_version: Option<String>,
    accept_compressed: bool,
}

impl ClientBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }

    pub fn api_key(mut self, api_key: impl Into<String>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    pub fn application(mut self, application: impl Into<String>) -> Self {
        self.application = Some(application.into());
        self
    }

    pub fn environment(mut self, environment: impl Into<String>) -> Self {
        self.environment = Some(environment.into());
        self
    }

    pub fn agent(mut self, agent: impl Into<String>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    pub fn timeout(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }

    pub fn retries(mut self, retries: u32) -> Self {
        self.retries = Some(retries);
        self
    }

    /// The application version sent as `X-Application-Version`, as in the
    /// Java and JavaScript SDKs. The Collector reads the header as a whole
    /// number, so only 1 to 18 ASCII digits are sent as given (after
    /// trimming whitespace); anything else, such as `"2.4.1"`, is sent as
    /// `0`, the value used when no version is set.
    pub fn application_version(mut self, version: impl Into<String>) -> Self {
        self.application_version = Some(version.into());
        self
    }

    /// Ask for a gzip- or Brotli-compressed context (off by default).
    ///
    /// When enabled, the context `GET` (on create and on refresh) sends
    /// `Accept-Encoding: gzip, br`, and the SDK decodes the response itself:
    ///
    /// - The header **replaces** the list reqwest would send on its own, so an
    ///   endpoint that serves only deflate or zstd may refuse the request.
    /// - A compressed context may decode to at most 64 MiB per coding; a
    ///   larger one fails. A response without `Content-Encoding` (or with
    ///   `identity`) is read as before, without that limit.
    /// - A response with any other coding, a malformed stream, or bytes after
    ///   the end of a Brotli stream fails. Such failures are
    ///   [`Error::HttpError`] with `is_decode()` true; the reason is in the
    ///   error's source and in a `warn` log.
    /// - The publish `PUT` is not affected.
    ///
    /// reqwest's own gzip, Brotli and deflate decoding is turned off for
    /// these requests even when the application enables those reqwest
    /// features. reqwest 0.12.0 cannot turn off zstd, so with its `zstd`
    /// feature enabled, a zstd response the SDK did not ask for is decoded
    /// by reqwest.
    ///
    /// When disabled, requests and responses are handled exactly as in 0.3.0.
    pub fn accept_compressed(mut self, enabled: bool) -> Self {
        self.accept_compressed = enabled;
        self
    }

    pub fn build(self) -> Result<Client, Error> {
        let endpoint = self
            .endpoint
            .ok_or_else(|| Error::ConfigError("endpoint is required".to_string()))?;
        let api_key = self
            .api_key
            .ok_or_else(|| Error::ConfigError("api_key is required".to_string()))?;
        let application = self
            .application
            .ok_or_else(|| Error::ConfigError("application is required".to_string()))?;
        let environment = self
            .environment
            .ok_or_else(|| Error::ConfigError("environment is required".to_string()))?;

        if endpoint.is_empty() {
            return Err(Error::ConfigError("endpoint cannot be empty".to_string()));
        }
        if api_key.is_empty() {
            return Err(Error::ConfigError("api_key cannot be empty".to_string()));
        }
        if application.is_empty() {
            return Err(Error::ConfigError(
                "application cannot be empty".to_string(),
            ));
        }
        if environment.is_empty() {
            return Err(Error::ConfigError(
                "environment cannot be empty".to_string(),
            ));
        }

        let config = Config {
            endpoint,
            api_key,
            application,
            environment,
            agent: self.agent,
            timeout_ms: Some(self.timeout_ms.unwrap_or(3000)),
            retries: Some(self.retries.unwrap_or(5)),
        };

        let client = client_builder(config.timeout_ms.unwrap_or(3000)).build()?;
        let fetch_client = if self.accept_compressed {
            Some(compressed_client_builder(config.timeout_ms.unwrap_or(3000)).build()?)
        } else {
            None
        };

        let application_version =
            application_version_header(self.application_version.as_deref().unwrap_or("0"));
        Ok(Client {
            config,
            client,
            fetch_client,
            application_version,
        })
    }
}

pub struct Client {
    config: Config,
    client: HttpClient,
    /// The context `GET` client when compression is enabled
    /// ([`ClientBuilder::accept_compressed`]); `None` fetches with `client`.
    fetch_client: Option<HttpClient>,
    /// The `X-Application-Version` header value, already validated.
    application_version: String,
}

/// Whitespace as JavaScript's `String.prototype.trim` strips it (WhiteSpace
/// and LineTerminator): Rust's `char::is_whitespace` differs on U+0085 (not
/// JS whitespace) and U+FEFF (JS whitespace).
fn is_js_whitespace(c: char) -> bool {
    c != '\u{85}' && (c.is_whitespace() || c == '\u{feff}')
}

/// The `X-Application-Version` value for a configured version: 1 to 18 ASCII
/// digits (after trimming whitespace as JavaScript does) are sent as given, anything else as
/// `0`, as in java-sdk `Client.applicationVersionHeader` and javascript-sdk
/// `applicationVersionHeader`. The Collector parses the header as a 64-bit
/// integer and rejects the request otherwise.
pub(crate) fn application_version_header(version: &str) -> String {
    let version = version.trim_matches(is_js_whitespace);
    if (1..=18).contains(&version.len()) && version.bytes().all(|b| b.is_ascii_digit()) {
        version.to_string()
    } else {
        "0".to_string()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("HTTP request failed: {0}")]
    HttpError(#[from] reqwest::Error),
    #[error("Invalid configuration: {0}")]
    ConfigError(String),
    #[error("Request timed out after {0}ms")]
    Timeout(u64),
    #[error("HTTP request failed with status {0}")]
    HttpStatus(u16),
}

/// The SDK name, e.g. `absmartly-rust-sdk`.
pub const SDK_NAME: &str = "absmartly-rust-sdk";
/// The SDK version, the crate version from `Cargo.toml`.
pub const SDK_VERSION: &str = env!("CARGO_PKG_VERSION");
/// The value sent as the `X-Agent` header: `<name>/<version>`, e.g.
/// `absmartly-rust-sdk/1.2.3`.
pub const SDK_AGENT: &str = concat!("absmartly-rust-sdk/", env!("CARGO_PKG_VERSION"));
const RETRY_DELAY_MS: u64 = 50;

/// Delay before retry number `tries + 1`: `2^tries * 50ms` (exponent capped
/// at 10), as in the JS SDK client, without its jitter.
fn retry_delay_ms(tries: u32) -> u64 {
    (1u64 << tries.min(10)) * RETRY_DELAY_MS
}

/// Up to half the base retry delay, so clients that failed together do not
/// retry together.
fn retry_jitter_ms() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    u64::from(nanos) % (RETRY_DELAY_MS / 2 + 1)
}

/// Send the request built by `build`, retrying like the JS SDK client: a
/// network error or 5xx is retried up to `config.retries` more times with
/// exponential backoff, a 4xx fails at once, and the whole exchange (all
/// attempts and waits) is bounded by `config.timeout_ms` (0 = no deadline).
pub(crate) async fn send_with_retry<F>(
    config: &Config,
    build: F,
) -> Result<reqwest::Response, Error>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    let retries = config.retries.unwrap_or(5);
    let timeout_ms = config.timeout_ms.unwrap_or(3000);
    let attempts = async {
        let mut tries = 0u32;
        let mut waited = 0u64;
        loop {
            let error = match build().send().await {
                Ok(resp) if resp.status().is_success() => return Ok(resp),
                Ok(resp) => {
                    let bail = !resp.status().is_server_error();
                    let status = resp.status().as_u16();
                    let error = match resp.error_for_status() {
                        Err(e) => Error::HttpError(e),
                        Ok(_) => Error::HttpStatus(status),
                    };
                    if bail {
                        return Err(error);
                    }
                    error
                }
                Err(e) => Error::HttpError(e),
            };
            if tries >= retries {
                return Err(error);
            }
            let mut delay = retry_delay_ms(tries) + retry_jitter_ms();
            if timeout_ms > 0 {
                if waited >= timeout_ms {
                    return Err(error);
                }
                delay = delay.min(timeout_ms - waited);
            }
            warn!("Request failed, retrying in {}ms: {}", delay, error);
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            waited += delay;
            tries += 1;
        }
    };
    if timeout_ms == 0 {
        return attempts.await;
    }
    tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), attempts)
        .await
        .unwrap_or(Err(Error::Timeout(timeout_ms)))
}

/// Add the headers the JS SDK client sends on every request: `X-API-Key`,
/// `X-Agent` ([`SDK_AGENT`], `absmartly-rust-sdk/<version>`), `X-Environment`,
/// `X-Application`, `X-Application-Version`, `Content-Type`, plus
/// `User-Agent` when an agent is configured.
fn with_headers(
    request: reqwest::RequestBuilder,
    config: &Config,
    application_version: &str,
) -> reqwest::RequestBuilder {
    let mut request = request
        .header("Content-Type", "application/json")
        .header("X-API-Key", &config.api_key)
        .header("X-Agent", SDK_AGENT)
        .header("X-Application-Version", application_version);
    if !config.application.is_empty() {
        request = request.header("X-Application", &config.application);
    }
    if !config.environment.is_empty() {
        request = request.header("X-Environment", &config.environment);
    }
    if let Some(ref agent) = config.agent {
        request = request.header("User-Agent", agent);
    }
    request
}

fn context_url(config: &Config) -> String {
    format!(
        "{}/context?application={}&environment={}",
        config.endpoint.trim_end_matches('/'),
        urlencoding::encode(&config.application),
        urlencoding::encode(&config.environment)
    )
}

/// `GET {endpoint}/context`, with the JS SDK client's headers and retries.
pub(crate) async fn fetch_context(
    client: &HttpClient,
    config: &Config,
    application_version: &str,
) -> Result<ContextData, Error> {
    let url = context_url(config);
    let resp = send_with_retry(config, || {
        with_headers(client.get(&url), config, application_version)
    })
    .await?;
    Ok(resp.json().await?)
}

/// The codings [`fetch_compressed_context`] asks for and decodes.
const CONTEXT_ACCEPT_ENCODING: &str = "gzip, br";

/// [`fetch_context`], asking for a gzip or br body and decoding it, as
/// [`ClientBuilder::accept_compressed`] describes. `client` must not decode
/// gzip, br or deflate itself ([`compressed_client_builder`]).
pub(crate) async fn fetch_compressed_context(
    client: &HttpClient,
    config: &Config,
    application_version: &str,
) -> Result<ContextData, Error> {
    let url = context_url(config);
    let resp = send_with_retry(config, || {
        with_headers(client.get(&url), config, application_version)
            .header(reqwest::header::ACCEPT_ENCODING, CONTEXT_ACCEPT_ENCODING)
    })
    .await?;
    // Several header lines form one list, in order (RFC 9110 5.3).
    let codings = resp
        .headers()
        .get_all(reqwest::header::CONTENT_ENCODING)
        .iter()
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
        .collect::<Vec<_>>()
        .join(", ");
    if codings.is_empty() {
        return Ok(resp.json().await?);
    }
    let body = resp.bytes().await?;
    let body = match decode_body(&codings, &body) {
        Ok(Some(decoded)) => decoded.into(),
        Ok(None) => body,
        Err(e) => {
            let reason = format!("context body with Content-Encoding {:?}: {}", codings, e);
            warn!("Could not decode the {}", reason);
            return Err(rejected_body(reason).await);
        }
    };
    // Through reqwest's own JSON decoding, so a body that is not context
    // JSON fails with the same `Error::HttpError` as an unencoded one.
    Ok(reqwest::Response::from(http::Response::new(body))
        .json()
        .await?)
}

/// Fails to deserialize from any JSON value, with `.0` as the message, so
/// reqwest reports the body as one it cannot decode.
struct RejectedBody(std::convert::Infallible);

impl<'de> serde::Deserialize<'de> for RejectedBody {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let reason = String::deserialize(deserializer)?;
        Err(serde::de::Error::custom(reason))
    }
}

/// The `Error::HttpError` (`is_decode()`) for a body that could not be
/// decoded, with `reason` as the message of its source's source. reqwest has
/// no public constructor for its errors, and `Error` cannot gain a variant
/// without breaking exhaustive matches, so the error is produced by
/// reqwest's own decoding.
async fn rejected_body(reason: String) -> Error {
    let body = serde_json::Value::String(reason).to_string();
    match reqwest::Response::from(http::Response::new(body))
        .json::<RejectedBody>()
        .await
    {
        Err(e) => Error::HttpError(e),
        Ok(RejectedBody(never)) => match never {},
    }
}

/// The most bytes a compressed context body may decode to, per coding, as
/// in the Java SDK.
const MAX_DECODED_LENGTH: u64 = 64 * 1024 * 1024;

/// Undo the `Content-Encoding` list `codings` (applied in order, so undone
/// last first). `identity` is a no-op; any other coding than gzip
/// (`x-gzip`) and br, a malformed stage, or a stage over
/// [`MAX_DECODED_LENGTH`] is an error.
fn decode_body(codings: &str, body: &[u8]) -> std::io::Result<Option<Vec<u8>>> {
    decode_body_limited(codings, body, MAX_DECODED_LENGTH)
}

fn decode_body_limited(codings: &str, body: &[u8], limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    let mut body = std::borrow::Cow::Borrowed(body);
    for coding in codings.rsplit(',').map(str::trim) {
        if let Some(decoded) = decode_stage(coding, &body, limit)? {
            if decoded.len() as u64 > limit {
                return Err(invalid_data(format!(
                    "decoded body exceeds {} bytes",
                    limit
                )));
            }
            body = std::borrow::Cow::Owned(decoded);
        }
    }
    Ok(match body {
        std::borrow::Cow::Owned(decoded) => Some(decoded),
        std::borrow::Cow::Borrowed(_) => None,
    })
}

/// Undo one coding, reading at most `limit + 1` decoded bytes (one past
/// `limit` tells a body of exactly `limit` from more, and a decompression
/// bomb is never inflated further). `None` for `identity`.
fn decode_stage(coding: &str, input: &[u8], limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read;
    if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip") {
        let mut out = Vec::new();
        flate2::read::MultiGzDecoder::new(input)
            .take(limit + 1)
            .read_to_end(&mut out)?;
        Ok(Some(out))
    } else if coding.eq_ignore_ascii_case("br") {
        decode_br(input, limit).map(Some)
    } else if coding.is_empty() || coding.eq_ignore_ascii_case("identity") {
        Ok(None)
    } else {
        Err(invalid_data(format!(
            "unsupported Content-Encoding {:?}",
            coding
        )))
    }
}

/// Decode one complete br stream that is the whole of `input`, up to
/// `limit + 1` bytes. Bytes after the end of the stream, or input that
/// ends before it, are errors (`brotli_decompressor::Decompressor` can
/// return the decoded prefix in both cases).
fn decode_br(input: &[u8], limit: u64) -> std::io::Result<Vec<u8>> {
    use brotli_decompressor::{BrotliDecompressStream, BrotliResult, BrotliState, StandardAlloc};
    let cap = usize::try_from(limit.saturating_add(1)).unwrap_or(usize::MAX);
    let mut state = BrotliState::new_strict(
        StandardAlloc::default(),
        StandardAlloc::default(),
        StandardAlloc::default(),
    );
    let (mut available_in, mut input_offset, mut total_out) = (input.len(), 0, 0);
    let mut chunk = [0u8; 4096];
    let mut out = Vec::new();
    loop {
        let room = chunk.len().min(cap - out.len());
        let (mut available_out, mut output_offset) = (room, 0);
        let result = BrotliDecompressStream(
            &mut available_in,
            &mut input_offset,
            input,
            &mut available_out,
            &mut output_offset,
            &mut chunk[..room],
            &mut total_out,
            &mut state,
        );
        out.extend_from_slice(&chunk[..output_offset]);
        if out.len() >= cap {
            // Past the limit: the caller rejects the stage, as for gzip.
            return Ok(out);
        }
        match result {
            BrotliResult::ResultSuccess if available_in == 0 => return Ok(out),
            BrotliResult::ResultSuccess => {
                return Err(invalid_data("bytes after the end of the br stream"))
            }
            BrotliResult::NeedsMoreOutput => {}
            BrotliResult::NeedsMoreInput => return Err(invalid_data("incomplete br stream")),
            BrotliResult::ResultFailure => return Err(invalid_data("invalid br stream")),
        }
    }
}

fn invalid_data(message: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message.into())
}

impl Client {
    pub fn builder() -> ClientBuilder {
        ClientBuilder::new()
    }

    /// Build an SDK from an [`Config`]; unset `timeout_ms` and `retries`
    /// use the defaults (3000ms, 5 retries).
    pub fn from_config(config: Config) -> Result<Self, Error> {
        let mut builder = Self::builder()
            .endpoint(config.endpoint)
            .api_key(config.api_key)
            .application(config.application)
            .environment(config.environment);
        if let Some(agent) = config.agent {
            builder = builder.agent(agent);
        }
        if let Some(timeout_ms) = config.timeout_ms {
            builder = builder.timeout(timeout_ms);
        }
        if let Some(retries) = config.retries {
            builder = builder.retries(retries);
        }
        builder.build()
    }

    pub fn new(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
        application: impl Into<String>,
        environment: impl Into<String>,
    ) -> Result<Self, Error> {
        Self::builder()
            .endpoint(endpoint)
            .api_key(api_key)
            .application(application)
            .environment(environment)
            .build()
    }

    /// Fetch context data and create a ready context.
    ///
    /// Returns `Err` when the data cannot be fetched. Use
    /// [`Client::create_context_or_failed`] to get a failed context instead,
    /// with the cause in [`Context::ready_error`] and an `error` event.
    pub async fn create_context<I, K, V>(
        &self,
        units: I,
        options: Option<ContextOptions>,
    ) -> Result<Context, Error>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<serde_json::Value>,
    {
        let units_vec = collect_units(units);
        validate_units(&units_vec).map_err(Error::ConfigError)?;
        let data = self.fetch_context_data().await?;
        Ok(self.build_context(units_vec, Ok(data), options))
    }

    /// Fetch context data and always return a context.
    ///
    /// When the fetch succeeds the context is ready and emits `ready`. When it
    /// fails the context is failed: `is_failed()` is `true`, `ready_error()`
    /// holds the cause, and the event logger receives an `error` event.
    pub async fn create_context_or_failed<I, K, V>(
        &self,
        units: I,
        options: Option<ContextOptions>,
    ) -> Context
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<serde_json::Value>,
    {
        let units_vec = collect_units(units);
        // Invalid units are reported as such, before any network I/O.
        let data = match validate_units(&units_vec) {
            Err(e) => Err(e),
            Ok(()) => self.fetch_context_data().await.map_err(|e| e.to_string()),
        };
        self.build_context(units_vec, data, options)
    }

    async fn fetch_context_data(&self) -> Result<ContextData, Error> {
        match &self.fetch_client {
            Some(client) => {
                fetch_compressed_context(client, &self.config, &self.application_version).await
            }
            None => fetch_context(&self.client, &self.config, &self.application_version).await,
        }
    }

    pub fn create_context_with<I, K, V>(
        &self,
        units: I,
        data: ContextData,
        options: Option<ContextOptions>,
    ) -> Context
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<serde_json::Value>,
    {
        self.build_context(collect_units(units), Ok(data), options)
    }

    fn build_context(
        &self,
        units: Vec<(String, serde_json::Value)>,
        data: Result<ContextData, String>,
        options: Option<ContextOptions>,
    ) -> Context {
        let mut context = Context::new_loading_with_options(options.unwrap_or_default());
        context.set_system_attributes(
            Some(&self.config.application),
            Some(&self.config.environment),
        );
        // An invalid unit must not yield a usable context with a partial
        // identity: the context is failed instead, with the cause attached.
        let mut data = data;
        for (unit_type, uid) in units {
            if let Err(e) = context.set_unit(&unit_type, uid) {
                warn!("Failed to set unit '{}': {}", unit_type, e);
                data = Err(format!("Invalid unit '{}': {}", unit_type, e));
            }
        }

        context.set_publisher(Box::new(DefaultContextPublisher::from_config(
            self.config.clone(),
            self.application_version.clone(),
        )));

        let config = self.config.clone();
        let application_version = self.application_version.clone();
        let compressed = self.fetch_client.is_some();
        context.set_data_fetcher(Box::new(move || {
            run_blocking(async {
                let timeout_ms = config.timeout_ms.unwrap_or(3000);
                let fetched = if compressed {
                    let client = compressed_client_builder(timeout_ms)
                        .build()
                        .map_err(|e| format!("Failed to build HTTP client: {}", e))?;
                    fetch_compressed_context(&client, &config, &application_version).await
                } else {
                    let client = blocking_client(timeout_ms)?;
                    fetch_context(&client, &config, &application_version).await
                };
                fetched.map_err(|e| format!("Refresh fetch failed: {}", e))
            })?
        }));

        // Resolve last, so the `ready`/`error` event reaches the logger only
        // after units, publisher and fetcher are in place.
        match data {
            Ok(data) => context.become_ready(data),
            Err(error) => context.become_failed_with_error(error),
        }

        context
    }

    pub async fn publish(&self, params: &PublishParams) -> Result<(), Error> {
        send_publish(
            &self.client,
            &self.config,
            &self.application_version,
            params,
        )
        .await
    }
}

/// Run `fut` to completion from synchronous code on any kind of tokio runtime
/// (current-thread, multi-thread, or none) without panicking or deadlocking.
/// The future runs on a dedicated thread with its own runtime, so the caller's
/// runtime is never asked to block.
pub(crate) fn run_blocking<T, F>(fut: F) -> Result<T, String>
where
    T: Send,
    F: std::future::Future<Output = T> + Send,
{
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| format!("Failed to start runtime: {}", e))
                    .map(|rt| rt.block_on(fut))
            })
            .join()
            .map_err(|_| "Blocking task panicked".to_string())?
    })
}

/// A client for use inside [`run_blocking`]; a client created on another
/// runtime must not be reused because its pooled connections belong to it.
pub(crate) fn blocking_client(timeout_ms: u64) -> Result<HttpClient, String> {
    client_builder(timeout_ms)
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e))
}

fn client_builder(timeout_ms: u64) -> reqwest::ClientBuilder {
    let builder = HttpClient::builder();
    if timeout_ms == 0 {
        builder
    } else {
        builder.timeout(std::time::Duration::from_millis(timeout_ms))
    }
}

/// [`client_builder`] without reqwest's gzip, Brotli and deflate decoding,
/// which an application may enable through Cargo feature unification: with
/// [`ClientBuilder::accept_compressed`] the SDK decodes the context itself.
fn compressed_client_builder(timeout_ms: u64) -> reqwest::ClientBuilder {
    client_builder(timeout_ms)
        .no_gzip()
        .no_brotli()
        .no_deflate()
}

/// Check units the way `Context::set_unit` does (blank or conflicting values).
fn validate_units(units: &[(String, serde_json::Value)]) -> Result<(), String> {
    let mut probe = Context::new_loading_with_options(ContextOptions::default());
    for (unit_type, uid) in units {
        probe
            .set_unit(unit_type, uid.clone())
            .map_err(|e| format!("Invalid unit '{}': {}", unit_type, e))?;
    }
    Ok(())
}

fn collect_units<I, K, V>(units: I) -> Vec<(String, serde_json::Value)>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<String>,
    V: Into<serde_json::Value>,
{
    units
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect()
}

/// Send `PUT {endpoint}/context` with the JS SDK client's headers and
/// retries. Shared by [`Client::publish`] and the `DefaultContextPublisher`,
/// so both send the same request.
pub(crate) async fn send_publish(
    client: &HttpClient,
    config: &Config,
    application_version: &str,
    params: &PublishParams,
) -> Result<(), Error> {
    let url = format!("{}/context", config.endpoint.trim_end_matches('/'));
    send_with_retry(config, || {
        with_headers(client.put(&url), config, application_version).json(params)
    })
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_version_header_sends_only_whole_numbers_of_1_to_18_digits() {
        for (version, sent) in [
            ("0", "0"),
            ("7", "7"),
            ("1234", "1234"),
            ("007", "007"),
            ("  99\t", "99"),
            ("123456789012345678", "123456789012345678"),
            ("1234567890123456789", "0"),
            ("", "0"),
            ("   ", "0"),
            ("2.4.1", "0"),
            ("1e3", "0"),
            ("-1", "0"),
            ("+1", "0"),
            ("1 2", "0"),
            ("v1", "0"),
            ("\u{0663}", "0"),
            // Trimmed as JavaScript's String.prototype.trim does.
            ("\u{feff}12", "12"),
            ("12\u{85}", "0"),
            ("\u{a0}12\u{2028}", "12"),
            ("\u{3000}12\r\n", "12"),
        ] {
            assert_eq!(application_version_header(version), sent, "{:?}", version);
        }
    }
    use std::collections::HashMap;

    #[test]
    fn test_sdk_agent_is_name_slash_crate_version() {
        assert_eq!(SDK_NAME, "absmartly-rust-sdk");
        assert_eq!(SDK_VERSION, env!("CARGO_PKG_VERSION"));
        assert_eq!(SDK_AGENT, format!("{}/{}", SDK_NAME, SDK_VERSION));
    }

    fn make_context_data() -> ContextData {
        ContextData {
            experiments: vec![],
            holdouts: vec![],
        }
    }

    #[test]
    fn test_sdk_config_validation() {
        assert!(Client::builder()
            .api_key("key")
            .application("app")
            .environment("env")
            .build()
            .is_err());

        assert!(Client::builder()
            .endpoint("endpoint")
            .application("app")
            .environment("env")
            .build()
            .is_err());

        assert!(Client::builder()
            .endpoint("endpoint")
            .api_key("key")
            .environment("env")
            .build()
            .is_err());

        assert!(Client::builder()
            .endpoint("endpoint")
            .api_key("key")
            .application("app")
            .build()
            .is_err());

        assert!(Client::builder()
            .endpoint("endpoint")
            .api_key("key")
            .application("app")
            .environment("env")
            .build()
            .is_ok());
    }

    #[test]
    fn test_builder_pattern() {
        let sdk = Client::builder()
            .endpoint("https://test.absmartly.io/v1")
            .api_key("test-api-key")
            .application("test-app")
            .environment("development")
            .timeout(5000)
            .retries(3)
            .agent("my-agent")
            .build();

        assert!(sdk.is_ok());
        let sdk = sdk.unwrap();
        assert_eq!(sdk.config.endpoint, "https://test.absmartly.io/v1");
        assert_eq!(sdk.config.api_key, "test-api-key");
        assert_eq!(sdk.config.application, "test-app");
        assert_eq!(sdk.config.environment, "development");
        assert_eq!(sdk.config.timeout_ms, Some(5000));
        assert_eq!(sdk.config.retries, Some(3));
        assert_eq!(sdk.config.agent, Some("my-agent".to_string()));
    }

    #[test]
    fn test_create_context_with_array_of_tuples() {
        let sdk = Client::new(
            "https://test.absmartly.io/v1",
            "test-api-key",
            "test-app",
            "development",
        )
        .unwrap();
        let data = make_context_data();

        let context = sdk.create_context_with(
            [("session_id", "user123"), ("device_id", "device456")],
            data,
            None,
        );

        assert_eq!(
            context.get_unit("session_id"),
            Some(&serde_json::json!("user123"))
        );
        assert_eq!(
            context.get_unit("device_id"),
            Some(&serde_json::json!("device456"))
        );
    }

    #[test]
    fn test_create_context_with_vec_of_tuples() {
        let sdk = Client::new(
            "https://test.absmartly.io/v1",
            "test-api-key",
            "test-app",
            "development",
        )
        .unwrap();
        let data = make_context_data();

        let units = vec![
            ("session_id".to_string(), "user123".to_string()),
            ("device_id".to_string(), "device456".to_string()),
        ];

        let context = sdk.create_context_with(units, data, None);

        assert_eq!(
            context.get_unit("session_id"),
            Some(&serde_json::json!("user123"))
        );
        assert_eq!(
            context.get_unit("device_id"),
            Some(&serde_json::json!("device456"))
        );
    }

    #[test]
    fn test_create_context_with_hashmap() {
        let sdk = Client::new(
            "https://test.absmartly.io/v1",
            "test-api-key",
            "test-app",
            "development",
        )
        .unwrap();
        let data = make_context_data();

        let mut units = HashMap::new();
        units.insert("session_id".to_string(), "user123".to_string());
        units.insert("device_id".to_string(), "device456".to_string());

        let context = sdk.create_context_with(units, data, None);

        assert_eq!(
            context.get_unit("session_id"),
            Some(&serde_json::json!("user123"))
        );
        assert_eq!(
            context.get_unit("device_id"),
            Some(&serde_json::json!("device456"))
        );
    }

    #[test]
    fn test_create_context_with_single_unit() {
        let sdk = Client::new(
            "https://test.absmartly.io/v1",
            "test-api-key",
            "test-app",
            "development",
        )
        .unwrap();
        let data = make_context_data();

        let context = sdk.create_context_with([("session_id", "user123")], data, None);

        assert_eq!(
            context.get_unit("session_id"),
            Some(&serde_json::json!("user123"))
        );
    }

    #[test]
    fn test_sdk_config_new() {
        let config = Config::new("endpoint", "key", "app", "env");
        assert_eq!(config.endpoint, "endpoint");
        assert_eq!(config.api_key, "key");
        assert_eq!(config.application, "app");
        assert_eq!(config.environment, "env");
        assert_eq!(config.timeout_ms, Some(3000));
        assert_eq!(config.retries, Some(5));
        assert!(config.agent.is_none());
    }

    #[test]
    fn test_sdk_config_with_agent() {
        let config = Config::new("endpoint", "key", "app", "env").with_agent("test-agent");
        assert_eq!(config.agent, Some("test-agent".to_string()));
    }

    #[test]
    fn test_sdk_config_with_timeout() {
        let config = Config::new("endpoint", "key", "app", "env").with_timeout(5000);
        assert_eq!(config.timeout_ms, Some(5000));
    }

    #[test]
    fn test_sdk_config_with_retries() {
        let config = Config::new("endpoint", "key", "app", "env").with_retries(10);
        assert_eq!(config.retries, Some(10));
    }

    #[test]
    fn test_builder_default_timeout() {
        let sdk = Client::builder()
            .endpoint("https://test.absmartly.io/v1")
            .api_key("key")
            .application("app")
            .environment("env")
            .build()
            .unwrap();
        assert_eq!(sdk.config.timeout_ms, Some(3000));
    }

    #[test]
    fn test_builder_default_retries() {
        let sdk = Client::builder()
            .endpoint("https://test.absmartly.io/v1")
            .api_key("key")
            .application("app")
            .environment("env")
            .build()
            .unwrap();
        assert_eq!(sdk.config.retries, Some(5));
    }

    #[test]
    fn test_builder_static_method() {
        let sdk = Client::builder()
            .endpoint("https://test.absmartly.io/v1")
            .api_key("key")
            .application("app")
            .environment("env")
            .build();
        assert!(sdk.is_ok());
    }

    #[test]
    fn test_new_convenience_method() {
        let sdk = Client::new(
            "https://test.absmartly.io/v1",
            "test-api-key",
            "test-app",
            "development",
        );
        assert!(sdk.is_ok());
    }

    #[test]
    fn test_create_context_with_context_is_ready() {
        let sdk = Client::new(
            "https://test.absmartly.io/v1",
            "test-api-key",
            "test-app",
            "development",
        )
        .unwrap();
        let data = make_context_data();

        let context = sdk.create_context_with([("session_id", "user123")], data, None);
        assert!(context.is_ready());
    }

    #[test]
    fn test_create_context_with_empty_units() {
        let sdk = Client::new(
            "https://test.absmartly.io/v1",
            "test-api-key",
            "test-app",
            "development",
        )
        .unwrap();
        let data = make_context_data();

        let empty_units: Vec<(String, String)> = vec![];
        let context = sdk.create_context_with(empty_units, data, None);
        assert!(context.is_ready());
        assert!(context.get_units().is_empty());
    }

    #[test]
    fn test_from_config_builds_and_rejects_empty_fields() {
        let config = Config::new("https://x.absmartly.io/v1", "key", "web", "prod")
            .with_timeout(1000)
            .with_retries(2);
        assert!(Client::from_config(config).is_ok());
        assert!(Client::from_config(Config::new("", "key", "web", "prod")).is_err());
    }

    #[test]
    fn test_sdk_error_display() {
        let err = Error::ConfigError("test error".to_string());
        assert_eq!(format!("{}", err), "Invalid configuration: test error");
    }

    #[test]
    fn test_retry_delay_ms_calculation() {
        assert_eq!(retry_delay_ms(0), 50);
        assert_eq!(retry_delay_ms(1), 100);
        assert_eq!(retry_delay_ms(2), 200);
        assert_eq!(retry_delay_ms(3), 400);
        assert_eq!(retry_delay_ms(4), 800);
    }

    #[test]
    fn test_retry_delay_ms_caps_at_10() {
        assert_eq!(retry_delay_ms(10), retry_delay_ms(11));
    }

    #[test]
    fn test_builder_empty_fields_rejected() {
        assert!(Client::builder()
            .endpoint("")
            .api_key("key")
            .application("app")
            .environment("env")
            .build()
            .is_err());

        assert!(Client::builder()
            .endpoint("endpoint")
            .api_key("")
            .application("app")
            .environment("env")
            .build()
            .is_err());

        assert!(Client::builder()
            .endpoint("endpoint")
            .api_key("key")
            .application("")
            .environment("env")
            .build()
            .is_err());

        assert!(Client::builder()
            .endpoint("endpoint")
            .api_key("key")
            .application("app")
            .environment("")
            .build()
            .is_err());
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn br(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        brotli::BrotliCompress(&mut &bytes[..], &mut out, &Default::default()).unwrap();
        out
    }

    #[test]
    fn decode_body_undoes_gzip_and_br_in_reverse_order() {
        let json = br#"{"experiments":[]}"#;
        for (codings, body) in [
            ("gzip", gzip(json)),
            ("GZIP", gzip(json)),
            ("x-gzip", gzip(json)),
            ("br", br(json)),
            (" Br ", br(json)),
            ("identity", json.to_vec()),
            ("", json.to_vec()),
            ("gzip, br", br(&gzip(json))),
            ("br,gzip", gzip(&br(json))),
            ("identity, gzip", gzip(json)),
            // Two gzip members joined, as RFC 1952 allows.
            ("gzip", [gzip(&json[..9]), gzip(&json[9..])].concat()),
        ] {
            assert_eq!(
                decode_body(codings, &body)
                    .unwrap()
                    .as_deref()
                    .unwrap_or(&body),
                json,
                "{:?}",
                codings
            );
        }
    }

    #[test]
    fn gzip_with_a_reserved_header_flag_is_rejected() {
        let json = br#"{"experiments":[]}"#;
        for member in [0, 1] {
            let mut members = [gzip(json), gzip(json)];
            // FLG is the fourth header byte; bits 5-7 are reserved.
            members[member][3] |= 0x20;
            let body = members.concat();
            assert!(decode_body("gzip", &body).is_err(), "member {}", member);
        }
    }

    #[test]
    fn decode_body_rejects_unknown_codings_and_corrupt_bodies() {
        let json = br#"{"experiments":[]}"#;
        for (codings, body) in [
            ("deflate", json.to_vec()),
            ("zstd", json.to_vec()),
            ("gzip", json.to_vec()),
            ("br", json.to_vec()),
            ("br", gzip(json)),
            ("gzip", gzip(json)[..10].to_vec()),
        ] {
            assert!(decode_body(codings, &body).is_err(), "{:?}", codings);
        }
    }

    #[test]
    fn decode_body_refuses_a_body_that_decodes_past_the_limit() {
        let json = br#"{"experiments":[]}"#;
        let exact = json.len() as u64;
        // The limit applies to each decoded stage, as in the Java SDK.
        for (codings, body) in [("gzip", gzip(json)), ("br", br(json))] {
            assert_eq!(
                decode_body_limited(codings, &body, exact).unwrap().unwrap(),
                json,
                "{:?}",
                codings
            );
            let error = decode_body_limited(codings, &body, exact - 1).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("decoded body exceeds {} bytes", exact - 1),
                "{:?}",
                codings
            );
        }
        assert_eq!(MAX_DECODED_LENGTH, 64 * 1024 * 1024);
        let zeros = gzip(&vec![0u8; 65 * 1024 * 1024]);
        assert!(zeros.len() < 1024 * 1024);
        assert!(decode_body("gzip", &zeros).is_err());
    }

    #[test]
    fn each_coding_stops_reading_at_the_limit() {
        // Incompressible bytes, so the encoded body is as long as the data
        // and its damaged end lies far past the first 1001 decoded bytes.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let data: Vec<u8> = (0..200_000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            })
            .collect();
        for (codings, mut body) in [("gzip", gzip(&data)), ("br", br(&data))] {
            body.truncate(body.len() - 16);
            // An uncapped read would reach the cut and fail on it instead.
            let error = decode_body_limited(codings, &body, 1000).unwrap_err();
            assert_eq!(
                error.to_string(),
                "decoded body exceeds 1000 bytes",
                "{}",
                codings
            );
        }
    }

    #[test]
    fn br_rejects_trailing_bytes_and_incomplete_streams() {
        let json = br#"{"experiments":[]}"#;
        let stream = br(json);
        assert_eq!(decode_body("br", &stream).unwrap().unwrap(), json);
        let trailing = [&stream[..], b"extra"].concat();
        assert!(decode_body("br", &trailing).is_err());
        assert!(decode_body("br", &stream[..stream.len() - 1]).is_err());
    }

    #[test]
    fn br_rejects_the_nonstandard_large_window_extension() {
        let input = br#"{"experiments":[]}"#;
        let params = brotli::enc::BrotliEncoderParams {
            large_window: true,
            lgwin: 25,
            ..Default::default()
        };
        let mut encoded = Vec::new();
        brotli::BrotliCompress(&mut &input[..], &mut encoded, &params).unwrap();
        assert!(decode_body("br", &encoded).is_err());
    }

    #[test]
    fn each_codec_call_site_reads_one_byte_past_the_limit() {
        // Incompressible bytes, so each codec has far more than the limit to
        // give and only the bound passed at its call site stops it.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let data: Vec<u8> = (0..200_000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            })
            .collect();
        for (coding, body) in [
            ("gzip", gzip(&data)),
            ("x-gzip", gzip(&data)),
            ("br", br(&data)),
        ] {
            let stage = decode_stage(coding, &body, 1000).unwrap().unwrap();
            assert_eq!(stage, data[..1001], "{}", coding);
        }
        assert!(decode_stage("identity", b"{}", 1000).unwrap().is_none());
        assert!(decode_stage("zstd", b"{}", 1000).is_err());
    }
}
