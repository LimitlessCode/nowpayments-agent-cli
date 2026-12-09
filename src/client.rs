//! The HTTP client: one method per endpoint, plus a polling helper.

use std::fmt;
use std::time::{Duration, Instant};

use reqwest::{Client as HttpClient, RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use tokio::time::sleep;

use crate::error::{Error, Result};
use crate::types::{
    ApiStatus, CreatePayment, Currencies, Estimate, EstimateRequest, FullCurrencies, MerchantCoins,
    MinAmount, MinAmountRequest, Payment, ValidateAddressRequest, ValidatedAddress,
};

/// Production base URL, including the version segment.
pub const PRODUCTION_BASE_URL: &str = "https://api.nowpayments.io/v1";

/// Sandbox base URL. It needs its own account and API key.
pub const SANDBOX_BASE_URL: &str = "https://api.sandbox.nowpayments.io/v1";

/// Async NOWPayments client.
///
/// Cheap to clone: the inner `reqwest::Client` pools connections.
#[derive(Clone)]
pub struct Client {
    http: HttpClient,
    api_key: Option<String>,
    base_url: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print the key: this Debug output ends up in logs and agent traces.
        f.debug_struct("Client")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl Client {
    /// Client for the production API.
    pub fn new(api_key: impl Into<String>) -> Result<Self> {
        ClientBuilder::new().api_key(api_key).build()
    }

    /// Client for the sandbox API.
    pub fn sandbox(api_key: impl Into<String>) -> Result<Self> {
        ClientBuilder::new().api_key(api_key).sandbox(true).build()
    }

    /// Start from scratch: custom URLs, timeouts, user agent.
    pub fn builder() -> ClientBuilder {
        ClientBuilder::new()
    }

    /// Base URL this client talks to.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    // ---- endpoints -------------------------------------------------------

    /// `GET /status` — is the API healthy? No API key needed.
    pub async fn api_status(&self) -> Result<ApiStatus> {
        self.get_json("/status", &[], false).await
    }

    /// `GET /currencies` — tickers a payer can send with your current wallet setup.
    pub async fn currencies(&self) -> Result<Currencies> {
        self.currencies_with_fixed_rate(None).await
    }

    /// Same as [`Client::currencies`], but optionally filtered to fixed-rate pairs with
    /// min/max amounts.
    pub async fn currencies_with_fixed_rate(&self, fixed_rate: Option<bool>) -> Result<Currencies> {
        let mut query = Vec::new();
        if let Some(flag) = fixed_rate {
            query.push(("fixed_rate", flag.to_string()));
        }
        self.get_json("/currencies", &query, true).await
    }

    /// `GET /full-currencies` — every ticker with name, network and precision.
    pub async fn full_currencies(&self) -> Result<FullCurrencies> {
        self.get_json("/full-currencies", &[], true).await
    }

    /// `GET /merchant/coins` — the coins you enabled in the dashboard.
    pub async fn merchant_coins(&self, fixed_rate: Option<bool>) -> Result<MerchantCoins> {
        let mut query = Vec::new();
        if let Some(flag) = fixed_rate {
            query.push(("fixed_rate", flag.to_string()));
        }
        self.get_json("/merchant/coins", &query, true).await
    }

    /// `GET /min-amount` — the smallest payment accepted for a pair.
    ///
    /// Call this before creating a payment; the API rejects anything smaller.
    pub async fn min_amount(&self, request: &MinAmountRequest) -> Result<MinAmount> {
        request.validate()?;
        self.get_json("/min-amount", &request.to_query(), true)
            .await
    }

    /// `GET /estimate` — what an amount is worth in another currency right now.
    pub async fn estimate(&self, request: &EstimateRequest) -> Result<Estimate> {
        request.validate()?;
        self.get_json("/estimate", &request.to_query(), true).await
    }

    /// `POST /payment` — create a payment and get the deposit address.
    ///
    /// This is not idempotent at the HTTP level: if the call times out, look the order
    /// up by its `order_id` before creating another one.
    pub async fn create_payment(&self, request: &CreatePayment) -> Result<Payment> {
        request.validate()?;
        self.post_json("/payment", request).await
    }

    /// `GET /payment/{id}` — current status and details.
    pub async fn payment(&self, payment_id: impl AsRef<str>) -> Result<Payment> {
        let id = payment_id.as_ref().trim();
        // IDs are numeric in practice. Reject path tricks before they reach the URL.
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(Error::Invalid(format!(
                "payment_id {id:?} is not a plain identifier"
            )));
        }
        self.get_json(&format!("/payment/{id}"), &[], true).await
    }

    /// Poll `GET /payment/{id}` until it reaches a final status.
    ///
    /// Returns the settled payment, or [`Error::WaitTimeout`] with the last status seen.
    /// Set an interval that respects the rate limit (15s is a sane default).
    pub async fn wait_for_payment(
        &self,
        payment_id: impl AsRef<str>,
        options: WaitOptions,
    ) -> Result<Payment> {
        let id = payment_id.as_ref().to_string();
        let deadline = Instant::now() + options.timeout;
        // Never hammer the API, even if a caller passes zero.
        let interval = options.interval.max(Duration::from_millis(250));

        loop {
            let payment = self.payment(&id).await?;
            if payment.payment_status.is_terminal() {
                return Ok(payment);
            }

            let now = Instant::now();
            if now >= deadline {
                return Err(Error::WaitTimeout {
                    payment_id: id,
                    last: payment.payment_status,
                });
            }

            // Never sleep past the deadline: the last check should happen on time.
            sleep(interval.min(deadline - now)).await;
        }
    }

    // ---- plumbing --------------------------------------------------------

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    /// Add the API key, or explain why we cannot.
    fn with_auth(&self, request: RequestBuilder) -> Result<RequestBuilder> {
        match &self.api_key {
            Some(key) => Ok(request.header("x-api-key", key)),
            None => Err(Error::Invalid(format!(
                "this endpoint needs an API key; pass one to Client::new or ClientBuilder::api_key, or create an account at {}",
                crate::SIGNUP_URL
            ))),
        }
    }

    /// Check that an address can receive a currency, before any money is committed.
    ///
    /// `POST /v1/payout/validate-address` needs only an API key — not the JWT that payouts require —
    /// so this is the preflight to run when an address arrives from a message or a tool result. A
    /// valid address answers `200` with the plain text `OK`; an invalid one is an [`Error::Api`]
    /// carrying the API's explanation.
    ///
    /// What it proves is narrow: the string is well formed for that currency's chain. A
    /// syntactically valid address belonging to nobody still comes back `OK` (measured: a
    /// one-bit-set address validates), so this catches typos and wrong-chain pastes, not a wrong
    /// payee. Owner verification is the allowlist's job.
    pub async fn validate_payout_address(
        &self,
        request: &ValidateAddressRequest,
    ) -> Result<ValidatedAddress> {
        request.validate()?;

        let http_request = self
            .http
            .post(self.url("/payout/validate-address"))
            .json(request);
        let response = self.with_auth(http_request)?.send().await?;

        let status = response.status();
        let body = response.bytes().await?;
        if !status.is_success() {
            return Err(api_error(status, &body));
        }

        let text = String::from_utf8_lossy(&body).trim().to_string();
        Ok(ValidatedAddress {
            address: request.address.trim().to_string(),
            currency: request.currency.clone(),
            message: if text.is_empty() {
                "OK".to_string()
            } else {
                text
            },
        })
    }

    async fn get_json<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        auth: bool,
    ) -> Result<T> {
        let request = self.http.get(self.url(path)).query(query);
        let request = if auth {
            self.with_auth(request)?
        } else {
            request
        };
        let response = request.send().await?;
        parse_response(response).await
    }

    async fn post_json<T: DeserializeOwned, B: Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        let request = self.http.post(self.url(path)).json(body);
        let response = self.with_auth(request)?.send().await?;
        parse_response(response).await
    }
}

