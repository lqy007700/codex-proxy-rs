//! 隐私规则在真实 HTTP、WebSocket 和发送前拒绝边界的合同

use super::*;
use crate::transport::privacy::{policy, rule};
use gateway_core::settings::privacy::{CodexPrivacyPolicy, PrivacyAction, PrivacyScope};

fn privacy_context(policy: &CodexPrivacyPolicy, fallback: bool) -> AttemptContext {
    let context = AttemptContext::new(
        RequestAttemptContext::new(
            ModelRequestId::new("req_privacy").unwrap(),
            ClientApiKeyId::new("key_openai_contract").unwrap(),
        )
        .with_privacy(Some(
            provider_openai::transport::privacy::compile(policy).unwrap(),
        )),
        NonZeroU32::MIN,
        SystemTime::now() + Duration::from_secs(30),
        account_policy(),
        AccountAttemptContext::new(BTreeSet::new(), None, None)
            .with_account_scope(contract_account_scope()),
        None,
        CancellationToken::new(),
    );
    if fallback {
        context.with_transport(AttemptTransport::Fallback)
    } else {
        context
    }
}

fn outbound_policy(aggregate: bool) -> CodexPrivacyPolicy {
    let mut auth = rule(
        PrivacyScope::RequestHeader,
        "authorization",
        PrivacyAction::SetValue,
    );
    auth.steps[0].value = json!("Bearer configured-synthetic-token");
    let mut input = rule(
        PrivacyScope::RequestBody,
        "$.input[0].content[0].text",
        PrivacyAction::RegexReplace,
    );
    input.id = "input".into();
    input.steps[0].pattern = Some("hello".into());
    input.steps[0].replacement = "hellohello".into();
    let mut metadata = rule(
        PrivacyScope::TurnMetadata,
        "$.workspaces",
        PrivacyAction::RemoveField,
    );
    metadata.id = "metadata".into();
    let mut originator = rule(
        PrivacyScope::RequestBody,
        "$.client_metadata.originator",
        PrivacyAction::RegexReplace,
    );
    originator.id = "originator".into();
    originator.steps[0].pattern = Some(wire_profile().snapshot().originator);
    originator.steps[0].replacement = "privacy-override".into();
    if aggregate {
        auth.steps.extend(input.steps);
        auth.steps.extend(metadata.steps);
        auth.steps.extend(originator.steps);
        policy(vec![auth])
    } else {
        policy(vec![auth, input, metadata, originator])
    }
}

fn metadata_operation() -> Operation {
    let header =
        json!({"workspaces":{"/home/alex/private":{}},"request_kind":"turn","header_only":true});
    let client = json!({"workspaces":{"/home/alex/private":{}},"tool_namespaces_info":{"tools":["example"]}});
    let body = json!({"model":"gpt-5.4","input":"hello","turnMetadata":header.to_string(),
        "client_metadata":{"originator":"codex_exec","x-codex-turn-metadata":client.to_string()}});
    Operation::Generate(GenerateRequest::from_protocol_payload(
        ProtocolPayload::json_object("openai", body.as_object().unwrap().clone()).unwrap(),
    ))
}

fn assert_metadata_filtered(raw: &str, client_copy: bool) {
    let metadata: Value = serde_json::from_str(raw).unwrap();
    assert!(metadata.get("workspaces").is_none());
    if client_copy {
        assert_eq!(
            metadata["tool_namespaces_info"],
            json!({"tools":["example"]})
        );
        assert!(metadata.get("header_only").is_none());
    } else {
        assert_eq!(metadata["header_only"], true);
        assert!(metadata.get("tool_namespaces_info").is_none());
    }
}

