//! End-to-end tests against a local mock server: real HTTP, no network, no API key.

use std::time::Duration;

use nowpayments_agent_cli::{
    Client, ClientBuilder, CreatePayment, Error, MinAmountRequest, NextAction, Payment,
    PaymentStatus, ValidateAddressRequest, WaitOptions,
};
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(server: &MockServer) -> Client {
    ClientBuilder::new()
        .api_key("test-key")
        .base_url(format!("{}/v1", server.uri()))
        .timeout(Duration::from_secs(5))
        .build()
        .expect("client should build")
}

#[tokio::test]
async fn create_payment_sends_the_expected_body_and_reads_the_response() {
    let server = MockServer::start().await;

    // The mock only answers when method, path, key and body all match, which doubles as
    // a check that we serialise the request the way the API expects.
    Mock::given(method("POST"))
        .and(path("/v1/payment"))
        .and(header("x-api-key", "test-key"))
        .and(body_json(json!({
            "price_amount": 50.0,
            "price_currency": "usd",
            "pay_currency": "btc",
            "order_id": "order-42",
            // Wire name is `is_fixed_rate`; a bare `fixed_rate` is ignored by the API.
            "is_fixed_rate": true
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "payment_id": 5077125051u64,
            "payment_status": "waiting",
            "pay_address": "bc1qexampleaddress",
            "price_amount": 50,
            "price_currency": "usd",
            "pay_amount": 0.0008,
            "actually_paid": 0,
            "pay_currency": "btc",
            "order_id": "order-42",
            "created_at": "2026-01-01T00:00:00.000Z",
            "updated_at": "2026-01-01T00:00:00.000Z",
            "expiration_estimate_date": "2026-01-02T00:00:00.000Z"
        })))
        .mount(&server)
        .await;

    let payment = client(&server)
        .create_payment(
            &CreatePayment::new(50.0, "usd", "btc")
                .order_id("order-42")
                .fixed_rate(true),
        )
        .await
        .expect("payment should be created");

    // The API sends numeric IDs; we keep them as strings, which is what paths want.
    assert_eq!(payment.payment_id.as_str(), "5077125051");
    assert_eq!(payment.payment_status, PaymentStatus::Waiting);
    assert_eq!(payment.next_action(), NextAction::AwaitTransfer);
    assert_eq!(payment.brief().next_action, "await_transfer");
}

#[test]
fn create_payment_serialises_the_api_field_name_for_fixed_rate() {
    // Regression: the request used to send `fixed_rate`, which the API ignores, so a "fixed"
    // payment silently ran on the floating rate and could expire mid-confirmation.
    let body = serde_json::to_value(CreatePayment::new(50.0, "usd", "btc").fixed_rate(true))
        .expect("request serialises");

    assert_eq!(body.get("is_fixed_rate"), Some(&json!(true)));
    assert_eq!(
        body.get("fixed_rate"),
        None,
        "the API does not read this key"
    );
}

#[test]
fn create_payment_reports_a_fixed_rate_payment_from_the_response() {
    // The create response echoes the flag; a floating quote must not read back as fixed.
    let fixing: Payment = serde_json::from_value(json!({
        "payment_id": "5077125051",
        "payment_status": "waiting",
        "pay_address": "bc1qexampleaddress",
        "price_amount": 50,
        "price_currency": "usd",
        "pay_amount": 0.0008,
        "pay_currency": "btc",
        "is_fixed_rate": true,
        "is_fee_paid_by_user": false
    }))
    .expect("response parses");

    assert_eq!(fixing.is_fixed_rate, Some(true));
    assert_eq!(fixing.is_fee_paid_by_user, Some(false));
}