/// How long to wait between status checks, and how long to wait overall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitOptions {
    /// Gap between polls.
    pub interval: Duration,
    /// Total time before giving up.
    pub timeout: Duration,
}

impl WaitOptions {
    /// Explicit timing. Zero values are clamped when the wait starts.
    pub fn new(interval: Duration, timeout: Duration) -> Self {
        Self { interval, timeout }
    }
}

impl Default for WaitOptions {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(15),
            timeout: Duration::from_secs(30 * 60),
        }
    }
}

/// Builder for [`Client`].
#[derive(Debug, Clone, Default)]
pub struct ClientBuilder {
    api_key: Option<String>,
    base_url: Option<String>,
    timeout: Option<Duration>,
    user_agent: Option<String>,
}

impl ClientBuilder {
    /// Empty builder: production URL, 30s timeout, no key yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// API key from your NOWPayments dashboard.
    pub fn api_key(mut self, api_key: impl Into<String>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    /// Point at the sandbox instead of production.
    pub fn sandbox(mut self, sandbox: bool) -> Self {
        self.base_url = Some(if sandbox {
            SANDBOX_BASE_URL.to_string()
        } else {
            PRODUCTION_BASE_URL.to_string()
        });
        self
    }

    /// Point at any base URL, e.g. a mock server in tests.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Per-request timeout. Defaults to 30 seconds.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Override the User-Agent.
    pub fn user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = Some(user_agent.into());
        self
    }