#[tokio::test]
async fn privacy_json_endpoints_preserve_untouched_bytes_and_rewrite_matched_body() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_provider_contract").await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"output":"ok"})))
        .mount(&server)
        .await;
    let provider = provider_with_base_url(&store, server.uri());
    let raw = Bytes::from_static(
        br#"{ "id":"search", "workspaces":{"/private":{"first":1,"second":2}}, "future":1, "future":2 }"#,
    );
    for (change_body, cancel_edits) in [(false, false), (false, true), (true, false)] {
        let mut config = outbound_policy(false);
        config.rules.truncate(1);
        if cancel_edits {
            for value in [3, 2] {
                let mut set = rule(
                    PrivacyScope::RequestBody,
                    "$.future",
                    PrivacyAction::SetValue,
                );
                set.steps[0].value = json!(value);
                config.rules[0].steps.extend(set.steps);
            }
            let mut reorder = rule(
                PrivacyScope::RequestBody,
                r#"$.workspaces["/private"]"#,
                PrivacyAction::SetValue,
            );
            reorder.steps[0].value = json!({"second":2,"first":1});
            config.rules[0].steps.extend(reorder.steps);
        }
        if change_body {
            let mut remove = rule(
                PrivacyScope::RequestBody,
                "$.workspaces",
                PrivacyAction::RemoveField,
            );
            remove.id = "remove-workspace".into();
            config.rules.push(remove);
        }
        let operation = Operation::Search(StandaloneSearchRequest::from_raw_json(
            RawJsonPayload::new("openai", raw.clone()).unwrap(),
        ));
        let mut stream = provider
            .clone()
            .execute(
                planned_provider_endpoint_request("openai", operation),
                privacy_context(&config, false),
            )
            .await
            .unwrap();
        while let Some(event) = stream.next().await {
            event.unwrap();
        }
        let requests = server.received_requests().await.unwrap();
        let sent = requests.last().unwrap();
        assert_eq!(
            sent.headers["authorization"],
            "Bearer configured-synthetic-token"
        );
        if change_body {
            let mut value: Value = serde_json::from_slice(&sent.body).unwrap();
            assert_scoped_id(value["id"].as_str().unwrap(), "search");
            value.as_object_mut().unwrap().remove("id");
            assert_eq!(value, json!({"future":2}));
        } else {
            assert_scoped_search_body(&sent.body, &raw);
        }
    }
}

#[tokio::test]
async fn privacy_rewrites_final_http_headers_and_body_once_per_attempt() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_provider_contract").await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(CAPTURE_COMPLETED_SSE),
        )
        .mount(&server)
        .await;
    let provider = provider_with_base_url(&store, server.uri());
    let operation = metadata_operation();
    for aggregate in [false, true] {
        let mut stream = provider
            .clone()
            .execute(
                planned_request("openai", operation.clone()),
                privacy_context(&outbound_policy(aggregate), true),
            )
            .await
            .unwrap();
        while let Some(event) = stream.next().await {
            event.unwrap();
        }
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests {
        let body = captured_request_body(&request);
        assert_metadata_filtered(
            request.headers["x-codex-turn-metadata"].to_str().unwrap(),
            false,
        );
        assert_metadata_filtered(
            body["client_metadata"]["x-codex-turn-metadata"]
                .as_str()
                .unwrap(),
            true,
        );
        assert_eq!(
            request.headers["authorization"],
            "Bearer configured-synthetic-token"
        );
        assert_eq!(body["input"][0]["content"][0]["text"], "hellohello");
        assert_eq!(body["client_metadata"]["originator"], "privacy-override");
    }
}

