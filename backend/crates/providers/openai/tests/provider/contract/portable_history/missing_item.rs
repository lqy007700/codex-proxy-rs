//! 验证历史推理 ID 失效时的精确修复、重试上限和交付边界

use super::*;

const MISSING: &str = "rs_resp_msg_fixture";

fn rejected_item() -> Value {
    json!({"type":"invalid_request_error","param":"input","code":null,
        "message":format!("Item with id '{MISSING}' not found. Items are not persisted when `store` is set to false. Try again with `store` set to true, or remove this item from your input.")})
}

fn history() -> Value {
    let mut body = mixed_history();
    body["input"][1] = json!({"type":"reasoning","id":MISSING,"encrypted_content":null,
        "summary":[{"type":"summary_text","text":"keep this summary"}]});
    body["input"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"reasoning","id":"rs_other","summary":[],"encrypted_content":null}));
    body
}

fn assert_only_missing_id_removed(first: &Value, second: &Value) {
    let mut expected = first["input"].clone();
    assert_eq!(
        expected[1].as_object_mut().unwrap().remove("id"),
        Some(json!(MISSING))
    );
    assert_eq!(second["input"], expected);
    assert_eq!(second["tools"], first["tools"]);
    assert_eq!(second["store"], false);
    assert!(second.get("previous_response_id").is_none());
}

#[tokio::test]
async fn missing_item_retries_once_on_the_same_account_without_caching_or_changing_other_items() {
    for (fail_again, overloaded) in [(false, false), (true, false), (false, true)] {
        let server = MockServer::start().await;
        let calls = AtomicUsize::new(0);
        Mock::given(method("POST"))
            .respond_with(move |_: &wiremock::Request| {
                let call = calls.fetch_add(1, Ordering::SeqCst);
                if call == 0 || fail_again {
                    ResponseTemplate::new(404).set_body_json(json!({"error":rejected_item()}))
                } else if call == 1 && overloaded {
                    ResponseTemplate::new(503).insert_header("retry-after", "321").set_body_json(
                        json!({"error":{"type":"service_unavailable_error","code":"server_is_overloaded","message":"fixture overloaded"}}),
                    )
                } else {
                    ResponseTemplate::new(200)
                        .set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream")
                }
            })
            .mount(&server)
            .await;
        let accounts = Arc::new(MemoryAccountStore::default());
        for id in ["acct_provider_contract", "acct_scope_new"] {
            create_account(&accounts, id).await;
        }
        let cache = Arc::new(HistoryCache::default());
        let provider = with_cache(
            provider_with_base_url(&accounts, server.uri()),
            cache.clone(),
        );
        let result = run_history(
            provider,
            history_operation(history(), false, false),
            2,
            true,
        )
        .await;
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), if overloaded { 3 } else { 2 }, "{result:?}");
        assert_eq!(result.is_ok(), !fail_again);
        assert!(requests[0].headers["authorization"] == requests[1].headers["authorization"]);
        assert_only_missing_id_removed(
            &captured_request_body(&requests[0]),
            &captured_request_body(&requests[1]),
        );
        if overloaded {
            // 后续过载仍按原策略换号，新账号未拒绝过此 ID，须保留完整输入
            assert!(requests[1].headers["authorization"] != requests[2].headers["authorization"]);
            assert_eq!(
                captured_request_body(&requests[2])["input"],
                captured_request_body(&requests[0])["input"]
            );
        }
        assert_eq!(cache.writes.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn websocket_metadata_allows_id_recovery_but_text_or_tool_output_closes_it() {
    for output in [
        None,
        Some(
            json!({"type":"response.output_text.delta","item_id":"msg_history","output_index":0,"content_index":0,"delta":"visible"}),
        ),
        Some(
            json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_external","call_id":"call_external","name":"lookup","arguments":"{}"}}),
        ),
    ] {
        let visible = output.is_some();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let frames = Arc::new(Mutex::new(Vec::new()));
        let captured = frames.clone();
        let server = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let mut ws = accept_codex_test_websocket(stream).await;
                let frame = ws.next().await.unwrap().unwrap();
                let body: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                let first = {
                    let mut frames = captured.lock().unwrap();
                    frames.push(body);
                    frames.len() == 1
                };
                let mut events = Vec::new();
                if first {
                    events.push(json!({"type":"codex.rate_limits","rate_limits":{"allowed":true}}));
                    events.push(json!({"type":"codex.response.metadata","headers":{"x-models-etag":"fixture"}}));
                    events.extend(output.clone());
                    events.push(json!({"type":"error","status":404,"error":rejected_item()}));
                } else {
                    events.push(json!({"type":"response.completed","response":{"id":"resp_repaired","model":"gpt-5.4","status":"completed","output":[],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}));
                }
                for event in events {
                    ws.send(Message::Text(event.to_string().into()))
                        .await
                        .unwrap();
                }
            }
        });
        let accounts = Arc::new(MemoryAccountStore::default());
        create_account(&accounts, "acct_provider_contract").await;
        let mut body = history();
        body["input"][5] = json!({"type":"reasoning","summary":[]});
        let result = timeout(
            Duration::from_secs(5),
            run_history_committed(
                provider_with_base_url(&accounts, base),
                history_operation(body, true, false),
            ),
        )
        .await
        .unwrap();
        server.abort();
        let frames = frames.lock().unwrap();
        assert_eq!(frames.len(), if visible { 1 } else { 2 }, "{result:?}");
        assert_eq!(result.is_ok(), !visible, "{result:?}");
        if !visible {
            assert_only_missing_id_removed(&frames[0], &frames[1]);
        }
    }
}

