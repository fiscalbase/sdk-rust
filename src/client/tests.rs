use super::*;
use crate::models::*;
use futures_util::TryStreamExt;
use serde_json::json;
use std::sync::LazyLock;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{any, body_json, header, method, path, query_param},
};

static SPEC: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("../../spec/openapi.json")).unwrap());

async fn setup() -> (MockServer, Fiscalbase) {
    let server = MockServer::start().await;
    let mut client = Fiscalbase::new("fb_sandbox_fixture").unwrap();
    client.base = Url::parse(&server.uri()).unwrap();
    (server, client)
}

fn example(route: &str, response: Option<&str>) -> Value {
    let op = &SPEC["paths"][route]["post"];
    let section = match response {
        Some(status) => &op["responses"][status],
        None => &op["requestBody"],
    };
    section["content"]["application/json"]["example"].clone()
}

async fn post_fixture(server: &MockServer, route: &str, status: u16, key: bool) -> Value {
    let body = example(route, None);
    let mut mock = Mock::given(method("POST"))
        .and(path(route.replace("{id}", "doc")))
        .and(header("authorization", "Bearer fb_sandbox_fixture"))
        .and(body_json(&body));
    if key {
        mock = mock.and(header("idempotency-key", "operation"));
    }
    mock.respond_with(
        ResponseTemplate::new(status).set_body_json(example(route, Some(&status.to_string()))),
    )
    .expect(1)
    .mount(server)
    .await;
    body
}