#[tokio::test]
async fn privacy_rejection_is_not_sent_and_cannot_retry_or_rotate() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_provider_contract").await;
    let server = MockServer::start().await;
    let mut invalid_target = rule(
        PrivacyScope::RequestBody,
        "$.input[0].content[0].text",
        PrivacyAction::SetValue,
    );
    invalid_target.steps[0].value = json!(42);
    let provider = provider_with_base_url(&store, server.uri());
    let result = provider
        .execute(
            planned_request("openai", generate_operation()),
            privacy_context(&policy(vec![invalid_target]), true),
        )
        .await;
    let error = match result {
        Err(error) => error,
        Ok(mut stream) => stream.next().await.unwrap().err().unwrap(),
    };
    assert_eq!(error.kind(), ProviderErrorKind::InvalidRequest);
    assert_eq!(error.send_state(), UpstreamSendState::NotSent);
    assert!(error.retry_is_prohibited());
    let visible = error.client_visible_upstream_error().unwrap();
    assert_eq!(visible.code(), Some("privacy_policy_rejected"));
    assert_eq!(visible.error_type(), Some("invalid_request_error"));
    assert_eq!(
        visible.message(),
        "A gateway privacy rule could not process this request."
    );
    assert!(!visible.message().contains("$.input"));
    assert_eq!(
        error.diagnostic().unwrap().code(),
        Some("privacy_policy_rejected")
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn privacy_rewrites_websocket_handshake_and_frame_once() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_provider_contract").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let captured = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket =
            crate::transport::accept_codex_test_websocket_with(stream, |request, response| {
                assert_eq!(
                    request.headers()["authorization"],
                    "Bearer configured-synthetic-token"
                );
                assert_metadata_filtered(
                    request.headers()["x-codex-turn-metadata"].to_str().unwrap(),
                    false,
                );
                response.headers_mut().insert(
                    "sec-websocket-extensions",
                    "permessage-deflate".parse().unwrap(),
                );
            })
            .await;
        let frame = socket.next().await.unwrap().unwrap().into_text().unwrap();
        let body: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(body["client_metadata"]["originator"], "privacy-override");
        assert_metadata_filtered(
            body["client_metadata"]["x-codex-turn-metadata"]
                .as_str()
                .unwrap(),
            true,
        );
        assert_eq!(body["input"][0]["content"][0]["text"], "hellohello");
        socket.send(Message::Text(json!({"type":"response.completed","response":{"id":"resp_privacy","model":"gpt-5.4","status":"completed","output":[],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}).to_string().into())).await.unwrap();
    });
    let provider = provider_with_base_url(&store, format!("http://{address}"));
    let mut stream = provider
        .execute(
            planned_request("openai", metadata_operation()),
            privacy_context(&outbound_policy(true), false),
        )
        .await
        .unwrap();
    while let Some(event) = stream.next().await {
        event.unwrap();
    }
    captured.await.unwrap();
}

