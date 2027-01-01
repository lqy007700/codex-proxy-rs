//! 通过回环 HTTP 验证授权凭据、原生请求与响应透传

use crate::{
    credential::refreshed_credential,
    profile::{self, ReleaseService},
    transport::{self, CloudCodeClient},
};
use futures::{StreamExt, TryStreamExt};
use gateway_core::{
    event::{EventSequenceValidator, GatewayEvent},
    lifecycle::{CancellationToken, Deadline},
    routing::UpstreamModelId,
};
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path, query_param},
};

#[tokio::test]
async fn oauth_refresh_and_native_generate_preserve_grant_profile_and_wire_payload() {
    let server = MockServer::start().await;
    let (origin, access_token) = refreshed_credential(&server).await;
    let profile =
        profile::default_profile(&ReleaseService::new(crate::support::profile::cache()).unwrap());
    // 官方 macOS arm64 Desktop 2.34.0 在默认参数下实际发送的已认证请求头
    let user_agent =
        "antigravity/hub/2.34.0 (aidev_client; os_type=darwin; arch=arm64; cl=1026637980)";
    let client = CloudCodeClient::new(&origin, None, &profile).unwrap();
    let post = |p| {
        Mock::given(method("POST"))
            .and(path(p))
            .and(header("authorization", "Bearer renewed-access"))
            .and(header("user-agent", user_agent))
            .and(header("accept", "*/*"))
            .and(header("accept-encoding", "gzip"))
    };
    post("/v1internal:loadCodeAssist")
        .and(wiremock::matchers::body_json(json!({"metadata":{}})))
        .respond_with(
            compressed_response(
                200,
                br#"{"cloudaicompanionProject":"project-1"}"#,
                "application/json",
            )
            .await,
        )
        .expect(1)
        .mount(&server)
        .await;
    post("/v1internal:fetchAvailableModels")
        .and(wiremock::matchers::body_json(
            json!({"project":"project-1"}),
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"models":{"fixture-model":{"displayName":"Fixture Model"}}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let catalog = client.catalog(&access_token).await.unwrap();
    assert_eq!(catalog.models["fixture-model"].name(), "Fixture Model");
    let body=br#"{ "contents":[{"parts":[{"functionResponse":{"name":"lookup","response":{"x":1}},"thoughtSignature":"opaque"}]}],"unknown":98765432109876543210987654,"systemInstruction":{"role":"system","extension":98765432109876543210987654,"parts":[{ "text" : "Client tool instructions", "extension":1e+09 },{"text":"Project rules"}]},"system_instruction":{"parts":[{"text":"old"}]} }"#;
    let reply = r#"{ "responseId":"r","candidates":[{"content":{"parts":[{"text":"hidden","thought":true},{"text":"ok"},{"functionCall":{"name":"lookup","args":{"text":"not output"}}}]},"finishReason":"STOP"},{"index":1,"content":{"parts":[{"text":"other candidate"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":4,"candidatesTokenCount":2},"extra":98765432109876543210987654 }"#;
    let received_body = move |r: &wiremock::Request| {
        let envelope: std::collections::BTreeMap<String, &serde_json::value::RawValue> =
            serde_json::from_slice(&r.body).unwrap();
        let request: std::collections::BTreeMap<String, &serde_json::value::RawValue> =
            serde_json::from_str(envelope["request"].get()).unwrap();
        let original: std::collections::BTreeMap<String, &serde_json::value::RawValue> =
            serde_json::from_slice(body).unwrap();
        let system: std::collections::BTreeMap<String, &serde_json::value::RawValue> =
            serde_json::from_str(request["systemInstruction"].get()).unwrap();
        let parts: Vec<&serde_json::value::RawValue> =
            serde_json::from_str(system["parts"].get()).unwrap();
        let prompt: serde_json::Value = serde_json::from_str(parts[0].get()).unwrap();
        request["contents"].get() == original["contents"].get()
            && request["unknown"].get() == original["unknown"].get()
            && !request.contains_key("system_instruction")
            && system["role"].get() == r#""system""#
            && system["extension"].get() == "98765432109876543210987654"
            && prompt["text"]
                .as_str()
                .unwrap()
                .starts_with("You are Antigravity,")
            && parts.len() == 3
            && parts[1].get() == r#"{ "text" : "Client tool instructions", "extension":1e+09 }"#
            && parts[2].get() == r#"{"text":"Project rules"}"#
    };
    post("/v1internal:generateContent")
        .and(received_body)
        .respond_with(
            compressed_response(
                200,
                format!(r#"{{"response":{reply}}}"#).as_bytes(),
                "application/json",
            )
            .await,
        )
        .expect(1)
        .mount(&server)
        .await;
    post("/v1internal:streamGenerateContent")
        .and(query_param("alt", "sse"))
        .and(received_body)
        .respond_with(
            compressed_response(
                200,
                format!("id: evt-1\ndata: {{\"response\":{reply}}}\n\n").as_bytes(),
                "text/event-stream",
            )
            .await,
        )
        .expect(1)
        .mount(&server)
        .await;
    for stream in [false, true] {
        let res = client
            .generate_with_credits(
                &catalog.project,
                "fixture-model",
                &access_token,
                body,
                stream.into(),
                &[],
                false,
            )
            .await
            .unwrap();
        let events = transport::events(
            res,
            transport::ResponseContext {
                stream,
                model: UpstreamModelId::new("fixture-model").unwrap(),
                deadline: Deadline::default(),
                cancel: CancellationToken::new(),
                token: access_token.clone(),
                pricing: None,
                started_at: std::time::Instant::now(),
            },
        )
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
        let facts: Vec<_> = events
            .iter()
            .flat_map(|event| event.canonical_facts())
            .collect();
        let mut validator = EventSequenceValidator::default();
        for fact in &facts {
            validator.observe(fact).unwrap();
        }
        assert!(matches!(facts.first(), Some(GatewayEvent::Started(_))));
        assert!(facts.iter().any(|fact| matches!(fact, GatewayEvent::Usage(u) if u.input_tokens == Some(4) && u.output_tokens == Some(2))));
        let text: String = facts
            .iter()
            .filter_map(|fact| match fact {
                GatewayEvent::TextDelta(delta) => Some(delta.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "ok");
        assert!(matches!(
            events.last().unwrap().canonical_facts(),
            [GatewayEvent::Completed(_)]
        ));
        let wire = events[0].wire_event().unwrap();
        if stream {
            assert!(
                std::str::from_utf8(wire.raw_sse_frame().unwrap())
                    .unwrap()
                    .contains(&format!("id: evt-1\ndata: {reply}\n\n"))
            );
        } else {
            assert_eq!(wire.raw_json_body().unwrap().as_ref(), reply.as_bytes());
        }
    }
}

#[tokio::test]
async fn streamed_text_is_projected_once_across_native_frames() {
    let server = MockServer::start().await;
    let profile =
        profile::default_profile(&ReleaseService::new(crate::support::profile::cache()).unwrap());
    let client = CloudCodeClient::new(&server.uri().parse().unwrap(), None, &profile).unwrap();
    let frames = [
        json!({"candidates":[{"content":{"parts":[{"text":""}]}}]}),
        json!({"responseId":"r","candidates":[{"content":{"parts":[{"text":"hidden","thought":true}]}}]}),
        json!({"candidates":[{"index":1,"content":{"parts":[{"text":"other"}]},"finishReason":"STOP"},{"index":0,"content":{"parts":[{"text":"O"}]}}]}),
        json!({"candidates":[{"index":0,"content":{"parts":[{"text":"K"}]},"finishReason":"STOP"}]}),
        json!({"usageMetadata":{"promptTokenCount":4,"candidatesTokenCount":2}}),
    ];
    let body: String = frames
        .iter()
        .map(|frame| format!("data: {{\"response\":{frame}}}\n\n"))
        .collect();
    Mock::given(path("/v1internal:streamGenerateContent"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .expect(1)
        .mount(&server)
        .await;
    let response = client
        .generate_with_credits("p", "m", "fixture", b"{}", true.into(), &[], false)
        .await
        .unwrap();
    let events = transport::events(
        response,
        transport::ResponseContext {
            stream: true,
            model: UpstreamModelId::new("m").unwrap(),
            deadline: Deadline::default(),
            cancel: CancellationToken::new(),
            token: "fixture".into(),
            pricing: None,
            started_at: std::time::Instant::now(),
        },
    )
    .try_collect::<Vec<_>>()
    .await
    .unwrap();
    let mut validator = EventSequenceValidator::default();
    let mut text = String::new();
    let mut content_count = 0;
    for fact in events.iter().flat_map(|event| event.canonical_facts()) {
        validator.observe(fact).unwrap();
        match fact {
            GatewayEvent::ContentAdded(_) => content_count += 1,
            GatewayEvent::TextDelta(delta) => text.push_str(&delta.text),
            _ => {}
        }
    }
    assert_eq!(content_count, 1);
    assert_eq!(text, "OK");
    let timings: Vec<_> = events
        .iter()
        .filter_map(|event| event.response_observation())
        .map(|observation| observation.timings())
        .collect();
    assert!(timings[0].headers_ms.is_some());
    assert!(timings[0].first_event_ms.is_some());
    assert!(timings[0].first_token_ms.is_none());
    assert!(timings[1].first_reasoning_ms.is_some());
    assert!(timings[1].first_text_ms.is_none());
    assert!(timings[2].first_text_ms.is_some());
    let wire: Vec<_> = events
        .iter()
        .filter_map(|event| event.wire_event())
        .collect();
    assert_eq!(wire.len(), frames.len());
    for (wire, frame) in wire.iter().zip(frames) {
        assert_eq!(
            wire.raw_sse_frame().unwrap().as_ref(),
            format!("data: {frame}\n\n").as_bytes()
        );
    }
}

#[tokio::test]
async fn incomplete_native_stream_and_redirect_are_rejected() {
    let server = MockServer::start().await;
    let profile =
        profile::default_profile(&ReleaseService::new(crate::support::profile::cache()).unwrap());
    let client = CloudCodeClient::new(&server.uri().parse().unwrap(), None, &profile).unwrap();
    Mock::given(path("/v1internal:streamGenerateContent")).respond_with(ResponseTemplate::new(200).set_body_raw("data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"partial\"}]}}]}}\n\n","text/event-stream")).mount(&server).await;
    let res = client
        .generate_with_credits("p", "m", "fixture", b"{}", true.into(), &[], false)
        .await
        .unwrap();
    let result = transport::events(
        res,
        transport::ResponseContext {
            stream: true,
            model: UpstreamModelId::new("m").unwrap(),
            deadline: Deadline::default(),
            cancel: CancellationToken::new(),
            token: "fixture".into(),
            pricing: None,
            started_at: std::time::Instant::now(),
        },
    )
    .try_collect::<Vec<_>>()
    .await;
    assert_eq!(
        result.unwrap_err().kind(),
        gateway_core::error::ProviderErrorKind::Protocol
    );
    let other = MockServer::start().await;
    Mock::given(path("/v1internal:generateContent"))
        .respond_with(ResponseTemplate::new(307).insert_header("Location", other.uri()))
        .mount(&server)
        .await;
    assert!(
        client
            .generate_with_credits("p", "m", "fixture", b"{}", false.into(), &[], false)
            .await
            .is_err()
    );
    assert!(other.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn incomplete_stream_never_emits_a_calculated_cost() {
    let server = MockServer::start().await;
    let frame = json!({"response":{
        "candidates":[{"content":{"parts":[{"text":"partial"}]}}],
        "usageMetadata":{"promptTokenCount":100,"candidatesTokenCount":20}
    }});
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(format!("data: {frame}\n\n"), "text/event-stream"),
        )
        .mount(&server)
        .await;
    let response = reqwest::get(server.uri()).await.unwrap();
    let events = transport::events(
        response,
        transport::ResponseContext {
            stream: true,
            model: UpstreamModelId::new("fixture-model").unwrap(),
            deadline: Deadline::default(),
            cancel: CancellationToken::new(),
            token: "fixture".into(),
            pricing: Some(crate::billing_tests::pricing()),
            started_at: std::time::Instant::now(),
        },
    )
    .collect::<Vec<_>>()
    .await;
    assert_eq!(
        events.last().unwrap().as_ref().unwrap_err().kind(),
        gateway_core::error::ProviderErrorKind::Protocol
    );
    assert!(
        !events
            .iter()
            .filter_map(|event| event.as_ref().ok())
            .flat_map(|event| event.canonical_facts())
            .any(|fact| matches!(fact, GatewayEvent::CalculatedCost(_)))
    );
}

async fn compressed_response(status: u16, body: &[u8], media: &str) -> ResponseTemplate {
    use tokio::io::AsyncWriteExt;
    let mut compressed = Vec::new();
    // 覆盖多个 gzip member，后半段包含协议完成与用量，不能被解码器提前截断
    for part in body.chunks(body.len().div_ceil(2)) {
        let mut encoder = async_compression::tokio::write::GzipEncoder::new(Vec::new());
        encoder.write_all(part).await.unwrap();
        encoder.shutdown().await.unwrap();
        compressed.extend(encoder.into_inner());
    }
    ResponseTemplate::new(status)
        .insert_header("content-encoding", "gzip")
        .set_body_raw(compressed, media)
}

#[tokio::test]
async fn compressed_control_responses_keep_errors_and_decoded_size_limits() {
    use gateway_core::error::ProviderErrorKind;
    let server = MockServer::start().await;
    let profile =
        profile::default_profile(&ReleaseService::new(crate::support::profile::cache()).unwrap());
    let client = CloudCodeClient::new(&server.uri().parse().unwrap(), None, &profile).unwrap();
    Mock::given(path("/v1internal:loadCodeAssist"))
        .respond_with(
            compressed_response(
                429,
                br#"{"error":{"message":"fixture quota"}}"#,
                "application/json",
            )
            .await,
        )
        .mount(&server)
        .await;
    let error = client.catalog("fixture").await.err().unwrap();
    assert_eq!(error.kind(), ProviderErrorKind::RateLimited);
    assert_eq!(error.upstream_status(), Some(429));
    server.reset().await;
    Mock::given(path("/v1internal:loadCodeAssist"))
        .respond_with(
            compressed_response(200, &vec![b' '; 8 * 1024 * 1024 + 1], "application/json").await,
        )
        .mount(&server)
        .await;
    let error = client.catalog("fixture").await.err().unwrap();
    assert_eq!(error.kind(), ProviderErrorKind::MessageTooBig);
    server.reset().await;
    Mock::given(path("/v1internal:loadCodeAssist"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-encoding", "gzip")
                .set_body_raw("invalid gzip", "application/json"),
        )
        .mount(&server)
        .await;
    let error = client.catalog("fixture").await.err().unwrap();
    assert_eq!(error.kind(), ProviderErrorKind::Transport);
}

#[tokio::test]
async fn oauth_web_search_keeps_explicit_client_values_and_filters_account_headers() {
    use gateway_core::engine::middleware::MiddlewareHeader;

    let server = MockServer::start().await;
    let origin = url::Url::parse(&server.uri()).unwrap();
    let mut profile =
        profile::default_profile(&ReleaseService::new(crate::support::profile::cache()).unwrap());
    profile.passthrough = true;
    let client = CloudCodeClient::new(&origin, None, &profile).unwrap();
    Mock::given(method("POST"))
        .and(path("/v1internal:generateContent"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    let headers = [
        ("user-agent", "fixture-client/1.6.1"),
        ("x-goog-api-client", "fixture-client/1.6.1"),
        ("x-goog-authuser", "caller-user"),
        ("x-goog-quota-user", "caller-quota"),
    ]
    .map(|(name, value)| MiddlewareHeader::new(name, bytes::Bytes::from_static(value.as_bytes())));
    client
        .generate_with_credits(
            "fixture-project",
            "fixture-model",
            "fixture-access",
            br#"{"sessionId":"explicit-session","contents":[]}"#,
            crate::transport::GenerateMode::WebSearch,
            &headers,
            false,
        )
        .await
        .unwrap();

    let requests = server.received_requests().await.unwrap();
    let request = &requests[0];
    assert_eq!(request.headers["authorization"], "Bearer fixture-access");
    assert_eq!(request.headers["user-agent"], "fixture-client/1.6.1");
    assert_eq!(request.headers["x-goog-api-client"], "fixture-client/1.6.1");
    assert!(!request.headers.contains_key("x-goog-authuser"));
    assert!(!request.headers.contains_key("x-goog-quota-user"));
    let body = request.body_json::<serde_json::Value>().unwrap();
    assert_eq!(body["requestType"], "web_search");
    assert_eq!(body["request"]["sessionId"], "explicit-session");
}

#[tokio::test]
async fn native_agent_ids_follow_the_trajectory_without_overwriting_client_values() {
    use crate::transport::GenerateMode;
    let server = MockServer::start().await;
    let profile =
        profile::default_profile(&ReleaseService::new(crate::support::profile::cache()).unwrap());
    let client = CloudCodeClient::new(&server.uri().parse().unwrap(), None, &profile).unwrap();
    for (action, media) in [
        ("generateContent", "application/json"),
        ("streamGenerateContent", "text/event-stream"),
    ] {
        Mock::given(path(format!("/v1internal:{action}")))
            .respond_with(ResponseTemplate::new(200).set_body_raw("{}", media))
            .mount(&server)
            .await;
    }
    let cascade = "00000000-0000-4000-8000-000000000001";
    let trajectory = "00000000-0000-4000-8000-000000000002";
    let mut labels = json!({"cascade_id":cascade,"trajectory_id":trajectory,"request_id":"unchanged",
        "trajectory_source":"CORTEX_TRAJECTORY_SOURCE_CASCADE_CLIENT", "last_step_index":"0"});
    for (mode, index, field, expected) in [
        (GenerateMode::Json, "0", None, Some(1)),
        (GenerateMode::Stream, "3", None, Some(4)),
        (GenerateMode::Json, "5", Some("sessionId"), Some(6)),
        (GenerateMode::Json, "6", Some("session_id"), Some(7)),
        (GenerateMode::Json, "4294967295", None, None),
        (GenerateMode::TranslatedJson, "0", None, None),
        (GenerateMode::TranslatedStream, "0", None, None),
        (GenerateMode::WebSearch, "0", None, None),
        (GenerateMode::Json, "8", None, Some(9)),
    ] {
        labels["last_step_index"] = json!(index);
        if index == "8" {
            labels["trajectory_source"] = json!("CORTEX_TRAJECTORY_SOURCE_CLI");
        }
        let mut body = json!({"labels":labels, "contents":[]});
        if let Some(key) = field {
            body[key] = json!("explicit");
        }
        client
            .generate_with_credits(
                "p",
                "m",
                "fixture",
                &serde_json::to_vec(&body).unwrap(),
                mode,
                &[],
                false,
            )
            .await
            .unwrap();
        let sent: serde_json::Value = server
            .received_requests()
            .await
            .unwrap()
            .last()
            .unwrap()
            .body_json()
            .unwrap();
        let inner = &sent["request"];
        assert_eq!(inner["labels"], labels);
        assert!(inner.get("requestId").is_none());
        if let Some(step) = expected {
            let id = sent["requestId"].as_str().unwrap();
            assert!(id.starts_with(&format!("agent/{cascade}/")));
            assert!(id.ends_with(&format!("/{trajectory}/{step}")));
            if let Some(key) = field {
                assert_eq!(inner[key], "explicit");
                assert_eq!(inner.get("sessionId"), body.get("sessionId"));
            } else {
                assert_eq!(inner["sessionId"], "-2808184598273927518");
            }
        } else {
            assert!(sent.get("requestId").is_none());
            assert!(inner.get("sessionId").is_none());
        }
    }
    let duplicate = format!(r#"{{"labels":{{}},"labels":{labels}}}"#);
    client
        .generate_with_credits(
            "p",
            "m",
            "fixture",
            duplicate.as_bytes(),
            GenerateMode::Json,
            &[],
            false,
        )
        .await
        .unwrap();
    let sent: serde_json::Value = server
        .received_requests()
        .await
        .unwrap()
        .last()
        .unwrap()
        .body_json()
        .unwrap();
    assert!(sent.get("requestId").is_none());
    assert!(sent["request"].get("sessionId").is_none());
}

#[tokio::test]
async fn credit_setting_controls_outbound_envelope() {
    let server = MockServer::start().await;
    let origin = url::Url::parse(&server.uri()).unwrap();
    let profile =
        profile::default_profile(&ReleaseService::new(crate::support::profile::cache()).unwrap());
    let client = CloudCodeClient::new(&origin, None, &profile).unwrap();
    Mock::given(method("POST"))
        .and(path("/v1internal:generateContent"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(2)
        .mount(&server)
        .await;
    for enabled in [false, true] {
        client
            .generate_with_credits("p", "m", "fixture", b"{}", false.into(), &[], enabled)
            .await
            .unwrap();
    }
    let requests = server.received_requests().await.unwrap();
    let first: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    let second: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert!(first.get("enabledCreditTypes").is_none());
    assert_eq!(second["enabledCreditTypes"], json!(["GOOGLE_ONE_AI"]));
}

#[tokio::test]
async fn catalog_preserves_first_model_order_and_reads_old_catalogs() {
    let server = MockServer::start().await;
    Mock::given(path("/v1internal:loadCodeAssist"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"cloudaicompanionProject":"p"})),
        )
        .mount(&server)
        .await;
    Mock::given(path("/v1internal:fetchAvailableModels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models": {},
            "agentModelSorts": [{"groups": [{"modelIds": ["z", "a"]}, {"modelIds": ["z", "b"]}]}],
            "imageGenerationModelIds": ["image", "a"]
        })))
        .mount(&server)
        .await;
    let profile =
        profile::default_profile(&ReleaseService::new(crate::support::profile::cache()).unwrap());
    let client = CloudCodeClient::new(&server.uri().parse().unwrap(), None, &profile).unwrap();
    let catalog = client.catalog("fixture").await.unwrap();
    assert_eq!(
        catalog.agent_model_order.unwrap(),
        std::collections::BTreeMap::from([
            ("z".into(), 0),
            ("a".into(), 1),
            ("b".into(), 2),
            ("image".into(), 3)
        ])
    );
    let old: transport::Catalog =
        serde_json::from_value(json!({"project":"p", "models":{}})).unwrap();
    assert!(old.agent_model_order.is_none());
    let old: transport::Catalog = serde_json::from_value(json!({
        "project":"p", "models":{}, "agentModelOrder":{"z":0,"a":1}
    }))
    .unwrap();
    assert_eq!(old.agent_model_order.unwrap()["z"], 0);
}
