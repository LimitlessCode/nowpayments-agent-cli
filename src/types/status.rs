//! `GET /status` — the cheapest way to tell "API down" from "my request is wrong".

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Answer from `GET /status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiStatus {
    /// `"OK"` when everything is healthy.
    #[serde(default, deserialize_with = "crate::types::de_opt_string")]
    pub message: Option<String>,
    /// Anything else the API decides to include later.
    #[serde(flatten, default)]
    pub extra: Map<String, Value>,
}

impl ApiStatus {
    /// True when the API reports itself healthy.
    pub fn is_ok(&self) -> bool {
        self.message
            .as_deref()
            .map(|m| m.trim().eq_ignore_ascii_case("ok"))
            .unwrap_or(false)
    }
}