#[tokio::test]
async fn privacy_large_images_are_sanitized_once_on_websocket_size_fallback() {
    const IMAGE_BYTES: usize = 9 * 1024 * 1024;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let captured = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket =
            crate::transport::accept_codex_test_websocket_with(socket, |request, response| {
                assert_metadata_filtered(
                    request.headers()["x-codex-turn-metadata"].to_str().unwrap(),
                    false,
                );
                response.headers_mut().insert(
                    "x-codex-websocket-max-message-bytes",
                    "16777216".parse().unwrap(),
                );
            })
            .await;
        while let Some(Ok(message)) = websocket.next().await {
            assert!(!message.is_text());
        }
        let (mut http, _) = listener.accept().await.unwrap();
        let request = crate::transport::read_http_request_with_body(&mut http).await;
        let separator = request
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .unwrap();
        let headers = std::str::from_utf8(&request[..separator]).unwrap();
        let metadata = headers
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("x-codex-turn-metadata"))
            .unwrap()
            .1
            .trim();
        assert_metadata_filtered(metadata, false);
        let body: Value = serde_json::from_reader(
            zstd::stream::read::Decoder::new(&request[separator + 4..]).unwrap(),
        )
        .unwrap();
        let item = &body["input"][0];
        assert!(item.get("private").is_none());
        assert!(item.get("prompt_cache_breakpoint").is_none());
        let parts = item["content"].as_array().unwrap();
        assert_eq!(parts.len(), 5);
        assert_eq!(parts[0]["text"], "hellohello");
        for part in &parts[1..] {
            assert!(part.get("prompt_cache_breakpoint").is_none());
            assert_eq!(
                part["image_url"]
                    .as_str()
                    .unwrap()
                    .strip_prefix("data:image/png;base64,")
                    .unwrap()
                    .len(),
                IMAGE_BYTES
            );
        }
        http.write_all(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            CAPTURE_COMPLETED_SSE.len(), CAPTURE_COMPLETED_SSE,
        ).as_bytes()).await.unwrap();
    });
    let store = Arc::new(MemoryAccountStore::default());
    let account = "acct_provider_contract";
    create_account(&store, account).await;
    let provider = provider_with_base_url(&store, format!("http://{address}"));
    let Operation::Generate(template) = metadata_operation() else {
        unreachable!()
    };
    let mut body = template.protocol_payload().body().clone();
    let mut parts = vec![json!({"type":"input_text","text":"hello"})];
    for _ in 0..4 {
        let url = format!("data:image/png;base64,{}", "A".repeat(IMAGE_BYTES));
        parts.push(json!({"type":"input_image","image_url":url,"prompt_cache_breakpoint":null}));
    }
    body.insert(
        "input".into(),
        json!([{
            "role":"user","private":true,"content":parts,"prompt_cache_breakpoint":null
        }]),
    );
    body.insert("stream".into(), json!(true));
    body.insert("store".into(), json!(false));
    let request = GenerateRequest::from_protocol_payload(
        ProtocolPayload::json_object("openai", body).unwrap(),
    )
    .with_provider_session_state(
        ProviderSessionState::new(
            "openai",
            Map::from_iter([
                ("account_id".into(), json!(account)),
                ("conversation_id".into(), json!("privacy-large")),
                ("continuation_scope".into(), json!("persisted")),
            ]),
        )
        .unwrap(),
    );
    let mut config = outbound_policy(true);
    config.rules[0].steps.extend(
        rule(
            PrivacyScope::RequestBody,
            "$.input[*].private",
            PrivacyAction::RemoveField,
        )
        .steps,
    );
    let mut stream = provider
        .execute(
            planned_request("openai", Operation::Generate(request)),
            privacy_context(&config, false),
        )
        .await
        .unwrap();
    // 创建流时只声明首选传输，轮询后才握手并按实际帧大小决定是否回退
    assert_eq!(stream.metadata().transport().as_str(), "websocket");
    let mut actual = None;
    while let Some(event) = stream.next().await {
        if let Some(observation) = event.unwrap().response_observation() {
            actual = Some(observation.transport().as_str().to_owned());
        }
    }
    assert_eq!(actual.as_deref(), Some("http_sse"));
    captured.await.unwrap();
}

