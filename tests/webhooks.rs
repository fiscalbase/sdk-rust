use fiscalbase::{
    HeaderMap,
    webhooks::{EVENT_TYPES, KnownEvent, WebhookError, verify_webhook},
};
use serde_json::{Value, json};
use standardwebhooks::Webhook;
use std::time::{SystemTime, UNIX_EPOCH};

const SECRET: &str = "whsec_YWJjZGVmZ2hpamtsbW5vcA==";
const ID: &str = "ca5e7173-9628-4ac6-881d-ab7c0d9c9840";

fn envelope(kind: &str, version: &str, data: Value) -> Value {
    json!({"id":ID,"type":kind,"api_version":version,"timestamp":"2026-09-24T10:00:00Z","data":data,"future_envelope_field":7})
}

fn sign(body: &[u8], id: &str, offset: i64) -> HeaderMap {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + offset;
    let signature = Webhook::new(SECRET).unwrap().sign(id, now, body).unwrap();
    let mut h = HeaderMap::new();
    h.insert("webhook-id", id.parse().unwrap());
    h.insert("webhook-timestamp", now.to_string().parse().unwrap());
    h.insert(
        "webhook-signature",
        format!("v2,ignored {signature}").parse().unwrap(),
    );
    h
}

#[hegel::test]
fn signed_future_events_preserve_payload_and_require_exact_bytes(tc: hegel::TestCase) {
    let kind = format!("future.{}", tc.draw(hegel::generators::text()));
    let future_data = json!({"field":tc.draw(hegel::generators::text())});
    for (kind, ver) in [(kind.as_str(), "1"), ("invoice.authorized", "2")] {
        let mut body = serde_json::to_vec(&envelope(kind, ver, future_data.clone())).unwrap();
        let h = sign(&body, ID, 0);
        let event = verify_webhook(&body, &h, SECRET).unwrap();
        assert_eq!(event.extra["future_envelope_field"], 7);
        assert_eq!(event.data["field"], future_data["field"]);
        assert!(event.typed_event().unwrap().is_none());
        body.push(b' ');
        assert!(matches!(
            verify_webhook(&body, &h, SECRET),
            Err(WebhookError::Signature(_))
        ));
    }
}

#[test]
fn rejects_stale_future_mismatched_ids_and_non_object_data() {
    let body = serde_json::to_vec(&envelope("invoice.authorized", "1", json!({}))).unwrap();
    for delta in [-301, 302] {
        assert!(matches!(
            verify_webhook(&body, &sign(&body, ID, delta), SECRET),
            Err(WebhookError::Signature(_))
        ));
    }
    assert!(matches!(
        verify_webhook(&body, &sign(&body, "different", 0), SECRET),
        Err(WebhookError::InvalidEnvelope(_))
    ));
    assert!(verify_webhook(&body, &HeaderMap::new(), SECRET).is_err());
    let invalid = serde_json::to_vec(&envelope("invoice.authorized", "1", Value::Null)).unwrap();
    assert!(matches!(
        verify_webhook(&invalid, &sign(&invalid, ID, 0), SECRET),
        Err(WebhookError::Json(_))
    ));
    let known = verify_webhook(&body, &sign(&body, ID, 0), SECRET).unwrap();
    assert!(known.is_known());
    assert!(known.typed_event().is_err());
}

#[test]
fn known_events_are_generated_from_the_contract_and_decode_the_correct_resource() {
    let spec: Value = serde_json::from_str(include_str!("../spec/openapi.json")).unwrap();
    let hooks = spec["webhooks"].as_object().unwrap();
    assert_eq!(hooks.len(), EVENT_TYPES.len());
    assert!(hooks.keys().all(|k| EVENT_TYPES.contains(&k.as_str())));
    for (kind, path) in [
        ("invoice.authorized", "/v1/ec/invoices"),
        ("quote.converted", "/v1/ec/quotes"),
    ] {
        let resource = &spec["paths"][path]["post"]["responses"]["201"]["content"]["application/json"]
            ["example"];
        let body = serde_json::to_vec(&envelope(kind, "1", resource.clone())).unwrap();
        let event = verify_webhook(&body, &sign(&body, ID, 0), SECRET).unwrap();
        match event.typed_event().unwrap().unwrap() {
            KnownEvent::InvoiceAuthorized(i) => assert_eq!(i.id, resource["id"]),
            KnownEvent::QuoteConverted(q) => assert_eq!(q.id, resource["id"]),
            _ => panic!("wrong event type"),
        }
    }
}