#[tokio::test]
async fn status_tolerates_string_ids_and_numbers_sent_as_strings() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/payment/abc123"))
        .and(header("x-api-key", "test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "payment_id": "abc123",
            "payment_status": "partially_paid",
            "pay_amount": "0.001",
            "actually_paid": "0.0004",
            "price_amount": 20,
            "price_currency": "usd",
            "pay_currency": "btc",
            "order_id": 4711
        })))
        .mount(&server)
        .await;

    let payment = client(&server).payment("abc123").await.expect("status");

    assert_eq!(payment.payment_id.as_str(), "abc123");
    assert_eq!(payment.payment_status, PaymentStatus::PartiallyPaid);
    // 0.001 - 0.0004, with room for float noise.
    let due = payment.amount_due().expect("pay_amount is present");
    assert!((due - 0.0006).abs() < 1e-12, "unexpected amount due: {due}");
    // A number in a string field still becomes a usable order id.
    assert_eq!(payment.order_id.as_deref(), Some("4711"));
    assert_eq!(payment.next_action(), NextAction::CollectShortfall);
}

#[tokio::test]
async fn unknown_statuses_never_read_as_success() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/payment/77"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "payment_id": 77,
            "payment_status": "on_hold",
            "pay_amount": 1,
            "pay_currency": "btc"
        })))
        .mount(&server)
        .await;

    let payment = client(&server).payment("77").await.expect("status");

    assert_eq!(payment.payment_status.as_str(), "on_hold");
    assert!(!payment.payment_status.is_terminal());
    assert!(!payment.is_paid_in_full());
    // New statuses mean "wait", never "deliver".
    assert_eq!(payment.next_action(), NextAction::Monitor);
}

#[tokio::test]
async fn api_errors_keep_the_message_and_status() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/payment/999"))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(json!({"message": "Invalid API key"})),
        )
        .mount(&server)
        .await;

    let error = client(&server)
        .payment("999")
        .await
        .expect_err("should fail");

    match &error {
        Error::Api {
            status, message, ..
        } => {
            assert_eq!(*status, 401);
            assert_eq!(message, "Invalid API key");
        }
        other => panic!("expected an API error, got {other:?}"),
    }
    assert_eq!(error.status_code(), Some(401));
    assert!(!error.is_retryable());
    assert_eq!(error.kind(), "api");
}

#[tokio::test]
async fn html_error_pages_become_readable_api_errors() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/payment/1"))
        .respond_with(ResponseTemplate::new(502).set_body_string("<html>bad gateway</html>"))
        .mount(&server)
        .await;

    let error = client(&server).payment("1").await.expect_err("should fail");

    assert_eq!(error.status_code(), Some(502));
    assert!(error.to_string().contains("bad gateway"));
    assert!(error.is_retryable());
}

#[tokio::test]
async fn min_amount_builds_the_query_and_parses_the_answer() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/min-amount"))
        .and(query_param("currency_from", "btc"))
        .and(query_param("currency_to", "usd"))
        .and(query_param("is_fixed_rate", "true"))
        .and(query_param("fiat_equivalent", "usd"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "currency_from": "btc",
            "currency_to": "usd",
            "min_amount": 0.00017114,
            "fiat_equivalent": 0.005
        })))
        .mount(&server)
        .await;

    let min = client(&server)
        .min_amount(
            &MinAmountRequest::new("btc", "usd")
                .fixed_rate(true)
                .fiat_equivalent("usd"),
        )
        .await
        .expect("min amount");

    assert!((min.min_amount - 0.00017114).abs() < 1e-12);
    assert_eq!(min.fiat_equivalent, Some(0.005));
}

#[tokio::test]
async fn wait_returns_as_soon_as_the_payment_settles() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/payment/42"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "payment_id": 42,
            "payment_status": "finished",
            "pay_amount": 0.002,
            "actually_paid": 0.002,
            "pay_currency": "btc",
            "price_amount": 100,
            "price_currency": "usd"
        })))
        .mount(&server)
        .await;

    let options = WaitOptions::new(Duration::from_millis(10), Duration::from_secs(5));
    let payment = client(&server)
        .wait_for_payment("42", options)
        .await
        .expect("should settle");

    assert!(payment.is_paid_in_full());
    assert_eq!(payment.next_action(), NextAction::Fulfil);
}

#[tokio::test]
async fn wait_gives_up_with_the_last_status_it_saw() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/payment/43"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "payment_id": 43,
            "payment_status": "waiting",
            "pay_amount": 0.002,
            "pay_currency": "btc"
        })))
        .mount(&server)
        .await;

    let options = WaitOptions::new(Duration::from_millis(10), Duration::from_millis(60));
    let error = client(&server)
        .wait_for_payment("43", options)
        .await
        .expect_err("should time out");

    match error {
        Error::WaitTimeout { payment_id, last } => {
            assert_eq!(payment_id, "43");
            assert_eq!(last, PaymentStatus::Waiting);
        }
        other => panic!("expected a timeout, got {other:?}"),
    }
}