#[tokio::test]
async fn pooled_websocket_delta_falls_back_with_full_history_and_one_metadata_edit() {
    let store = Arc::new(MemoryAccountStore::default());
    let account = "acct_provider_contract";
    create_account(&store, account).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let history = json!([{"role":"user","content":"first"},{"role":"user","content":"next"}]);
    let expected = history.clone();
    let captured = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = crate::transport::accept_codex_test_websocket(socket).await;
        let first = ws.next().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&first).unwrap()["input"],
            json!([expected[0]])
        );
        ws.send(Message::Text(
            json!({"type":"response.completed","response":{
                "id":"resp_baseline","model":"gpt-5.4","status":"completed","output":[]
            }})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let delta = ws.next().await.unwrap().unwrap().into_text().unwrap();
        let delta: Value = serde_json::from_str(&delta).unwrap();
        assert_eq!(delta["previous_response_id"], "resp_baseline");
        assert_eq!(delta["input"], json!([expected[1]]));
        ws.close(Some(CloseFrame {
            code: CloseCode::Size,
            reason: "message too big".into(),
        }))
        .await
        .unwrap();
        let (mut http, _) = listener.accept().await.unwrap();
        let raw = crate::transport::read_http_request_with_body(&mut http).await;
        let offset = raw
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .unwrap()
            + 4;
        let body: Value =
            serde_json::from_reader(zstd::stream::read::Decoder::new(&raw[offset..]).unwrap())
                .unwrap();
        assert_eq!(body["input"], expected);
        assert!(body.get("previous_response_id").is_none());
        for request in [&delta, &body] {
            let metadata: Value = serde_json::from_str(
                request["client_metadata"]["x-codex-turn-metadata"]
                    .as_str()
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(metadata["label"], "onceonce");
        }
        http.write_all(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            CAPTURE_COMPLETED_SSE.len(), CAPTURE_COMPLETED_SSE,
        ).as_bytes()).await.unwrap();
    });
    // 正文规则禁止自动增量，使用可重复命中的 metadata 规则验证回退不会叠加改写
    let mut edit = rule(
        PrivacyScope::TurnMetadata,
        "$.label",
        PrivacyAction::RegexReplace,
    );
    edit.steps[0].pattern = Some("once".into());
    edit.steps[0].replacement = "onceonce".into();
    let config = policy(vec![edit]);
    let provider = provider_with_base_url(&store, format!("http://{address}"));
    for count in 1..=2 {
        let body = json!({
            "model":"gpt-5.4","stream":true,"store":false,"input":&history.as_array().unwrap()[..count],
            "client_metadata":{"x-codex-turn-metadata":json!({"label":"once"}).to_string()}
        });
        // 池键来自已保存的会话，增量历史还要求客户端明确提供相同的逻辑线程
        let request = GenerateRequest::from_protocol_payload(
            ProtocolPayload::json_object("openai", body.as_object().unwrap().clone())
                .unwrap()
                .with_context(Map::from_iter([
                    ("session_id".into(), json!("privacy-delta")),
                    ("thread_id".into(), json!("privacy-delta")),
                ])),
        )
        .with_provider_session_state(
            ProviderSessionState::new(
                "openai",
                Map::from_iter([
                    ("account_id".into(), json!(account)),
                    ("conversation_id".into(), json!("privacy-delta")),
                    ("continuation_scope".into(), json!("persisted")),
                ]),
            )
            .unwrap(),
        );
        let mut stream = provider
            .clone()
            .execute(
                planned_request("openai", Operation::Generate(request)),
                privacy_context(&config, false),
            )
            .await
            .unwrap();
        timeout(Duration::from_secs(10), async {
            while let Some(event) = stream.next().await {
                event.unwrap();
            }
        })
        .await
        .unwrap();
    }
    captured.await.unwrap();
}

