//! Verify a Standard Webhooks delivery before interpreting its content.
use crate::HeaderMap;
use serde::Deserialize;
use serde_json::{Map, Value};
use standardwebhooks::Webhook;
use thiserror::Error;

pub use crate::events::{EVENT_TYPES, KnownEvent};

#[derive(Debug, Error)]
pub enum WebhookError {
    #[error("webhook verification failed: {0}")]
    Signature(#[from] standardwebhooks::WebhookError),
    #[error("invalid webhook envelope: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid webhook envelope: {0}")]
    InvalidEnvelope(&'static str),
}

#[derive(Debug, Clone, Deserialize)]
pub struct Delivery {
    pub id: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub api_version: String,
    pub timestamp: String,
    #[serde(default, deserialize_with = "replay_marker")]
    pub replay: bool,
    pub data: Map<String, Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn replay_marker<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    if bool::deserialize(d)? {
        Ok(true)
    } else {
        Err(serde::de::Error::custom("replay must be true when present"))
    }
}

impl Delivery {
    pub fn is_known(&self) -> bool {
        self.api_version == "1" && EVENT_TYPES.contains(&self.event_type.as_str())
    }

    /// Decode known resources on demand. A new version or type remains available in `data`.
    pub fn typed_event(&self) -> Result<Option<KnownEvent>, serde_json::Error> {
        if !self.is_known() {
            return Ok(None);
        }
        serde_json::from_value(serde_json::json!({"type": self.event_type, "data": self.data}))
            .map(Some)
    }
}

pub fn verify_webhook(
    payload: &[u8],
    headers: &HeaderMap,
    secret: &str,
) -> Result<Delivery, WebhookError> {
    Webhook::new(secret)?.verify(payload, headers)?;
    let event: Delivery = serde_json::from_slice(payload)?;
    if event.id.is_empty() || headers["webhook-id"].as_bytes() != event.id.as_bytes() {
        return Err(WebhookError::InvalidEnvelope(
            "id differs from signed webhook-id",
        ));
    }
    if event.event_type.trim().is_empty() || event.api_version.trim().is_empty() {
        return Err(WebhookError::InvalidEnvelope("missing type or api_version"));
    }
    time::OffsetDateTime::parse(
        &event.timestamp,
        &time::format_description::well_known::Rfc3339,
    )
    .map_err(|_| WebhookError::InvalidEnvelope("timestamp is not RFC 3339"))?;
    Ok(event)
}
