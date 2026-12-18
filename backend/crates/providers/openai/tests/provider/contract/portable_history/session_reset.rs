//! API Key 上游 409 会话失效时的同账号重置恢复、跨轮次代次保持与安全边界合同测试

use super::*;

fn session_unavailable_409(message: &str) -> ResponseTemplate {
    ResponseTemplate::new(409).set_body_json(json!({
        "error": {
            "code": "request_rejected",
            "message": message,
            "type": "invalid_request_error",
        }
    }))
}

fn first_output_attempt_ended_400(message: &str) -> ResponseTemplate {
    ResponseTemplate::new(400).set_body_json(json!({
        "error": {
            "code": "first_output_attempt_ended",
            "message": message,
            "type": "invalid_request_error",
        }
    }))
}

fn header_value(request: &wiremock::Request, name: &str) -> Option<String> {
    request
        .headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
}

fn session_operation(body: Value, window_id: Option<&str>) -> Operation {
    let mut context = Map::from_iter([
        ("use_websocket".to_owned(), json!(false)),
        ("responses_lite".to_owned(), json!("false")),
    ]);
    if let Some(window_id) = window_id {
        context.insert("codex_window_id".to_owned(), json!(window_id));
    }
    Operation::Generate(GenerateRequest::from_protocol_payload(
        ProtocolPayload::json_object("openai", body.as_object().unwrap().clone())
            .unwrap()
            .with_context(context),
    ))
}

fn provider_error_from_engine(error: EngineError) -> gateway_core::error::ProviderError {
    match error {
        EngineError::Provider(error) => error,
        other => panic!("expected ProviderError, got {other:?}"),
    }
}

async fn run_session_reset(
    provider: Arc<CodexProvider>,
    operation: Operation,
    session_reset_enabled: bool,
    portable_history_enabled: bool,
) -> Result<Vec<ProviderEvent>, EngineError> {
    start_session_reset(
        provider,
        operation,
        session_reset_enabled,
        portable_history_enabled,
    )
    .await?
    .collect_uncommitted()
    .await
}

async fn start_session_reset(
    provider: Arc<CodexProvider>,
    operation: Operation,
    session_reset_enabled: bool,
    portable_history_enabled: bool,
) -> Result<
    gateway_core::engine::ResponseExecutionSession<
        super::super::selection_retry::NoopExecutionStore,
    >,
    EngineError,
> {
    let kind = ProviderKind::new("openai").unwrap();
    let settings = SettingsValues::new(4, "sticky", Default::default(), None, None)
        .with_api_key_session_reset_recovery(session_reset_enabled);
    let snapshot = RuntimeSnapshot::new(
        ConfigRevision::new(1).unwrap(),
        settings,
        vec![kind.clone()],
        vec![ProviderModel::new(
            kind,
            UpstreamModelId::new("gpt-5.4").unwrap(),
            ModelCapabilities::new(BTreeSet::from([operation.kind()]), Some(32_000))
                .with_upstream_feature_validation(),
        )],
        Vec::new(),
    )
    .unwrap();
    let plan = snapshot
        .plan(
            &PublicModelId::new("gpt-5.4").unwrap(),
            &operation,
            Arc::new(
                contract_account_scope()
                    .as_ref()
                    .clone()
                    .with_portable_history(portable_history_enabled),
            ),
            &RoutingContext::default(),
        )
        .unwrap();
    let registry = ProviderRegistry::new([provider as Arc<dyn Provider>]).unwrap();
    let coordinator = AttemptCoordinator::new(GatewayEngine::new(
        Arc::new(super::super::selection_retry::NoopExecutionStore),
        registry,
    ));
    let mut request = super::super::selection_retry::execution_request(
        "req_session_reset_contract",
        &operation,
        Duration::from_secs(30),
    );
    request.client_api_key_ref = ClientApiKeyId::new("key_openai_contract").unwrap();
    coordinator
        .start(
            request,
            operation,
            plan,
            None,
            None,
            CancellationToken::new(),
        )
        .await
}

