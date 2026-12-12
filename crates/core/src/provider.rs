use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::types::*;

#[derive(Debug, Deserialize)]
struct ModelsResponse {
    data: Vec<RawModel>,
}

#[derive(Debug, Deserialize)]
struct RawModel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    created: Option<i64>,
    /// vLLM exposes per-model metadata under these keys.
    #[serde(default)]
    max_model_len: Option<u64>,
    #[serde(default)]
    context_length: Option<u64>,
    /// the local server reports context as `meta.n_ctx`.
    #[serde(default)]
    meta: Option<RawModelMeta>,
}

#[derive(Debug, Deserialize)]
struct RawModelMeta {
    #[serde(default)]
    n_ctx: Option<u64>,
}

impl RawModel {
    /// Context window as reported by whichever provider answers `/models`.
    ///
    /// Every candidate is filtered for `> 0` before it is considered: a server
    /// that is still booting answers `max_model_len: 0`, and a plain `.or()`
    /// chain only skips missing fields - the zero would win and be stored as
    /// the session's window, which makes every later token budget nonsense
    /// (threshold 0 => compaction on an empty chat, then an oversized request
    /// the server refuses). Zero means "not known yet".
    fn context(&self) -> Option<u64> {
        self.max_model_len
            .filter(|v| *v > 0)
            .or_else(|| self.context_length.filter(|v| *v > 0))
            .or_else(|| self.meta.as_ref().and_then(|m| m.n_ctx).filter(|v| *v > 0))
    }
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

pub struct ProviderClient {
    /// Streams agent turns: one generation can legitimately run for many
    /// minutes, so this client carries NO total deadline - see the two
    /// constants below. What supervises it is silence, measured in
    /// `stream_chat`, where the reason can name itself.
    http: reqwest::Client,
    /// Metadata probes ride their own client with a short timeout, because the
    /// streaming timeout is useless for them: an endpoint that accepts the
    /// connection and never answers would hold `GET /models` for ten minutes,
    /// and `create_session` asks it for a budget hint - which used to freeze the
    /// whole UI worker.
    meta: reqwest::Client,
    base_url: String,
    api_key: Option<String>,
    /// How long the provider may take to answer at all: the response head, then
    /// the first byte of the streamed body.
    first_byte_timeout: Duration,
    /// How long the body may go silent once bytes have started arriving.
    idle_timeout: Duration,
    /// How many times `stream_chat` sends a request that showed nothing, and
    /// how long it waits before each repeat.
    attempts: usize,
    pauses: Vec<Duration>,
}

/// A provider sitting on a 160k-token prefill emits nothing for minutes while it
/// is perfectly alive, so the allowance before the first byte is generous on
/// purpose. It is still a bound: a socket that is accepted and never answers
/// used to hang with nothing behind it but a total deadline it could never reach.
pub const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(600);
/// Once bytes flow, silence IS the failure: a decoding model emits every few
/// milliseconds, and an SSE keepalive comment counts as a byte. This replaces
/// the total deadline that killed two live turns at 600 s on 2026-11-29; it can
/// never fire on a stream that is talking.
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

/// How often a request that showed the reader NOTHING is sent. Three, because
/// what this catches - an engine mid-restart, a socket dropped by a proxy - is
/// usually gone by the second repeat, and a fourth is a provider that is simply
/// down, which is worth telling the person about instead of waiting out.
pub const STREAM_ATTEMPTS: usize = 3;
/// The waits between those attempts.
pub const RETRY_PAUSES: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(5)];

/// How one attempt ended in a way that produced no answer, and whether another
/// attempt could possibly help. Sorting this at the source keeps the policy out
/// of string matching: a provider that said "this request is wrong" gets the
/// error, not three copies of it.
enum Failure {
    /// The request as written is refused (a 4xx other than 429). Repeating it
    /// is repeating the mistake - the real one in the history was `request
    /// exceeds the context window: prompt (262881) leaves no room (262144)`.
    Refused(String),
    /// The wire or the engine died. Worth sending again while nothing has been
    /// shown to the reader yet.
    Dropped(anyhow::Error),
}

/// Does this provider sentence say "the prompt is larger than the window"?
///
/// The engine's own overflow is the one refusal worth acting on — folding the
/// history is what makes the next request fit — so recognition is deliberately
/// broad: every OpenAI-compatible engine words it differently, a missed match
/// costs a dead turn while a false one costs one bounded fold. The same
/// judgement oh-my-pi makes in `isContextOverflow`: a text arm plus the
/// authoritative usage-backed arm, which here is the anchored estimate in
/// [`crate::agent::context_tokens`] rather than a number on a failed reply.
///
/// Deliberately NOT matched: a rate limit ("tokens per minute"), an unknown
/// model, a bad key — folding cannot fix any of them, and reading one as an
/// overflow would spend folds on a request that will be refused again.
pub fn is_context_overflow(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    [
        // this harness's own engine, from the refusal in daemon.db
        "exceeds the context window",
        "exceed the context window",
        "no room to answer",
        // the wording is about the window either way it is phrased
        "context window",
        "context_length_exceeded",
        "context length exceeded",
        "maximum context length",
        "exceeds the available context",
        "context limit exceeded",
        // Anthropic
        "prompt is too long",
        // vLLM/SGLang and the routers that copy them
        "too many tokens",
        "token limit exceeded",
        "requested tokens",
    ]
    .iter()
    .any(|p| t.contains(p))
}