#[tokio::test]
async fn invalid_requests_fail_before_any_http_call() {
    // No mocks mounted: if this reached the network it would return a 404 instead.
    let server = MockServer::start().await;

    let error = client(&server)
        .create_payment(&CreatePayment::new(0.0, "usd", "btc"))
        .await
        .expect_err("zero amount should be rejected");
    assert!(matches!(error, Error::Invalid(_)));
    assert_eq!(error.kind(), "invalid");

    // Path tricks are rejected rather than pasted into the URL.
    let error = client(&server)
        .payment("../keys")
        .await
        .expect_err("bad id");
    assert!(matches!(error, Error::Invalid(_)));
}

#[tokio::test]
async fn a_client_without_a_key_says_so_instead_of_sending() {
    let server = MockServer::start().await;
    let client = ClientBuilder::new()
        .base_url(format!("{}/v1", server.uri()))
        .build()
        .expect("client builds without a key");

    let error = client.payment("1").await.expect_err("no key");
    assert!(matches!(error, Error::Invalid(_)));
    assert!(error.to_string().contains("API key"));
    assert!(!error.agent_hint().is_empty());
}

#[tokio::test]
async fn validate_address_reads_the_plain_ok_body() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/payout/validate-address"))
        .and(header("x-api-key", "test-key"))
        .and(body_json(json!({
            "address": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
            "currency": "usdcbase"
        })))
        // The live endpoint answers `200 OK` with the text `OK`, not JSON.
        .respond_with(ResponseTemplate::new(200).set_body_string("OK"))
        .expect(1)
        .mount(&server)
        .await;

    let checked = client(&server)
        .validate_payout_address(&ValidateAddressRequest::new(
            "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
            "usdcbase",
        ))
        .await
        .expect("valid address");

    assert!(checked.is_valid());
    assert_eq!(checked.message, "OK");
    assert_eq!(checked.currency, "usdcbase");
}

#[tokio::test]
async fn validate_address_surfaces_the_api_rejection() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/payout/validate-address"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "status": false,
            "statusCode": 400,
            "code": "BAD_ADDRESS_VALIDATION_REQUEST",
            "message": "Invalid payout address: USDCBASE 0xdeadbeef"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let error = client(&server)
        .validate_payout_address(&ValidateAddressRequest::new("0xdeadbeef", "usdcbase"))
        .await
        .expect_err("invalid address");

    match error {
        Error::Api {
            status, message, ..
        } => {
            assert_eq!(status, 400);
            assert!(message.contains("Invalid payout address"), "{message}");
        }
        other => panic!("expected an API error, got {other:?}"),
    }
}

#[tokio::test]
async fn validate_address_rejects_an_injected_address_without_a_round_trip() {
    let server = MockServer::start().await;
    // No mock mounted: any request would 404 and fail the test differently.
    let error = client(&server)
        .validate_payout_address(&ValidateAddressRequest::new("0x12\n34", "usdcbase"))
        .await
        .expect_err("whitespace must be refused locally");
    assert!(matches!(error, Error::Invalid(_)), "{error:?}");
}

#[test]
fn debug_output_never_contains_the_api_key() {
    let client = Client::new("super-secret-key").expect("client");
    let debug = format!("{client:?}");
    assert!(!debug.contains("super-secret-key"), "key leaked: {debug}");
}

#[test]
fn tool_definitions_look_like_function_calling_schemas() {
    let tools = nowpayments_agent_cli::agent::tool_definitions();
    let tools = tools.as_array().expect("array of tools");
    assert_eq!(tools.len(), 4);

    let names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(names.contains(&"create_payment"));
    assert!(names.contains(&"get_payment_status"));
    assert!(tools[0]["parameters"]["type"] == "object");
    assert!(nowpayments_agent_cli::agent::AGENT_GUIDE.contains("finished"));
}