#[tokio::test]
async fn missing_item_requires_explicit_input_rejection_and_unreferenced_plain_reasoning() {
    for case in [
        "disabled",
        "api_key",
        "conversation",
        "other_id",
        "encrypted",
        "reference",
        "bare_reference",
        "duplicate",
        "store",
        "wrong_param",
        "no_more_retry",
        "missing_summary",
        "nested_encryption",
        "wrong_type",
        "other_error",
        "unpaired_tool",
        "background",
    ] {
        let mut body = history();
        let mut error = rejected_item();
        match case {
            "disabled" | "api_key" => (),
            "conversation" => body["conversation"] = json!("conv_history"),
            "other_id" => body["input"][1]["id"] = json!("rs_unrelated"),
            "encrypted" => body["input"][1]["encrypted_content"] = json!("bound"),
            "reference" => body["input"][0] = json!({"type":"item_reference","id":MISSING}),
            "bare_reference" => body["input"][0] = json!({"id":MISSING}),
            "duplicate" => body["input"][8]["id"] = json!(MISSING),
            "store" => body["store"] = json!(true),
            "wrong_param" => error["param"] = json!("tools"),
            "no_more_retry" => error["headers"] = json!({"x-retry-metadata":"NO_MORE_RETRY"}),
            "missing_summary" => body["input"][1] = json!({"type":"reasoning","id":MISSING}),
            "nested_encryption" => {
                body["input"][1]["content"] =
                    json!([{"type":"encrypted_content","encrypted_content":"bound"}])
            }
            "wrong_type" => error["type"] = json!("server_error"),
            "other_error" => {
                error["message"] = json!("Item with id 'rs_resp_msg_fixture' not found.")
            }
            "unpaired_tool" => body["input"][4]["call_id"] = json!("other"),
            "background" => body["background"] = json!(true),
            _ => unreachable!(),
        }
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error":error})))
            .mount(&server)
            .await;
        let accounts = Arc::new(MemoryAccountStore::default());
        if case == "api_key" {
            accounts
                .seed_api_key(
                    "acct_provider_contract",
                    server.uri(),
                    provider_openai::credential::ResponsesTransport::Http,
                )
                .await;
        } else {
            create_account(&accounts, "acct_provider_contract").await;
        }
        let result = run_history(
            provider_with_base_url(&accounts, server.uri()),
            history_operation(body, false, false),
            1,
            case != "disabled",
        )
        .await;
        assert!(result.is_err(), "{case}");
        assert_eq!(server.received_requests().await.unwrap().len(), 1, "{case}");
    }
}