impl ProviderClient {
    pub fn new(provider: &Provider) -> Result<Self> {
        let base_url = provider.base_url.trim_end_matches('/').to_string();
        Ok(Self {
            http: http_client(None)?,
            meta: meta_client(None)?,
            base_url,
            api_key: provider.api_key.clone(),
            first_byte_timeout: FIRST_BYTE_TIMEOUT,
            idle_timeout: STREAM_IDLE_TIMEOUT,
            attempts: STREAM_ATTEMPTS,
            pauses: RETRY_PAUSES.to_vec(),
        })
    }

    /// Route this client's whole traffic through an HTTP CONNECT proxy —
    /// both clients, so a model fetch and a turn take the same path. A config
    /// that does not mean "through a proxy" (off, no host, port 0) leaves the
    /// client direct; a URL that will not parse is an error, because silently
    /// talking direct to a provider the person meant to proxy is the lie
    /// this method exists to avoid.
    pub fn with_proxy(mut self, cfg: &ProxyConfig) -> Result<Self> {
        let Some(url) = cfg.proxy_url() else {
            return Ok(self);
        };
        let proxy = reqwest::Proxy::all(&url)
            .with_context(|| format!("proxy {url} is not a usable proxy URL"))?;
        self.http = http_client(Some(&proxy))?;
        self.meta = meta_client(Some(&proxy))?;
        Ok(self)
    }

    /// Shorten the two stream timeouts. Their defaults are minute-scale on
    /// purpose, and a test that waits for them is a ten-minute test.
    pub fn with_stream_timeouts(mut self, first_byte: Duration, idle: Duration) -> Self {
        self.first_byte_timeout = first_byte;
        self.idle_timeout = idle;
        self
    }

    /// Send fewer/more attempts with different waits. The defaults are seconds
    /// long, and a test that waits for three of them is not a test.
    pub fn with_retries(mut self, attempts: usize, pauses: &[Duration]) -> Self {
        self.attempts = attempts.max(1);
        self.pauses = pauses.to_vec();
        self
    }

    /// The wait before repeat number `attempt` (1-based): 2 s, then 5 s, then
    /// whatever the last configured wait is.
    fn pause(&self, attempt: usize) -> Duration {
        self.pauses
            .get(attempt - 1)
            .copied()
            .or_else(|| self.pauses.last().copied())
            .unwrap_or(Duration::from_secs(5))
    }

    fn request(
        &self,
        http: &reqwest::Client,
        method: reqwest::Method,
        path: &str,
    ) -> reqwest::RequestBuilder {
        let mut req = http.request(method, format!("{}{}", self.base_url, path));
        if let Some(key) = &self.api_key
            && !key.is_empty()
        {
            req = req.bearer_auth(key);
        }
        req
    }

    /// GET /models — list available models.
    pub async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        let resp = self
            .request(&self.meta, reqwest::Method::GET, "/models")
            .send()
            .await
            .with_context(|| format!("GET {}/models", self.base_url))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "models request failed ({status}): {}",
                body_excerpt(&body)
            ));
        }
        let parsed: ModelsResponse = resp
            .json()
            .await
            .context("models response is not OpenAI-shaped JSON")?;
        Ok(parsed
            .data
            .into_iter()
            .map(|m| {
                // read the window first: `name` below moves `m.id`
                let context_length = m.context();
                ModelInfo {
                    id: m.id.clone(),
                    name: m.name.or(Some(m.id)),
                    created: m.created,
                    context_length,
                }
            })
            .collect())
    }
}
/// The streaming client: no total deadline (see the field doc), connect
/// bounded, optional proxy. One place knows what a turn client is, because
/// `with_proxy` rebuilds it.
fn http_client(proxy: Option<&reqwest::Proxy>) -> reqwest::Result<reqwest::Client> {
    let mut b = reqwest::Client::builder()
        // Deliberately no `.timeout(...)`: in reqwest that is a TOTAL
        // deadline over the whole body ("the timeout does not reset upon
        // each chunk"), and a streamed turn IS one body. Those two turns
        // died at 600.13 s and 600.04 s with text still arriving, killed by
        // their own client. Connect is bounded here; stalls are bounded by
        // the two timeouts below, which reset on every byte.
        .connect_timeout(Duration::from_secs(10));
    if let Some(p) = proxy {
        b = b.proxy(p.clone());
    }
    b.build()
}

/// The probe client: `/models` answers in milliseconds when the server is
/// up, so three seconds already means "it is not answering".
fn meta_client(proxy: Option<&reqwest::Proxy>) -> reqwest::Result<reqwest::Client> {
    let mut b = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .connect_timeout(Duration::from_secs(3));
    if let Some(p) = proxy {
        b = b.proxy(p.clone());
    }
    b.build()
}

/// A response body inside an error message: whitespace folded, cut at
/// `MAX_BODY_EXCERPT` characters with an ellipsis. The body is evidence, but
/// it is not evidence at FULL length: a mistyped base URL answered a 5.6 KB
/// HTML error page, the toast painted it whole, and the notification outgrew
/// the window. The status and the head of the body are what a person reads.
fn body_excerpt(body: &str) -> String {
    const MAX_BODY_EXCERPT: usize = 240;
    let flat = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= MAX_BODY_EXCERPT {
        flat
    } else {
        let head: String = flat.chars().take(MAX_BODY_EXCERPT).collect();
        format!("{head}…")
    }
}

/// What one `Message` becomes on the wire, re-exported: callers keep saying
/// `provider::to_wire`.
mod wire;
pub use wire::*;

/// One attempt at a stream, and the policy that retries it.
mod stream;

#[cfg(test)]
mod tests;