#[tokio::test]
async fn api_key_session_reset_recovers_on_same_account_and_persists_new_session_epoch() {
    let server = MockServer::start().await;
    let rejected_session = Arc::new(Mutex::new(None::<String>));
    let rejected_for_mock = Arc::clone(&rejected_session);
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(move |request: &wiremock::Request| {
            let sid = header_value(request, "session-id").unwrap_or_default();
            let mut rejected = rejected_for_mock.lock().unwrap();
            let first = rejected.get_or_insert_with(|| sid.clone()).clone();
            if sid == first {
                session_unavailable_409("当前会话不可用，请新开会话。")
            } else {
                ResponseTemplate::new(200).set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream")
            }
        })
        .expect(4)
        .mount(&server)
        .await;

    let accounts = Arc::new(MemoryAccountStore::default());
    accounts
        .seed_api_key(
            "acct_provider_contract",
            server.uri(),
            provider_openai::credential::ResponsesTransport::Http,
        )
        .await;
    let cache = Arc::new(HistoryCache::default());
    let provider = with_cache(
        provider_with_base_url(&accounts, server.uri()),
        cache.clone(),
    );

    let mut body = mixed_history();
    body["session_id"] = json!("01a277c6-7de8-7523-84f4-712780e6829e");
    body["thread_id"] = json!("01a277c6-7de8-7523-84f4-712780e6829e");
    body["prompt_cache_key"] = json!("01a277c6-7de8-7523-84f4-712780e6829e");
    body["client_metadata"]["x-codex-window-id"] = json!("01a277c6-7de8-7523-84f4-712780e6829e:0");
    body["x-client-request-id"] = json!("01a277c6-7de8-7523-84f4-712780e6829e");

    // 即使 Client Key 未开启 portableHistory，开启会话重置开关后也能单次同账号恢复
    let window_id = "01a277c6-7de8-7523-84f4-712780e6829e:0";
    run_session_reset(
        provider.clone(),
        session_operation(body.clone(), Some(window_id)),
        true,
        false,
    )
    .await
    .expect("first turn should recover seamlessly on same account");

    // 同一窗口继续下一轮：应直接沿用新会话代次并继续剔除已记录的旧加密推理项
    let mut turn2 = body.clone();
    turn2["input"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"message","role":"user","content":"Follow up in same window"}));
    run_session_reset(
        provider.clone(),
        session_operation(turn2.clone(), Some(window_id)),
        true,
        false,
    )
    .await
    .expect("second turn should reuse committed session epoch without 409");

    // 同一 session-id 下客户端切换新 thread-id（如新轮次/子线程）时，
    // 也应直接沿用已提交的 epoch=1 并命中旧密文排除，同时保留新会话产出的 reasoning
    let mut turn3 = turn2;
    turn3["thread_id"] = json!("01a277c6-9999-7523-84f4-712780e6829e");
    turn3["input"].as_array_mut().unwrap().push(json!({
        "type": "reasoning",
        "id": "rs_new_epoch_1",
        "summary": [],
        "encrypted_content": "fresh-epoch-1-ciphertext",
    }));
    turn3["input"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"message","role":"user","content":"Follow up on new thread id"}));
    run_session_reset(
        provider.clone(),
        session_operation(turn3, Some("01a277c6-9999-7523-84f4-712780e6829e:0")),
        true,
        false,
    )
    .await
    .expect("third turn with new thread_id under same session_id should reuse epoch=1 directly");

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4);

    let sid0 = header_value(&requests[0], "session-id").unwrap();
    let tid0 = header_value(&requests[0], "thread-id").unwrap();
    let win0 = header_value(&requests[0], "x-codex-window-id").unwrap();
    let creq0 = header_value(&requests[0], "x-client-request-id").unwrap();
    let pck0 = captured_request_body(&requests[0])["prompt_cache_key"]
        .as_str()
        .unwrap()
        .to_owned();

    let sid1 = header_value(&requests[1], "session-id").unwrap();
    let tid1 = header_value(&requests[1], "thread-id").unwrap();
    let win1 = header_value(&requests[1], "x-codex-window-id").unwrap();
    let creq1 = header_value(&requests[1], "x-client-request-id").unwrap();
    let pck1 = captured_request_body(&requests[1])["prompt_cache_key"]
        .as_str()
        .unwrap()
        .to_owned();

    assert_eq!(sid0, tid0);
    assert_eq!(sid1, tid1);
    assert_ne!(sid0, sid1);
    assert_ne!(win0, win1);
    assert_ne!(creq0, creq1);
    assert_ne!(pck0, pck1);
    assert!(win1.ends_with(":0"));
    assert!(header_value(&requests[1], "x-codex-turn-state").is_none());

    // 重放与后续轮次都已移除旧加密 reasoning，同时完整保留可读消息与工具调用
    let input1 = captured_request_body(&requests[1])["input"]
        .as_array()
        .unwrap()
        .clone();
    assert!(!input1.iter().any(|item| item["type"] == "reasoning"));
    assert!(input1.iter().any(|item| item["call_id"] == "call_original"));
    assert!(
        input1
            .iter()
            .any(|item| item["content"] == "What was the value?")
    );

    let sid2 = header_value(&requests[2], "session-id").unwrap();
    let pck2 = captured_request_body(&requests[2])["prompt_cache_key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(sid2, sid1);
    assert_eq!(pck2, pck1);
    let input2 = captured_request_body(&requests[2])["input"]
        .as_array()
        .unwrap()
        .clone();
    assert!(!input2.iter().any(|item| item["id"] == "rs_channel_a"));
    assert!(
        input2
            .iter()
            .any(|item| item["content"] == "Follow up in same window")
    );

    let sid3 = header_value(&requests[3], "session-id").unwrap();
    let tid3 = header_value(&requests[3], "thread-id").unwrap();
    let pck3 = captured_request_body(&requests[3])["prompt_cache_key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(sid3, sid1);
    assert_ne!(tid3, tid1);
    assert_eq!(pck3, pck1);
    let input3 = captured_request_body(&requests[3])["input"]
        .as_array()
        .unwrap()
        .clone();
    assert!(!input3.iter().any(|item| item["id"] == "rs_channel_a"));
    assert!(!input3.iter().any(|item| item["id"] == "rs_channel_b"));
    assert!(input3.iter().any(|item| item["id"] == "rs_new_epoch_1"));
    assert!(
        input3
            .iter()
            .any(|item| item["content"] == "Follow up on new thread id")
    );
    assert_eq!(cache.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn api_key_session_reset_disabled_by_default_does_not_retry_409() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(session_unavailable_409("当前会话不可用，请新开会话。"))
        .expect(1)
        .mount(&server)
        .await;

    let accounts = Arc::new(MemoryAccountStore::default());
    accounts
        .seed_api_key(
            "acct_provider_contract",
            server.uri(),
            provider_openai::credential::ResponsesTransport::Http,
        )
        .await;
    let provider = provider_with_base_url(&accounts, server.uri());

    let mut body = mixed_history();
    body["session_id"] = json!("01a277c6-7de8-7523-84f4-712780e6829e");
    let err = provider_error_from_engine(
        run_session_reset(
            provider,
            history_operation(body, false, false),
            false,
            false,
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(err.upstream_status(), Some(409));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn api_key_session_reset_stops_after_final_retry_and_advances_burned_epoch() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(session_unavailable_409("当前会话不可用，请新开会话。"))
        .expect(6)
        .mount(&server)
        .await;

    let accounts = Arc::new(MemoryAccountStore::default());
    accounts
        .seed_api_key(
            "acct_affinity_switch_a",
            server.uri(),
            provider_openai::credential::ResponsesTransport::Http,
        )
        .await;
    accounts
        .seed_api_key(
            "acct_affinity_switch_b",
            server.uri(),
            provider_openai::credential::ResponsesTransport::Http,
        )
        .await;
    let provider = provider_with_base_url(&accounts, server.uri());

    let mut body = mixed_history();
    body["session_id"] = json!("01a277c6-7de8-7523-84f4-712780e6829f");
    body["thread_id"] = json!("01a277c6-7de8-7523-84f4-712780e6829f");

    // 首次请求：同账号先重试 epoch=1，再作废 epoch=1 并执行末次 epoch=2（共 3 次），不跨账号轮换，并作废失败的 epoch=2
    let err1 = provider_error_from_engine(
        run_session_reset(
            provider.clone(),
            history_operation(body.clone(), false, false),
            true,
            false,
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(err1.upstream_status(), Some(409));

    // 再次请求：跳过已作废的 epoch=0/1/2，直接从全新 epoch=3 起步并再尝试 epoch=4/5 后停止
    let err2 = provider_error_from_engine(
        run_session_reset(provider, history_operation(body, false, false), true, false)
            .await
            .unwrap_err(),
    );
    assert_eq!(err2.upstream_status(), Some(409));

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 6);
    let session_ids: Vec<_> = requests
        .iter()
        .map(|req| header_value(req, "session-id").unwrap())
        .collect();
    let unique: std::collections::BTreeSet<_> = session_ids.iter().collect();
    assert_eq!(
        unique.len(),
        6,
        "burned epochs must not be reused across attempts or subsequent requests"
    );
}

#[tokio::test]
async fn api_key_session_reset_recovers_on_second_session_unavailable_even_with_hosted_tools() {
    let server = MockServer::start().await;
    let calls = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            move |_: &wiremock::Request| match calls.fetch_add(1, Ordering::SeqCst) {
                0 | 1 => session_unavailable_409("当前会话不可用，请新开会话。"),
                _ => ResponseTemplate::new(200)
                    .set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream"),
            },
        )
        .expect(4)
        .mount(&server)
        .await;

    let accounts = Arc::new(MemoryAccountStore::default());
    accounts
        .seed_api_key(
            "acct_provider_contract",
            server.uri(),
            provider_openai::credential::ResponsesTransport::Http,
        )
        .await;
    let cache = Arc::new(HistoryCache::default());
    let provider = with_cache(
        provider_with_base_url(&accounts, server.uri()),
        cache.clone(),
    );

    let mut body = mixed_history();
    body["session_id"] = json!("01a28384-7208-75e0-84b2-2c5ef250569f");
    body["thread_id"] = json!("01a28384-7208-75e0-84b2-2c5ef250569f");
    body["prompt_cache_key"] = json!("01a28384-7208-75e0-84b2-2c5ef250569f");
    body["client_metadata"]["x-codex-window-id"] = json!("01a28384-7208-75e0-84b2-2c5ef250569f:0");
    // 明确包含非客户端工具，确认二次 session_unavailable 沿用 session_reset 准入而不误套 rebuild_outcome_unknown 限制
    body["tools"] = json!([{"type": "web_search"}]);
    let window_id = "01a28384-7208-75e0-84b2-2c5ef250569f:0";

    // 请求 1：epoch=0 与 epoch=1 连续返回 409 会话不可用，烧毁 epoch=1 并在末次 epoch=2 恢复成功
    run_session_reset(
        provider.clone(),
        session_operation(body.clone(), Some(window_id)),
        true,
        true,
    )
    .await
    .expect("second 409 session_unavailable should burn epoch=1 and recover on epoch=2");

    // 请求 2：后续轮次直接沿用已提交的 epoch=2，单次成功并继续剔除旧加密推理项
    let mut turn2 = body.clone();
    turn2["input"].as_array_mut().unwrap().push(
        json!({"type": "message", "role": "user", "content": "next turn after epoch 2 recovery"}),
    );
    run_session_reset(
        provider,
        session_operation(turn2, Some(window_id)),
        true,
        true,
    )
    .await
    .expect("next turn should reuse epoch=2 directly");

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4);
    let sid0 = header_value(&requests[0], "session-id").unwrap();
    let sid1 = header_value(&requests[1], "session-id").unwrap();
    let sid2 = header_value(&requests[2], "session-id").unwrap();
    let sid3 = header_value(&requests[3], "session-id").unwrap();
    assert_ne!(sid0, sid1);
    assert_ne!(sid1, sid2);
    assert_ne!(sid0, sid2);
    assert_eq!(sid2, sid3);

    let pck0 = captured_request_body(&requests[0])["prompt_cache_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let pck1 = captured_request_body(&requests[1])["prompt_cache_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let pck2 = captured_request_body(&requests[2])["prompt_cache_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let pck3 = captured_request_body(&requests[3])["prompt_cache_key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(pck0, pck1);
    assert_ne!(pck1, pck2);
    assert_eq!(pck2, pck3);

    for idx in [1, 2, 3] {
        let input = captured_request_body(&requests[idx])["input"]
            .as_array()
            .unwrap()
            .clone();
        assert!(
            input.iter().all(|item| item["type"] != "reasoning"),
            "attempt {idx} should keep stripping old encrypted reasoning items"
        );
    }
    assert_eq!(cache.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn api_key_session_reset_ignores_oauth_and_non_session_409() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(session_unavailable_409("当前会话不可用，请新开会话。"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(session_unavailable_409("并发写入冲突，请稍后重试。"))
        .expect(1)
        .mount(&server)
        .await;

    // 1. OAuth 账号即使开关开启也不触发 API Key 会话重置
    let oauth_accounts = Arc::new(MemoryAccountStore::default());
    create_account(&oauth_accounts, "acct_provider_contract").await;
    let oauth_provider = provider_with_base_url(&oauth_accounts, server.uri());
    let mut body = mixed_history();
    body["session_id"] = json!("01a277c6-7de8-7523-84f4-712780e68300");
    let oauth_err = provider_error_from_engine(
        run_session_reset(
            oauth_provider,
            history_operation(body.clone(), false, false),
            true,
            false,
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(oauth_err.upstream_status(), Some(409));

    // 2. API Key 账号收到非会话语义的 409 request_rejected 不重试
    let api_accounts = Arc::new(MemoryAccountStore::default());
    api_accounts
        .seed_api_key(
            "acct_provider_contract",
            server.uri(),
            provider_openai::credential::ResponsesTransport::Http,
        )
        .await;
    let api_provider = provider_with_base_url(&api_accounts, server.uri());
    let api_err = provider_error_from_engine(
        run_session_reset(
            api_provider,
            history_operation(body, false, false),
            true,
            false,
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(api_err.upstream_status(), Some(409));
}

#[tokio::test]
async fn api_key_session_reset_supports_plain_string_input_and_incremental_requests_full_replay() {
    let server = MockServer::start().await;
    let calls = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(move |request: &wiremock::Request| {
            let body = captured_request_body(request);
            if body.get("previous_response_id").is_some() {
                return session_unavailable_409(
                    "Session is unavailable, please start a new session.",
                );
            }
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                session_unavailable_409("Session is unavailable, please start a new session.")
            } else {
                ResponseTemplate::new(200).set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream")
            }
        })
        .expect(3)
        .mount(&server)
        .await;

    let accounts = Arc::new(MemoryAccountStore::default());
    accounts
        .seed_api_key(
            "acct_provider_contract",
            server.uri(),
            provider_openai::credential::ResponsesTransport::Http,
        )
        .await;
    let provider = provider_with_base_url(&accounts, server.uri());

    // 1. 普通 Agent 的字符串输入（无加密 reasoning、无显式 thread-id）也能重置会话标识恢复
    let plain_body = json!({
        "model": "gpt-5.4",
        "input": "Hello from another agent",
        "prompt_cache_key": "agent-custom-cache-key",
    });
    run_session_reset(
        provider.clone(),
        history_operation(plain_body, false, false),
        true,
        false,
    )
    .await
    .expect("plain string input should recover via session reset");

    // 2. 增量续接请求不能擅自丢弃 previous_response_id 重放，应投影客户端全量重放信号
    let incremental_body = json!({
        "model": "gpt-5.4",
        "previous_response_id": "resp_old_chain",
        "input": [{"type": "message", "role": "user", "content": "next turn"}],
        "session_id": "01a277c6-7de8-7523-84f4-712780e68301",
    });
    let owner = ProviderAccountStateOwner::new(
        ProviderKind::new("openai").expect("provider"),
        ProviderAccountId::new("acct_provider_contract").expect("owner account id"),
    );
    let context = AttemptContext::new(
        RequestAttemptContext::new(
            ModelRequestId::new("req_incremental_session_reset").expect("request id"),
            ClientApiKeyId::new("key_openai_contract").expect("client key id"),
        ),
        NonZeroU32::new(1).expect("attempt"),
        SystemTime::now() + Duration::from_secs(30),
        account_policy().with_api_key_session_reset_recovery(true),
        AccountAttemptContext::new(BTreeSet::new(), None, Some(owner))
            .with_account_scope(contract_account_scope()),
        None,
        CancellationToken::new(),
    );
    let mut stream = provider
        .execute(
            planned_request("openai", history_operation(incremental_body, false, false)),
            context,
        )
        .await
        .unwrap();
    let err = loop {
        match stream.next().await {
            Some(Err(error)) => break error,
            Some(Ok(_)) => (),
            None => panic!("expected upstream rejection"),
        }
    };
    assert_eq!(err.upstream_status(), Some(409));
    assert_eq!(
        err.continuation_recovery_disposition(),
        Some(ContinuationRecoveryDisposition::ClientReplayRequired)
    );

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    assert_ne!(
        captured_request_body(&requests[0])["prompt_cache_key"],
        captured_request_body(&requests[1])["prompt_cache_key"]
    );
}

fn rebuild_unknown() -> ResponseTemplate {
    ResponseTemplate::new(409).set_body_json(json!({
        "error": {
            "code": "rebuild_outcome_unknown",
            "type": "invalid_request_error",
            "message": "当前会话暂不可用，可以尝试新开会话。",
        }
    }))
}

fn rebuild_history() -> Value {
    let mut body = mixed_history();
    let session = "01a27831-3503-7502-963b-2331521e8572";
    body["session_id"] = json!(session);
    body["thread_id"] = json!(session);
    body["prompt_cache_key"] = json!(session);
    body
}

async fn rebuild_provider(server: &MockServer) -> Arc<CodexProvider> {
    let accounts = Arc::new(MemoryAccountStore::default());
    accounts
        .seed_api_key(
            "acct_provider_contract",
            server.uri(),
            provider_openai::credential::ResponsesTransport::Http,
        )
        .await;
    with_cache(
        provider_with_base_url(&accounts, server.uri()),
        Arc::new(HistoryCache::default()),
    )
}

#[tokio::test]
async fn api_key_session_reset_recovers_unknown_rebuild_after_reset_and_transient_retry() {
    let server = MockServer::start().await;
    let calls = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            move |_: &wiremock::Request| match calls.fetch_add(1, Ordering::SeqCst) {
                0 => session_unavailable_409("当前会话不可用"),
                1 => ResponseTemplate::new(503).set_body_json(json!({
                    "error": {"type":"server_error", "message":"temporarily unavailable"}
                })),
                2 => rebuild_unknown(),
                _ => ResponseTemplate::new(200)
                    .set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream"),
            },
        )
        .expect(5)
        .mount(&server)
        .await;
    let provider = rebuild_provider(&server).await;
    let operation = session_operation(rebuild_history(), None);
    let events = run_session_reset(provider.clone(), operation.clone(), true, false)
        .await
        .expect("one client request should recover transparently");
    // 原生 Responses 直接交付 wire，客户端只能看到最后一次成功响应
    let delivered: Vec<_> = events
        .iter()
        .filter_map(ProviderEvent::wire_event)
        .collect();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].data()["type"], "response.completed");
    assert_eq!(delivered[0].data()["response"]["id"], "resp_scope_capture");
    run_session_reset(provider, operation, true, false)
        .await
        .expect("next turn should reuse the new session");
    let requests = server.received_requests().await.unwrap();
    let sessions: Vec<_> = requests
        .iter()
        .map(|r| header_value(r, "session-id").unwrap())
        .collect();
    assert_ne!(sessions[0], sessions[1]);
    assert_eq!(sessions[1], sessions[2]);
    assert_ne!(sessions[2], sessions[3]);
    assert_ne!(sessions[0], sessions[3]);
    assert_eq!(sessions[3], sessions[4]);
    let previous = captured_request_body(&requests[2]);
    let rebuilt = captured_request_body(&requests[3]);
    assert_ne!(previous["prompt_cache_key"], rebuilt["prompt_cache_key"]);
    assert_eq!(previous["input"], rebuilt["input"]);
    assert_eq!(
        rebuilt["input"],
        captured_request_body(&requests[4])["input"]
    );
    assert!(
        rebuilt["input"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["type"] != "reasoning")
    );
    assert_eq!(rebuilt["tools"], previous["tools"]);
    assert!(rebuilt["client_metadata"]["x-codex-turn-state"].is_null());
}

#[tokio::test]
async fn api_key_session_reset_unknown_rebuild_is_final_even_on_transient_failure() {
    let busy = ResponseTemplate::new(503)
        .set_body_json(json!({"error":{"type":"server_error","message":"busy"}}));
    let cases = [
        ("final_rebuild_unknown", 409, rebuild_unknown(), true),
        ("final_transient_busy", 503, busy, false),
        (
            "final_session_unavailable",
            409,
            session_unavailable_409("当前会话不可用"),
            true,
        ),
        (
            "final_non_session_409",
            409,
            session_unavailable_409("并发写入冲突"),
            false,
        ),
    ];
    for (name, status, final_response, next_session_id_changes) in cases {
        let server = MockServer::start().await;
        let calls = AtomicUsize::new(0);
        Mock::given(method("POST"))
            .respond_with(
                move |_: &wiremock::Request| match calls.fetch_add(1, Ordering::SeqCst) {
                    0 => rebuild_unknown(),
                    1 => final_response.clone(),
                    _ => ResponseTemplate::new(200)
                        .set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream"),
                },
            )
            .expect(3)
            .mount(&server)
            .await;
        let provider = rebuild_provider(&server).await;
        let operation = session_operation(rebuild_history(), None);
        let error = provider_error_from_engine(
            run_session_reset(provider.clone(), operation.clone(), true, false)
                .await
                .unwrap_err(),
        );
        assert_eq!(error.upstream_status(), Some(status), "{name}");
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            2,
            "{name}: final rebuild failure must stop the current request"
        );
        run_session_reset(provider, operation, true, false)
            .await
            .unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 3, "{name}");
        let sid = |i: usize| header_value(&requests[i], "session-id").unwrap();
        assert_ne!(sid(0), sid(1), "{name}");
        assert_ne!(sid(0), sid(2), "{name}");
        if next_session_id_changes {
            assert_ne!(
                sid(1),
                sid(2),
                "{name}: next turn should skip the rejected session epoch"
            );
        } else {
            assert_eq!(
                sid(1),
                sid(2),
                "{name}: next turn should keep the current session epoch"
            );
        }
    }
}

#[tokio::test]
async fn api_key_session_reset_unknown_rebuild_excludes_outbound_rewrites_only() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(rebuild_unknown())
        .expect(2)
        .mount(&server)
        .await;
    let provider = rebuild_provider(&server).await;
    for rewrite in [false, true] {
        // 两条请求都带中间件，只有命中出站改写的一条不能申请末次恢复
        let plan: Arc<dyn MiddlewarePlan> = if rewrite {
            Arc::new(super::super::outbound::OutboundMiddleware(Arc::new(
                |request| {
                    let mut body: Value = serde_json::from_slice(&request.body).unwrap();
                    body["tools"] = json!([{"type":"image_generation"}]);
                    request.body = serde_json::to_vec(&body).unwrap().into();
                    Ok(())
                },
            )))
        } else {
            Arc::new(PassThroughMiddleware)
        };
        let middleware = FrozenMiddlewarePlan::new(
            plan,
            ExtensionSetReference::new(
                ExtensionSetId::new("session-reset-outbound".to_owned()).unwrap(),
                Arc::new(TestExtensionLease),
            ),
        );
        let context = AttemptContext::new(
            RequestAttemptContext::new(
                ModelRequestId::new("req_rebuild_outbound").unwrap(),
                ClientApiKeyId::new("key_openai_contract").unwrap(),
            )
            .with_middleware(
                Some(middleware),
                Arc::from([]),
                "/v1/responses".into(),
                ClientTransport::HttpSse,
            ),
            NonZeroU32::MIN,
            SystemTime::now() + Duration::from_secs(30),
            account_policy().with_api_key_session_reset_recovery(true),
            AccountAttemptContext::new(BTreeSet::new(), None, None)
                .with_account_scope(contract_account_scope()),
            None,
            CancellationToken::new(),
        );
        let mut stream = provider
            .clone()
            .execute(
                planned_request("openai", session_operation(rebuild_history(), None)),
                context,
            )
            .await
            .unwrap();
        let error = loop {
            match stream.next().await {
                Some(Err(error)) => break error,
                Some(Ok(_)) => (),
                None => panic!("expected upstream rejection"),
            }
        };
        assert_eq!(error.upstream_status(), Some(409));
        assert_eq!(error.retry_is_prohibited(), rewrite);
        assert_eq!(
            error
                .request_recovery()
                .is_some_and(|data| data.is_final_attempt()),
            !rewrite
        );
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        captured_request_body(&requests[0])["tools"][0]["type"],
        "function"
    );
    assert_eq!(
        captured_request_body(&requests[1])["tools"][0]["type"],
        "image_generation"
    );
}

#[tokio::test]
async fn api_key_session_reset_unknown_rebuild_respects_switch_and_tool_boundaries() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(rebuild_unknown())
        .mount(&server)
        .await;
    let provider = rebuild_provider(&server).await;
    let mut hosted = rebuild_history();
    hosted["tools"] = json!([{"type":"mcp", "server_label":"example"}]);
    let mut embedded = rebuild_history();
    embedded["input"][0] = json!({"type":"additional_tools","tools":[{"type":"image_generation"}]});
    let mut unknown = rebuild_history();
    unknown["tools"] = json!([{"type":"future_hosted_tool"}]);
    let mut background = rebuild_history();
    background["background"] = json!(true);
    let mut reference = rebuild_history();
    reference["input"][0] = json!({"type":"item_reference","id":"msg_reference"});
    for (enabled, body) in [
        (false, rebuild_history()),
        (true, hosted),
        (true, embedded),
        (true, unknown),
        (true, background),
        (true, reference),
    ] {
        let before = server.received_requests().await.unwrap().len();
        let err = provider_error_from_engine(
            run_session_reset(
                provider.clone(),
                session_operation(body, None),
                enabled,
                false,
            )
            .await
            .unwrap_err(),
        );
        assert_eq!(err.upstream_status(), Some(409));
        assert_eq!(server.received_requests().await.unwrap().len(), before + 1);
    }
}

#[tokio::test]
async fn api_key_session_reset_burns_epoch_on_first_output_attempt_ended_after_recovery() {
    let server = MockServer::start().await;
    let calls = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(move |_request: &wiremock::Request| match calls.fetch_add(1, Ordering::SeqCst) {
            0 => session_unavailable_409("当前会话不可用，请新开会话。"),
            1 => first_output_attempt_ended_400(
                "上一请求已结束且未完成输出，请停止重复重试；可在当前会话发送新的用户指令继续。",
            ),
            _ => ResponseTemplate::new(200).set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream"),
        })
        .expect(3)
        .mount(&server)
        .await;

    let accounts = Arc::new(MemoryAccountStore::default());
    accounts
        .seed_api_key(
            "acct_provider_contract",
            server.uri(),
            provider_openai::credential::ResponsesTransport::Http,
        )
        .await;
    let cache = Arc::new(HistoryCache::default());
    let provider = with_cache(
        provider_with_base_url(&accounts, server.uri()),
        cache.clone(),
    );

    let mut body = mixed_history();
    body["session_id"] = json!("01a27831-3503-7502-963b-2331521e8572");
    body["thread_id"] = json!("01a27831-3503-7502-963b-2331521e8572");
    body["prompt_cache_key"] = json!("01a27831-3503-7502-963b-2331521e8572");
    body["client_metadata"]["x-codex-window-id"] = json!("01a27831-3503-7502-963b-2331521e8572:0");
    body["x-client-request-id"] = json!("01a27831-3503-7502-963b-2331521e8572");
    let window_id = "01a27831-3503-7502-963b-2331521e8572:0";

    // 请求 1：epoch=0 命中 409 重置到 epoch=1，epoch=1 命中 400 first_output_attempt_ended 后停止单次重放并作废 epoch=1
    let err = provider_error_from_engine(
        run_session_reset(
            provider.clone(),
            session_operation(body.clone(), Some(window_id)),
            true,
            false,
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(err.upstream_status(), Some(400));

    // 请求 2：用户原窗口重试应直接跳过已作废的 epoch=1，以全新 epoch=2 首次即成功并继续剔除旧加密推理项
    run_session_reset(
        provider,
        session_operation(body, Some(window_id)),
        true,
        false,
    )
    .await
    .expect("retry after burned epoch should start directly at epoch=2 and succeed");

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);

    let sid0 = header_value(&requests[0], "session-id").unwrap();
    let sid1 = header_value(&requests[1], "session-id").unwrap();
    let sid2 = header_value(&requests[2], "session-id").unwrap();
    let pck0 = captured_request_body(&requests[0])["prompt_cache_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let pck1 = captured_request_body(&requests[1])["prompt_cache_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let pck2 = captured_request_body(&requests[2])["prompt_cache_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let win2 = header_value(&requests[2], "x-codex-window-id").unwrap();

    assert_ne!(sid0, sid1);
    assert_ne!(sid1, sid2);
    assert_ne!(sid0, sid2);
    assert_ne!(pck0, pck1);
    assert_ne!(pck1, pck2);
    assert_ne!(pck0, pck2);
    assert!(win2.ends_with(":0"));

    let input2 = captured_request_body(&requests[2])["input"]
        .as_array()
        .unwrap()
        .clone();
    assert!(!input2.iter().any(|item| item["type"] == "reasoning"));
    assert!(input2.iter().any(|item| item["call_id"] == "call_original"));
    assert!(
        input2
            .iter()
            .any(|item| item["content"] == "What was the value?")
    );
    assert_eq!(cache.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn api_key_session_reset_recovers_on_initial_first_output_attempt_ended_and_respects_boundaries()
 {
    let server = MockServer::start().await;
    let first_sid = Arc::new(Mutex::new(None::<String>));
    let first_sid_for_mock = Arc::clone(&first_sid);
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(move |request: &wiremock::Request| {
            let body = captured_request_body(request);
            if body["input"]
                .as_array()
                .and_then(|items| items.last())
                .and_then(|item| item.get("content"))
                .and_then(Value::as_str)
                == Some("non-session-400")
            {
                return ResponseTemplate::new(400).set_body_json(json!({
                    "error": {
                        "code": "invalid_value",
                        "message": "Invalid parameter value.",
                        "type": "invalid_request_error",
                    }
                }));
            }
            if body["input"]
                .as_array()
                .and_then(|items| items.last())
                .and_then(|item| item.get("content"))
                .and_then(Value::as_str)
                == Some("disabled-400")
            {
                return first_output_attempt_ended_400(
                    "上一请求已结束且未完成输出，请停止重复重试；可在当前会话发送新的用户指令继续。",
                );
            }
            let sid = header_value(request, "session-id").unwrap_or_default();
            let mut rejected = first_sid_for_mock.lock().unwrap();
            let first = rejected.get_or_insert_with(|| sid.clone()).clone();
            if sid == first {
                first_output_attempt_ended_400(
                    "上一请求已结束且未完成输出，请停止重复重试；可在当前会话发送新的用户指令继续。",
                )
            } else {
                ResponseTemplate::new(200).set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream")
            }
        })
        .expect(5)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(first_output_attempt_ended_400(
            "上一请求已结束且未完成输出，请停止重复重试；可在当前会话发送新的用户指令继续。",
        ))
        .expect(1)
        .mount(&server)
        .await;

    let accounts = Arc::new(MemoryAccountStore::default());
    accounts
        .seed_api_key(
            "acct_provider_contract",
            server.uri(),
            provider_openai::credential::ResponsesTransport::Http,
        )
        .await;
    let cache = Arc::new(HistoryCache::default());
    let provider = with_cache(
        provider_with_base_url(&accounts, server.uri()),
        cache.clone(),
    );

    let mut body = mixed_history();
    body["session_id"] = json!("01a27832-11fc-7303-af8a-5e5ad670009c");
    body["thread_id"] = json!("01a27832-11fc-7303-af8a-5e5ad670009c");
    body["prompt_cache_key"] = json!("01a27832-11fc-7303-af8a-5e5ad670009c");
    body["client_metadata"]["x-codex-window-id"] = json!("01a27832-11fc-7303-af8a-5e5ad670009c:0");
    let window_id = "01a27832-11fc-7303-af8a-5e5ad670009c:0";

    // 1. 首次请求直接命中 400 first_output_attempt_ended 时同账号立即重置到 epoch=1 并成功
    run_session_reset(
        provider.clone(),
        session_operation(body.clone(), Some(window_id)),
        true,
        false,
    )
    .await
    .expect("initial 400 first_output_attempt_ended should recover seamlessly");

    // 后续轮次继续沿用已提交的 epoch=1，单次即成功
    let mut turn2 = body.clone();
    turn2["input"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"message","role":"user","content":"next turn after 400 recovery"}));
    run_session_reset(
        provider.clone(),
        session_operation(turn2, Some(window_id)),
        true,
        false,
    )
    .await
    .expect("next turn should reuse epoch=1 directly");

    // 2. 开关关闭时不重试 400 first_output_attempt_ended
    let mut disabled_body = body.clone();
    disabled_body["input"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"message","role":"user","content":"disabled-400"}));
    let disabled_err = provider_error_from_engine(
        run_session_reset(
            provider.clone(),
            session_operation(disabled_body, Some(window_id)),
            false,
            false,
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(disabled_err.upstream_status(), Some(400));

    // 3. 其他 400 invalid_request_error（如 invalid_value）不触发会话重置
    let mut other_400_body = body.clone();
    other_400_body["input"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"message","role":"user","content":"non-session-400"}));
    let other_err = provider_error_from_engine(
        run_session_reset(
            provider,
            session_operation(other_400_body, Some(window_id)),
            true,
            false,
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(other_err.upstream_status(), Some(400));

    // 4. OAuth 账号收到 400 first_output_attempt_ended 也不触发 API Key 会话重置
    let oauth_accounts = Arc::new(MemoryAccountStore::default());
    create_account(&oauth_accounts, "acct_provider_contract").await;
    let oauth_provider = provider_with_base_url(&oauth_accounts, server.uri());
    let oauth_err = provider_error_from_engine(
        run_session_reset(
            oauth_provider,
            history_operation(body, false, false),
            true,
            false,
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(oauth_err.upstream_status(), Some(400));

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 6);
    assert_ne!(
        header_value(&requests[0], "session-id"),
        header_value(&requests[1], "session-id")
    );
    assert_eq!(
        header_value(&requests[1], "session-id"),
        header_value(&requests[2], "session-id")
    );
    assert_eq!(cache.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn api_key_session_reset_allows_unpaired_client_tool_history_but_still_blocks_item_references()
 {
    let server = MockServer::start().await;
    let first_sid = Arc::new(Mutex::new(None::<String>));
    let first_sid_for_mock = Arc::clone(&first_sid);
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(move |request: &wiremock::Request| {
            let body = captured_request_body(request);
            if body["input"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item["type"] == "item_reference"))
            {
                return session_unavailable_409("当前会话不可用，请新开会话。");
            }
            let sid = header_value(request, "session-id").unwrap_or_default();
            let mut rejected = first_sid_for_mock.lock().unwrap();
            let first = rejected.get_or_insert_with(|| sid.clone()).clone();
            if sid == first {
                session_unavailable_409("当前会话不可用，请新开会话。")
            } else {
                ResponseTemplate::new(200).set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream")
            }
        })
        .expect(4)
        .mount(&server)
        .await;

    let accounts = Arc::new(MemoryAccountStore::default());
    accounts
        .seed_api_key(
            "acct_provider_contract",
            server.uri(),
            provider_openai::credential::ResponsesTransport::Http,
        )
        .await;
    let cache = Arc::new(HistoryCache::default());
    let provider = with_cache(
        provider_with_base_url(&accounts, server.uri()),
        cache.clone(),
    );

    // 1. 复现客户端长历史中存在孤立 function_call_output（位于首个 function_call 之前）的场景
    let mut body = mixed_history();
    body["input"].as_array_mut().unwrap().insert(
        1,
        json!({
            "type": "function_call_output",
            "call_id": "call_orphan_from_compaction",
            "output": "{\"ok\":true}",
        }),
    );
    body["session_id"] = json!("01a278eb-1930-7161-9cc2-65b0c21fbca9");
    body["thread_id"] = json!("01a278eb-1930-7161-9cc2-65b0c21fbca9");
    body["prompt_cache_key"] = json!("01a278eb-1930-7161-9cc2-65b0c21fbca9");
    body["client_metadata"]["x-codex-window-id"] = json!("01a278eb-1930-7161-9cc2-65b0c21fbca9:0");
    let window_id = "01a278eb-1930-7161-9cc2-65b0c21fbca9:0";

    // 开启 portable_history 时也不应因 portable 的 tool_call_missing 误伤同账号会话重置
    run_session_reset(
        provider.clone(),
        session_operation(body.clone(), Some(window_id)),
        true,
        true,
    )
    .await
    .expect("session reset should recover even when client history contains an orphan tool output");

    // 下一轮继续在 epoch=1 上请求时，也应继续命中旧密文排除并原样保留工具项
    let mut turn2 = body.clone();
    turn2["input"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"message","role":"user","content":"Follow up after orphan recovery"}));
    run_session_reset(
        provider.clone(),
        session_operation(turn2, Some(window_id)),
        true,
        true,
    )
    .await
    .expect("next turn on committed epoch should succeed and keep stripping old reasoning");

    // 2. 包含 item_reference 时仍须拒绝会话重置，不能冒充完整历史
    let item_ref_body = json!({
        "model": "gpt-5.4",
        "session_id": "01a278eb-1930-7161-9cc2-65b0c21fbcaa",
        "input": [
            {"type": "item_reference", "id": "msg_server_only"},
            {"type": "message", "role": "user", "content": "continue"}
        ]
    });
    let item_ref_err = provider_error_from_engine(
        run_session_reset(provider, session_operation(item_ref_body, None), true, true)
            .await
            .unwrap_err(),
    );
    assert_eq!(item_ref_err.upstream_status(), Some(409));

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4);

    let sid0 = header_value(&requests[0], "session-id").unwrap();
    let sid1 = header_value(&requests[1], "session-id").unwrap();
    let sid2 = header_value(&requests[2], "session-id").unwrap();
    assert_ne!(sid0, sid1);
    assert_eq!(sid1, sid2);

    let input1 = captured_request_body(&requests[1])["input"]
        .as_array()
        .unwrap()
        .clone();
    assert!(!input1.iter().any(|item| item["type"] == "reasoning"));
    assert!(
        input1
            .iter()
            .any(|item| item["call_id"] == "call_orphan_from_compaction")
    );
    assert!(input1.iter().any(|item| item["call_id"] == "call_original"));

    let input2 = captured_request_body(&requests[2])["input"]
        .as_array()
        .unwrap()
        .clone();
    assert!(!input2.iter().any(|item| item["id"] == "rs_channel_a"));
    assert!(!input2.iter().any(|item| item["id"] == "rs_channel_b"));
    assert!(
        input2
            .iter()
            .any(|item| item["call_id"] == "call_orphan_from_compaction")
    );
    assert_eq!(cache.writes.load(Ordering::SeqCst), 1);
}