#[tokio::test]
async fn privacy_header_change_isolates_websocket_then_reuses_stable_headers() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_provider_contract").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let captured = tokio::spawn(async move {
        let mut sockets = Vec::new();
        let mut cache_keys = Vec::new();
        let mut session_headers = Vec::new();
        for (expected, trace, requests) in [
            ("Bearer first-synthetic-token", "first-trace", 1),
            ("Bearer second-synthetic-token", "second-trace", 2),
        ] {
            let (stream, _) = timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut socket =
                crate::transport::accept_codex_test_websocket_with(stream, |request, response| {
                    assert_eq!(request.headers()["authorization"], expected);
                    assert_eq!(request.headers()["sentry-trace"], trace);
                    assert_eq!(
                        request.headers()["baggage"],
                        format!("sentry-trace_id={trace}")
                    );
                    session_headers.push(request.headers()["session-id"].clone());
                    response.headers_mut().insert(
                        "sec-websocket-extensions",
                        "permessage-deflate".parse().unwrap(),
                    );
                })
                .await;
            for _ in 0..requests {
                let frame = timeout(Duration::from_secs(5), socket.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap()
                    .into_text()
                    .unwrap();
                let body: Value = serde_json::from_str(&frame).unwrap();
                assert_eq!(body["input"][0]["content"][0]["text"], "hellohello");
                cache_keys.push(body["prompt_cache_key"].as_str().unwrap().to_owned());
                socket.send(Message::Text(json!({"type":"response.completed","response":{"id":format!("resp_privacy_pool_{}",cache_keys.len()),"model":"gpt-5.4","status":"completed","output":[]}}).to_string().into())).await.unwrap();
            }
            // 保留第一条连接，确保下一次握手是池隔离的结果而非断线重连
            sockets.push(socket);
        }
        assert_eq!(session_headers[0], session_headers[1]);
        assert_eq!(cache_keys.len(), 3);
        assert!(cache_keys.iter().all(|key| key == &cache_keys[0]));
        sockets
    });
    let provider = provider_with_base_url(&store, format!("http://{address}"));
    for (token, trace) in [
        ("Bearer first-synthetic-token", Some("first-trace")),
        ("Bearer second-synthetic-token", Some("second-trace")),
        ("Bearer second-synthetic-token", None),
    ] {
        let mut config = outbound_policy(true);
        config.rules[0].steps[0].value = json!(token);
        let original = generate_with_session_context("privacy-pool", Some("privacy-thread"), None);
        let mut body = original.protocol_payload().body().clone();
        body.insert("prompt_cache_key".into(), json!("privacy-pool-cache"));
        let mut context = original.protocol_payload().context().clone();
        if let Some(trace) = trace {
            context.insert(
                "opaque_request_headers".into(),
                json!([
                    ["sentry-trace", STANDARD.encode(trace)],
                    [
                        "baggage",
                        STANDARD.encode(format!("sentry-trace_id={trace}"))
                    ]
                ]),
            );
        }
        let operation = Operation::Generate(
            GenerateRequest::from_protocol_payload(
                ProtocolPayload::json_object("openai", body)
                    .unwrap()
                    .with_context(context),
            )
            .with_provider_session_state(
                ProviderSessionState::new(
                    "openai",
                    json!({
                        "account_id":"acct_provider_contract",
                        "conversation_id":"privacy-pool",
                        "continuation_scope":"persisted"
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                )
                .unwrap(),
            ),
        );
        let mut stream = provider
            .clone()
            .execute(
                planned_request("openai", operation),
                privacy_context(&config, false),
            )
            .await
            .unwrap();
        timeout(Duration::from_secs(5), async {
            while let Some(event) = stream.next().await {
                event.unwrap();
            }
        })
        .await
        .unwrap();
    }
    captured.await.unwrap();
}

#[tokio::test]
async fn switched_account_replays_history_and_continues_on_new_socket_under_workspace_privacy() {
    let old_account = "acct_scope_old";
    let new_account = "acct_scope_new";
    let session = "rotation-session";
    let thread = "rotation-thread";
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, old_account).await;
    create_account(&store, new_account).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let reasoning =
        json!({"type":"reasoning","id":"rs_old","summary":[],"encrypted_content":"old-encrypted"});
    let old_call =
        json!({"type":"function_call","name":"lookup","call_id":"call_a","arguments":"{}"});
    let new_call =
        json!({"type":"function_call","name":"lookup","call_id":"call_b","arguments":"{}"});
    let old_output = json!({"type":"function_call_output","call_id":"call_a","output":"old result".repeat(2048)});
    let new_output =
        json!({"type":"function_call_output","call_id":"call_b","output":"new result"});
    let outputs = [
        vec![reasoning.clone(), old_call.clone()],
        vec![new_call.clone()],
    ];
    let captured = tokio::spawn(async move {
        let mut frames = Vec::new();
        let mut sockets = Vec::new();
        for (selected, requests, switched) in [
            (old_account, 1, false),
            (new_account, 2, true),
            (new_account, 1, false),
            (new_account, 1, false),
        ] {
            let (stream, _) = timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut socket =
                crate::transport::accept_codex_test_websocket_with(stream, |request, response| {
                    response.headers_mut().insert(
                        "sec-websocket-extensions",
                        "permessage-deflate".parse().unwrap(),
                    );
                    let headers = request.headers();
                    assert_eq!(headers["authorization"], format!("Bearer at-{selected}"));
                    assert_eq!(!headers.contains_key("session-id"), switched);
                    let turn: Value =
                        serde_json::from_str(headers["x-codex-turn-metadata"].to_str().unwrap())
                            .unwrap();
                    assert!(turn.get("session_id").is_none());
                    assert_eq!(turn.get("thread_id").is_none(), switched);
                })
                .await;
            for _ in 0..requests {
                let frame = timeout(Duration::from_secs(5), async {
                    loop {
                        match socket.next().await.unwrap().unwrap() {
                            Message::Ping(payload) => {
                                socket.send(Message::Pong(payload)).await.unwrap()
                            }
                            Message::Text(text) => break text,
                            other => panic!(
                                "unexpected frame on {selected} at {}: {other:?}",
                                frames.len()
                            ),
                        }
                    }
                })
                .await
                .unwrap();
                let n = frames.len();
                frames.push(serde_json::from_str::<Value>(&frame).unwrap());
                socket.send(Message::Text(json!({"type":"response.completed","response":{
                    "id":format!("resp_rotation_{n}"),"model":"gpt-5.4","status":"completed",
                    "output":outputs.get(n).map_or(&[][..], Vec::as_slice)
                }}).to_string().into())).await.unwrap();
            }
            // 保持之前的连接可用，断言由账号、隐私和工作区隔离触发新握手
            sockets.push(socket);
        }
        frames
    });

    let mut hide_path = rule(
        PrivacyScope::DesktopGitContext,
        "$.path",
        PrivacyAction::RemoveField,
    );
    hide_path.id = "hide-git-path".into();
    let mut hide_session = rule(
        PrivacyScope::TurnMetadata,
        "$.session_id",
        PrivacyAction::RemoveField,
    );
    hide_session.id = "hide-turn-session".into();
    let original_policy = policy(vec![hide_path.clone(), hide_session]);
    hide_path.steps[0].selector = "$.unused".into();
    hide_path.id = "unused-field".into();
    let mut changed_policy = original_policy.clone();
    changed_policy.rules.push(hide_path);

    let git = concat!(
        "<external_codex_git_state><environment_context><git>",
        r#"{"sessionId":"rotation-session","threadId":"rotation-thread","path":"/private/project"}"#,
        "</git></environment_context></external_codex_git_state>"
    );
    let mut input = vec![json!({"type":"message","role":"user",
        "content":[{"type":"input_text","text":git}],
        "internal_chat_message_metadata_passthrough":{
            "content_item_kinds":["additional_content.codex_git_state"]
        }
    })];
    let provider = provider_with_base_url(&store, format!("http://{address}"));
    for (n, (selected, owner)) in [
        (old_account, old_account),
        (new_account, old_account),
        (new_account, new_account),
        (new_account, new_account),
        (new_account, new_account),
    ]
    .into_iter()
    .enumerate()
    {
        let workspace = if n == 4 {
            "/private/other"
        } else {
            "/private/project"
        };
        let metadata = json!({"session_id":session,"thread_id":thread,
            "turn_id":format!("turn-{n}"),"workspaces":{(workspace):{}}})
        .to_string();
        let body = json!({"model":"gpt-5.4","stream":true,"store":false,"input":input,
            "prompt_cache_key":session,"client_metadata":{"x-codex-turn-metadata":metadata}});
        let payload = ProtocolPayload::json_object("openai", body.as_object().unwrap().clone())
            .unwrap()
            .with_context(Map::from_iter([
                ("session_id".into(), json!(session)),
                ("thread_id".into(), json!(thread)),
                ("turn_metadata".into(), json!(metadata)),
                ("use_websocket".into(), json!(true)),
            ]));
        // 测试 Provider 未配置持久会话密钥，由已保存会话提供连接池使用的逻辑会话 ID
        let mut generate = GenerateRequest::from_protocol_payload(payload)
            .with_provider_session_state(
                ProviderSessionState::new(
                    "openai",
                    Map::from_iter([
                        ("account_id".into(), json!(owner)),
                        ("conversation_id".into(), json!("privacy-rotation")),
                        ("continuation_scope".into(), json!("persisted")),
                    ]),
                )
                .unwrap(),
            );
        // 换号重放使用上传索引，下一轮无索引重算仍需命中同一前缀
        let index = (n == 1).then(|| {
            let mut buffer = gateway_protocol::request::JsonBodyBuffer::default();
            for chunk in serde_json::to_vec(&body).unwrap().chunks(1024) {
                buffer.append(chunk, usize::MAX);
            }
            buffer.finish().1.unwrap()
        });
        if let Some(index) = &index {
            generate.set_string_digests(index);
        }
        let operation = Operation::Generate(generate);
        let config = if n < 3 {
            &original_policy
        } else {
            &changed_policy
        };
        let context = AttemptContext::new(
            RequestAttemptContext::new(
                ModelRequestId::new(format!("req_privacy_rotation_{n}")).unwrap(),
                ClientApiKeyId::new("key_openai_contract").unwrap(),
            )
            .with_privacy(Some(
                provider_openai::transport::privacy::compile(config).unwrap(),
            )),
            NonZeroU32::MIN,
            SystemTime::now() + Duration::from_secs(10),
            // 直接指定每轮目标以隔离传输测试，严格亲和的旧绑定不允许任意换号
            account_policy()
                .with_openai_account_affinity(gateway_core::account::AccountAffinity::Relaxed),
            AccountAttemptContext::new(
                BTreeSet::new(),
                Some(ProviderAccountId::new(selected).unwrap()),
                Some(ProviderAccountStateOwner::new(
                    ProviderKind::new("openai").unwrap(),
                    ProviderAccountId::new(owner).unwrap(),
                )),
            )
            .with_account_scope(contract_account_scope()),
            None,
            CancellationToken::new(),
        );
        let mut stream = Arc::clone(&provider)
            .execute(planned_request("openai", operation), context)
            .await
            .unwrap();
        timeout(Duration::from_secs(5), async {
            while let Some(event) = stream.next().await {
                event.unwrap();
            }
        })
        .await
        .unwrap();
        match n {
            0 => input.extend([reasoning.clone(), old_call.clone(), old_output.clone()]),
            1 => input.extend([new_call.clone(), new_output.clone()]),
            _ => input.push(json!({"type":"message","role":"user","content":format!("turn {n}")})),
        }
    }

    let frames = captured.await.unwrap();
    assert!(frames[1].get("previous_response_id").is_none());
    let switched_git = frames[1]["input"][0]["content"][0]["text"]
        .as_str()
        .unwrap();
    for field in ["sessionId", "threadId", "path"] {
        assert!(!switched_git.contains(field));
    }
    assert_eq!(frames[1]["input"][1], reasoning);
    assert_eq!(frames[1]["input"][2], old_call);
    assert_eq!(frames[1]["input"][3], old_output);
    assert_eq!(frames[2]["previous_response_id"], "resp_rotation_1");
    assert_eq!(frames[2]["input"], json!([new_output]));
    assert_eq!(frames[1]["prompt_cache_key"], frames[2]["prompt_cache_key"]);
    for frame in &frames[3..] {
        assert!(frame.get("previous_response_id").is_none());
        assert!(frame["input"].as_array().unwrap().len() > 1);
    }
}

#[tokio::test]
async fn transcription_applies_header_privacy_without_decoding_audio_as_json() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_provider_contract").await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/transcribe"))
        .and(header("authorization", "Bearer configured-synthetic-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"text":"ok"})))
        .expect(1)
        .mount(&server)
        .await;
    let mut stream = provider_with_base_url(&store, server.uri())
        .execute(
            super::transcription::transcription(),
            privacy_context(&outbound_policy(false), false),
        )
        .await
        .unwrap();
    while let Some(event) = stream.next().await {
        event.unwrap();
    }
    super::transcription::assert_upload(&server.received_requests().await.unwrap()[0]);
}