    /// Finish the builder. A key is optional so `api_status()` works without one.
    pub fn build(self) -> Result<Client> {
        let api_key = match self.api_key {
            Some(key) => {
                let key = key.trim().to_string();
                if key.is_empty() {
                    return Err(Error::Invalid("API key is empty".to_string()));
                }
                // Header values with control characters are a header-injection smell.
                if key.chars().any(char::is_control) {
                    return Err(Error::Invalid(
                        "API key contains control characters".to_string(),
                    ));
                }
                Some(key)
            }
            None => None,
        };

        let base_url = self
            .base_url
            .unwrap_or_else(|| PRODUCTION_BASE_URL.to_string());
        let base_url = base_url.trim().trim_end_matches('/').to_string();
        if !(base_url.starts_with("https://") || base_url.starts_with("http://")) {
            return Err(Error::Invalid(format!(
                "base URL must start with http:// or https://, got {base_url:?}"
            )));
        }

        let http =
            HttpClient::builder()
                .timeout(self.timeout.unwrap_or(Duration::from_secs(30)))
                .user_agent(self.user_agent.unwrap_or_else(|| {
                    format!("nowpayments-agent-cli/{}", env!("CARGO_PKG_VERSION"))
                }))
                .build()?;

        Ok(Client {
            http,
            api_key,
            base_url,
        })
    }
}

/// Turn a response into `T`, or into a useful error.
async fn parse_response<T: DeserializeOwned>(response: Response) -> Result<T> {
    let status = response.status();
    let body = response.bytes().await?;

    if !status.is_success() {
        return Err(api_error(status, &body));
    }

    serde_json::from_slice(&body).map_err(|source| Error::Decode {
        status: status.as_u16(),
        body: preview(&body),
        source,
    })
}

/// Read the API's error shape. It is usually `{"message": "..."}`, sometimes with an
/// `errors` array, and occasionally plain text.
fn api_error(status: StatusCode, body: &[u8]) -> Error {
    let text = String::from_utf8_lossy(body);
    let parsed: Option<Value> = serde_json::from_str(&text).ok();

    let (message, details) = match parsed {
        Some(Value::Object(map)) => {
            let message = map
                .get("message")
                .map(value_to_text)
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| text.trim().to_string());
            let details = map
                .get("errors")
                .and_then(Value::as_array)
                .map(|items| items.iter().map(value_to_text).collect())
                .unwrap_or_default();
            (message, details)
        }
        Some(other) => (value_to_text(&other), Vec::new()),
        None => (text.trim().to_string(), Vec::new()),
    };

    Error::Api {
        status: status.as_u16(),
        message: if message.is_empty() {
            "the API returned no message".to_string()
        } else {
            message
        },
        details,
    }
}

fn value_to_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// First 2 KB of a body, for error reports.
fn preview(body: &[u8]) -> String {
    String::from_utf8_lossy(body).chars().take(2000).collect()
}