macro_rules! family {
    ($test:ident, $family:ident, $route:literal) => {
        #[tokio::test]
        async fn $test() {
            let (server, api) = setup().await;
            let family = api.$family();
            let preview = post_fixture(&server, concat!($route, "/preview"), 200, false).await;
            let preview = family
                .preview(
                    &serde_json::from_value(preview).unwrap(),
                    &Default::default(),
                )
                .await
                .unwrap();
            let issue = post_fixture(&server, $route, 201, true).await;
            let created = family
                .create(
                    &serde_json::from_value(issue).unwrap(),
                    "operation",
                    &IssueOptions {
                        preview_id: Some(preview.data.preview_id),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            assert_eq!(created.status, 201);
            let corrected =
                post_fixture(&server, concat!($route, "/{id}/resubmit"), 200, true).await;
            family
                .resubmit(
                    "doc",
                    &serde_json::from_value(corrected).unwrap(),
                    "operation",
                )
                .await
                .unwrap();
        }
    };
}
family!(invoice_contract, invoices, "/v1/ec/invoices");
family!(credit_note_contract, credit_notes, "/v1/ec/credit-notes");
family!(debit_note_contract, debit_notes, "/v1/ec/debit-notes");
family!(withholding_contract, withholdings, "/v1/ec/withholdings");
family!(delivery_contract, delivery_notes, "/v1/ec/delivery-notes");
family!(
    settlement_contract,
    purchase_settlements,
    "/v1/ec/purchase-settlements"
);

#[tokio::test]
async fn conversion_preserves_body_headers_and_retries_only_in_progress() {
    let (server, api) = setup().await;
    let route = "/v1/ec/quotes/{id}/convert";
    let response = example(route, Some("201"));
    let body = example(route, None);
    Mock::given(method("POST"))
        .and(path("/v1/ec/quotes/doc/convert"))
        .and(header("idempotency-key", "saved"))
        .and(body_json(&body))
        .and(header("fiscalbase-emission-point", "point"))
        .respond_with(
            ResponseTemplate::new(409)
                .insert_header("retry-after", "0")
                .set_body_json(
                    json!({"type":"idempotency_key_in_progress","title":"processing","status":409}),
                ),
        )
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(any())
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(&response)
                .insert_header("x-request-id", "second"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let invoice = api
        .quotes()
        .convert(
            "doc",
            &serde_json::from_value(body).unwrap(),
            "saved",
            &ConvertOptions {
                fiscalbase_emission_point: Some("point".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        invoice.data.quote_id,
        response["quote_id"].as_str().map(str::to_owned)
    );
    assert_eq!(invoice.request_id.as_deref(), Some("second"));
    let attempts = server.received_requests().await.unwrap();
    assert_eq!(attempts[0].body, attempts[1].body);
    assert_eq!(attempts[0].headers, attempts[1].headers);
    assert_eq!(attempts[0].url, attempts[1].url);
}

#[tokio::test]
async fn quote_lifecycle() {
    let (server, api) = setup().await;
    let quotes = api.quotes();
    let route = "/v1/ec/quotes";
    let quote = example(route, Some("201"));
    let body = post_fixture(&server, route, 201, false).await;
    quotes
        .create(&serde_json::from_value(body).unwrap(), &Default::default())
        .await
        .unwrap();
    for (verb, suffix, status) in [
        ("GET", "/doc", 200),
        ("PATCH", "/doc", 200),
        ("POST", "/doc/send", 202),
        ("POST", "/doc/accept", 200),
    ] {
        Mock::given(method(verb))
            .and(path(format!("{route}{suffix}")))
            .respond_with(ResponseTemplate::new(status).set_body_json(&quote))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"object":"list","data":[quote],"next_cursor":null,"prev_cursor":null}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        quotes
            .list(&Default::default())
            .await
            .unwrap()
            .data
            .data
            .len(),
        1
    );
    quotes.get("doc").await.unwrap();
    quotes.update("doc", &Default::default()).await.unwrap();
    quotes
        .send("doc", &Default::default(), &Default::default())
        .await
        .unwrap();
    quotes.accept("doc", &Default::default()).await.unwrap();
    Mock::given(method("DELETE"))
        .and(path("/v1/ec/quotes/doc"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    quotes.delete("doc").await.unwrap();
    Mock::given(method("GET"))
        .and(path("/v1/ec/quotes/doc/pdf"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes([0xff, 0]))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(quotes.pdf("doc").await.unwrap().data, [0xff, 0]);
}

#[tokio::test]
async fn lookup_and_downloads_use_wire_formats() {
    let (server, api) = setup().await;
    let sample = &SPEC["paths"]["/v1/ec/taxpayers/{identification}"]["get"]["responses"]["200"]["content"]
        ["application/json"]["example"];
    Mock::given(path("/v1/ec/taxpayers/1790012345001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(sample))
        .mount(&server)
        .await;
    assert_eq!(
        api.taxpayers()
            .lookup("1790012345001")
            .await
            .unwrap()
            .data
            .name,
        sample["name"]
    );
    for (file, body) in [("xml", "<á/>".as_bytes()), ("pdf", &[0, 255, 4])] {
        Mock::given(path(format!("/v1/ec/documents/doc/{file}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&server)
            .await;
    }
    assert_eq!(api.documents().xml("doc").await.unwrap().data, "<á/>");
    assert_eq!(api.documents().pdf("doc").await.unwrap().data, [0, 255, 4]);
}

#[tokio::test]
async fn unsafe_writes_and_nontransient_conflicts_never_retry() {
    let (server, api) = setup().await;
    Mock::given(path("/v1/ec/quotes"))
        .respond_with(
            ResponseTemplate::new(503)
                .set_body_string("gateway unavailable")
                .insert_header("x-request-id", "trace"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let body = serde_json::from_value(example("/v1/ec/quotes", None)).unwrap();
    let err = api
        .quotes()
        .create(&body, &Default::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::Api(ref e) if e.problem.is_none() && e.body==b"gateway unavailable")
    );
    assert_eq!(err.request_id(), Some("trace"));
    for reason in ["idempotency_key_reused", "preview_mismatch"] {
        Mock::given(path(format!("/v1/ec/quotes/{reason}/convert")))
            .respond_with(ResponseTemplate::new(409).set_body_json(
                json!({"type":reason,"status":409,"title":"conflict","request_id":"from-body"}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let err = api
            .quotes()
            .convert(reason, &Default::default(), "same", &Default::default())
            .await
            .unwrap_err();
        assert_eq!(err.request_id(), Some("from-body"));
    }
}

#[tokio::test]
async fn deadline_and_retry_after_bound_all_attempts() {
    let (server, mut api) = setup().await;
    api.timeout = Duration::from_millis(100);
    Mock::given(path("/v1/me"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "1"))
        .expect(1)
        .mount(&server)
        .await;
    assert!(matches!(api.account().me().await,Err(Error::Api(e)) if e.status == 429));
    Mock::given(path("/v1/ec/documents/slow/pdf"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(2)))
        .expect(1)
        .mount(&server)
        .await;
    assert!(matches!(
        api.documents().pdf("slow").await,
        Err(Error::Timeout { .. })
    ));
}

#[tokio::test]
async fn dropping_in_flight_future_prevents_retries() {
    let (server, api) = setup().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "1"))
        .expect(1)
        .mount(&server)
        .await;
    let pending = tokio::spawn(async move { api.account().me().await });
    tokio::time::timeout(Duration::from_secs(3), async {
        while server.received_requests().await.unwrap().is_empty() {
            tokio::task::yield_now().await
        }
    })
    .await
    .unwrap();
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn iterate_is_lazy_and_preserves_repeated_filters_and_deep_objects() {
    let (server, api) = setup().await;
    let filters = serde_json::from_value(
        json!({"status":["authorized","returned"], "metadata":{"order":"á & b"}, "limit":2}),
    )
    .unwrap();
    let page = |data: Value, next: Value| json!({"object":"list","data":data,"next_cursor":next,"prev_cursor":null});
    let matched = || {
        Mock::given(path("/v1/ec/documents"))
            .and(query_param("status", "authorized"))
            .and(query_param("status", "returned"))
            .and(query_param("metadata[order]", "á & b"))
            .and(query_param("limit", "2"))
    };
    matched()
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(page(json!([{"type":"new"},{"type":"newer"}]), json!("B"))),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    matched()
        .and(query_param("cursor", "B"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(json!([]), json!("C"))))
        .mount(&server)
        .await;
    matched()
        .and(query_param("cursor", "C"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(json!([]), json!("B"))))
        .mount(&server)
        .await;
    let mut stream = Box::pin(api.documents().iterate(filters));
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(matches!(
        stream.try_next().await.unwrap(),
        Some(DocumentListDataItem::Unknown(_))
    ));
    stream.try_next().await.unwrap().unwrap();
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert!(matches!(
        stream.try_next().await,
        Err(Error::RepeatedCursor)
    ));
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[test]
fn typed_responses_accept_additions_but_require_known_shapes() {
    let mut invoice = example("/v1/ec/invoices", Some("201"));
    invoice["status"] = json!("a_new_state");
    invoice["extra_field"] = json!(1);
    let doc = serde_json::from_value::<DocumentListDataItem>(invoice.clone()).unwrap();
    assert!(matches!(doc,DocumentListDataItem::Invoice(i) if i.status == "a_new_state"));
    invoice.as_object_mut().unwrap().remove("id");
    assert!(serde_json::from_value::<DocumentListDataItem>(invoice).is_err());
    assert!(
        serde_json::from_value::<DocumentList>(
            json!({"object":"list","data":[],"prev_cursor":null})
        )
        .is_err()
    );
    assert!(serde_json::from_value::<UpdateContact>(json!({"archived":null})).is_err());
    assert!(serde_json::from_value::<UpdateContact>(json!({"archivd":false})).is_err());
}

#[hegel::test]
fn patch_distinguishes_omitted_null_and_populated(tc: hegel::TestCase) {
    let value = tc.draw(hegel::generators::text());
    for original in [json!({}), json!({"email":null}), json!({"email":value})] {
        let patch: UpdateContact = serde_json::from_value(original.clone()).unwrap();
        assert_eq!(serde_json::to_value(patch).unwrap(), original);
    }
}

#[test]
fn routes_and_origins_are_unambiguous() {
    for (prefix, host) in [
        ("sandbox", "api-sandbox.fiscalbase.io"),
        ("live", "api.fiscalbase.io"),
        ("test", "api.fiscalbase.io"),
    ] {
        let api = Fiscalbase::new(format!("fb_{prefix}_fixture")).unwrap();
        let url = api.url(&["v1", "id/?#%"]).unwrap();
        assert_eq!(url.host_str(), Some(host));
        assert_eq!(url.path(), "/v1/id%2F%3F%23%25");
        for segment in [".", "..", ""] {
            assert!(api.url(&[segment]).is_err());
        }
    }
    assert!(Fiscalbase::new("invalid").is_err());
}

#[tokio::test]
async fn reads_me_and_streams_event_bytes() {
    let (server, api) = setup().await;
    let business = json!({
        "id": "0192f3a0-0001-7000-8000-000000000001",
        "object": "business",
        "kind": "sandbox",
        "country": "ec",
        "ruc": "1790012345001",
        "legal_name": "Demo S.A.",
        "trade_name": null,
        "head_office_address": "Av. Amazonas N12-34",
        "head_office_phone": null,
        "head_office_email": null,
        "reply_to_email": null,
        "footer_legend": null,
        "keeps_accounting": true,
        "regime": "general",
        "special_taxpayer_resolution": null,
        "withholding_agent_resolution": null,
        "large_taxpayer_resolution": null,
        "registry_status": "verified",
        "registry_issue": null,
        "certificate": null,
        "issuing": {"allowed": true, "lock": null, "ready": true, "missing": []},
        "portal_url": "https://portal-sandbox.fiscalbase.io/0192f3a0-0001-7000-8000-000000000001",
        "stock_policy": null,
        "point_of_sale": true,
        "logo": null,
        "created_at": "2026-09-24T10:00:00Z",
        "updated_at": "2026-09-24T10:00:00Z"
    });
    Mock::given(path("/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object":"me", "environment":"sandbox", "organization":{"id":"org","name":"Demo"},
            "credential":{"type":"api_key","id":"key","permission":"full","emission_point_id":null},
            "business":business,"usage":null
        })))
        .mount(&server)
        .await;
    assert_eq!(
        api.account().me().await.unwrap().data.environment,
        "sandbox"
    );
    Mock::given(path("/v1/events"))
        .and(header("last-event-id", "evt_1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(": heartbeat\n\n", "text/event-stream"),
        )
        .mount(&server)
        .await;
    let events = api
        .stream_events(&StreamEventsOptions {
            last_event_id: Some("evt_1".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        events.data.bytes().await.unwrap().as_ref(),
        b": heartbeat\n\n"
    );
}

#[tokio::test]
async fn multipart_files_are_sent_once_even_with_a_key() {
    let (server, api) = setup().await;
    Mock::given(path("/v1/ec/imports"))
        .and(header("idempotency-key", "same"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&server)
        .await;
    let upload = CreateImport {
        file: vec![UploadFile {
            file_name: "venta.xml".into(),
            bytes: b"<xml/>".to_vec(),
        }],
    };
    let err = api
        .ec_create_import_files(
            upload,
            &IdempotencyOptions {
                idempotency_key: Some("same".into()),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Api(e) if e.status == 503));
    let sent = server.received_requests().await.unwrap();
    let body = std::str::from_utf8(&sent[0].body).unwrap();
    assert!(body.contains("name=\"file\"; filename=\"venta.xml\""));
    assert!(body.contains("<xml/>"));
}

#[tokio::test]
async fn dropping_iteration_mid_page_never_fetches_the_next_cursor() {
    let (server, api) = setup().await;
    Mock::given(any()).respond_with(ResponseTemplate::new(200).set_body_json(json!({
        "object":"list","data":[{"type":"future"},{"type":"other"}],"next_cursor":"unread","prev_cursor":null
    }))).expect(1).mount(&server).await;
    let mut stream = Box::pin(api.documents().iterate(Default::default()));
    stream.try_next().await.unwrap().unwrap();
    drop(stream);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn disconnected_keyed_issue_replays_identical_wire_request() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let mut api = Fiscalbase::new("fb_sandbox_fixture").unwrap();
    api.base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move {
        let mut requests = vec![];
        for attempt in 0..2 {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut headers).await.unwrap() > 0);
            }
            let len: usize = headers
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut body = vec![0; len];
            reader.read_exact(&mut body).await.unwrap();
            requests.push((headers, body));
            if attempt == 0 {
                // The server received the entire sale, but its successful reply is truncated.
                reader
                    .get_mut()
                    .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 200\r\n\r\n{")
                    .await
                    .unwrap();
            } else {
                let body = example("/v1/ec/invoices", Some("201")).to_string();
                let msg = format!(
                    "HTTP/1.1 201 Created\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                reader.get_mut().write_all(msg.as_bytes()).await.unwrap();
            }
        }
        requests
    });
    let sale = serde_json::from_value(example("/v1/ec/invoices", None)).unwrap();
    api.invoices()
        .create(
            &sale,
            "one-sale",
            &IssueOptions {
                preview_id: Some("preview".into()),
                fiscalbase_emission_point: Some("point".into()),
            },
        )
        .await
        .unwrap();
    let requests = server.await.unwrap();
    assert_eq!(requests[0], requests[1]);
    assert!(requests[0].0.contains("preview_id=preview"));
    assert!(requests[0].0.contains("idempotency-key: one-sale\r\n"));
    assert!(
        requests[0]
            .0
            .contains("fiscalbase-emission-point: point\r\n")
    );
}
