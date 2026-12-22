//! 验证历史推理 ID 失效时的精确修复、重试上限和交付边界

use super::*;

const MISSING: &str = "rs_resp_msg_fixture";

const MISSING_INDEX: usize = 8;
const OTHER_INDEX: usize = 11;
const WORKSPACE: &str = "/home/alex/projects/demo";
const REMOTE: &str = "https://git.example.invalid/private-org/repo.git";
const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TURN_METADATA: &str = "x-codex-turn-metadata";

fn metadata_history() -> Value {
    let mut body = mixed_history();
    body["input"] = json!(
        (0..15)
            .map(|index| match index {
                MISSING_INDEX | OTHER_INDEX => json!({
                    "type":"reasoning",
                    "id":if index == MISSING_INDEX { MISSING } else { "rs_other" },
                    "encrypted_content":null,
                    "summary":[{"type":"summary_text","text":format!("keep summary {index}")}],
                }),
                _ => json!({
                    "type":"message",
                    "role":if index % 2 == 0 { "user" } else { "assistant" },
                    "content":format!("message {index}"),
                }),
            })
            .collect::<Vec<_>>()
    );
    body["session_id"] = json!("session-history-privacy");
    body["thread_id"] = json!("thread-history-privacy");
    let metadata = json!({"workspaces":{(WORKSPACE):{
        "associated_remote_urls":{"origin":REMOTE},
        "latest_git_commit_hash":COMMIT,
        "has_changes":true,
    }},"request_kind":"turn"});
    body["turnMetadata"] = json!(metadata.to_string());
    body["client_metadata"][TURN_METADATA] = json!(metadata.to_string());
    body
}

#[derive(Clone, Copy, Debug)]
enum MetadataRules {
    Workspace,
    SessionWorkspace,
    Both,
    DisabledBody,
    MixedBody,
}

fn metadata_settings(case: MetadataRules) -> SettingsValues {
    use crate::transport::privacy::{policy, rule};
    use gateway_core::settings::privacy::{PrivacyAction::*, PrivacyScope::*};

    // 与管理页预设使用相同的完整步骤，正文规则以无匹配选择器检验范围门槛
    let metadata_step = |selector, action| rule(TurnMetadata, selector, action).steps.remove(0);
    let mut unified = rule(TurnMetadata, "$.workspaces", RenameKey);
    unified.id = "workspace".into();
    unified.steps[0].pattern = Some(r"(?i)^((?:[a-z]:)?[/\\](?:home|users)[/\\])[^/\\]+".into());
    unified.steps[0].replacement = "${1}user".into();
    let mut remote = metadata_step("$.workspaces.*.associated_remote_urls.*", RegexReplace);
    remote.pattern = Some(
        r"(?i)^((?:(?:https?|ssh|git)://[^/?#]+/|[^/@:\s]+@[^/:\s]+:))[^/?#]+/([^/?#]+)(/?)$"
            .into(),
    );
    remote.replacement = "${1}alex/${2}${3}".into();
    unified.steps.push(remote);

    let mut scoped = rule(TurnMetadata, "$.workspaces", AnonymizeProject);
    scoped.id = "session-workspace".into();
    let mut username = metadata_step("$.workspaces", RenameKey);
    username.pattern = Some(r"(?i)^((?:[a-z]:)?[/\\](?:home|users)[/\\])[^/\\]+([/\\])".into());
    username.replacement = "${1}user${2}".into();
    scoped.steps.extend([
        username,
        metadata_step("$.workspaces.*.associated_remote_urls", RemoveField),
        metadata_step("$.workspaces.*.latest_git_commit_hash", RemoveField),
    ]);

    let mut body = rule(RequestBody, "$.missing_fixture_field", RemoveField);
    body.id = "body".into();
    let rules = match case {
        MetadataRules::Workspace => vec![unified],
        MetadataRules::SessionWorkspace => vec![scoped],
        MetadataRules::Both => vec![scoped, unified],
        MetadataRules::DisabledBody => {
            body.enabled = false;
            vec![unified, body]
        }
        MetadataRules::MixedBody => {
            unified.steps.extend(body.steps);
            vec![unified]
        }
    };
    SettingsValues::new(1, "smart", Default::default(), None, None)
        .with_codex_privacy_policy(policy(rules))
}

fn assert_private_metadata(raw: &str, case: MetadataRules) -> Value {
    let metadata: Value = serde_json::from_str(raw).unwrap();
    let workspaces = metadata["workspaces"].as_object().unwrap();
    assert_eq!(workspaces.len(), 1);
    let (name, workspace) = workspaces.iter().next().unwrap();
    assert_eq!(metadata["request_kind"], "turn");
    assert_eq!(workspace["has_changes"], true);
    if matches!(case, MetadataRules::SessionWorkspace | MetadataRules::Both) {
        assert!(name.starts_with("/home/user/projects/"), "{name}");
        assert_ne!(name, "/home/user/projects/demo");
        assert!(workspace.get("associated_remote_urls").is_none());
        assert!(workspace.get("latest_git_commit_hash").is_none());
    } else {
        assert_eq!(name, "/home/user/projects/demo");
        assert_eq!(
            workspace["associated_remote_urls"]["origin"],
            "https://git.example.invalid/alex/repo.git"
        );
        assert_eq!(workspace["latest_git_commit_hash"], COMMIT);
    }
    metadata
}

fn assert_private_history(body: &Value, metadata: &str, expected: &Value, case: MetadataRules) {
    assert_eq!(body["input"], *expected);
    assert_eq!(body["store"], false);
    assert!(body.get("previous_response_id").is_none());
    assert_eq!(
        assert_private_metadata(metadata, case),
        assert_private_metadata(
            body["client_metadata"][TURN_METADATA].as_str().unwrap(),
            case
        )
    );
}

fn repaired_input(original: &Value, index: usize, other: usize) -> Value {
    let mut expected = original["input"].clone();
    assert_eq!(
        expected[index].as_object_mut().unwrap().remove("id"),
        Some(json!(MISSING))
    );
    assert_eq!(
        expected[other].as_object_mut().unwrap().remove("id"),
        Some(json!("rs_other"))
    );
    expected
}

#[tokio::test]
async fn missing_item_http_recovery_respects_turn_metadata_privacy() {
    for (case, websocket) in [
        (MetadataRules::Workspace, false),
        (MetadataRules::SessionWorkspace, false),
        (MetadataRules::Both, false),
        (MetadataRules::DisabledBody, false),
        (MetadataRules::MixedBody, false),
        (MetadataRules::Both, true),
    ] {
        let server = MockServer::start().await;
        if websocket {
            Mock::given(method("GET"))
                .and(path("/codex/responses"))
                .respond_with(ResponseTemplate::new(426).set_body_json(json!({
                    "error":{"code":"upgrade_required","message":"use HTTP"}
                })))
                .expect(1)
                .mount(&server)
                .await;
        }
        Mock::given(method("POST"))
            .and(path("/codex/responses"))
            .respond_with(|request: &wiremock::Request| {
                let body = captured_request_body(request);
                if body["input"][MISSING_INDEX]["id"] == MISSING {
                    ResponseTemplate::new(404).set_body_json(json!({"error":rejected_item()}))
                } else if body["input"][OTHER_INDEX]["id"] == "rs_other" {
                    ResponseTemplate::new(404)
                        .set_body_json(json!({"error":rejected_id("rs_other")}))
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
        let body = metadata_history();
        let result = run_history_committed_with_settings(
            with_cache(
                provider_with_base_url(&accounts, server.uri()),
                cache.clone(),
            ),
            history_operation(body.clone(), websocket, false),
            metadata_settings(case),
        )
        .await;
        let recover = !matches!(case, MetadataRules::MixedBody);
        let requests = server.received_requests().await.unwrap();
        let openings = usize::from(websocket);
        assert_eq!(
            requests.len(),
            1 + usize::from(recover) + openings,
            "{case:?}, websocket={websocket}: {result:?}"
        );
        assert_eq!(result.is_ok(), recover, "{case:?}: {result:?}");
        assert_eq!(cache.writes.load(Ordering::SeqCst), usize::from(recover));
        if websocket {
            assert_eq!(requests[0].method.as_str(), "GET");
            assert_private_metadata(requests[0].headers[TURN_METADATA].to_str().unwrap(), case);
        }
        for (request, expected) in requests.iter().skip(openings).zip([
            body["input"].clone(),
            repaired_input(&body, MISSING_INDEX, OTHER_INDEX),
        ]) {
            assert_eq!(request.method.as_str(), "POST");
            assert!(request.headers["authorization"] == requests[0].headers["authorization"]);
            assert_eq!(
                request.headers[TURN_METADATA],
                requests[0].headers[TURN_METADATA]
            );
            let sent = captured_request_body(request);
            assert_eq!(sent["instructions"], body["instructions"]);
            assert_eq!(sent["tools"], body["tools"]);
            assert_private_history(
                &sent,
                request.headers[TURN_METADATA].to_str().unwrap(),
                &expected,
                case,
            );
        }
    }
}

fn rejected_item() -> Value {
    rejected_id(MISSING)
}

fn rejected_id(id: &str) -> Value {
    json!({"type":"invalid_request_error","param":"input","code":null,
        "message":format!("Item with id '{id}' not found. Items are not persisted when `store` is set to false. Try again with `store` set to true, or remove this item from your input.")})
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

fn assert_only_inline_ids_removed(first: &Value, second: &Value) {
    assert_eq!(second["input"], repaired_input(first, 1, 8));
    assert_eq!(second["tools"], first["tools"]);
    assert_eq!(second["store"], false);
    assert!(second.get("previous_response_id").is_none());
}

#[tokio::test]
async fn missing_item_retries_once_without_changing_ciphertext_or_carrying_ids_to_another_account()
{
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
        let mut input = history();
        if fail_again || overloaded {
            input["thread_id"] = json!("failed-recovery");
        }
        let result = run_history(provider, history_operation(input, false, false), 2, true).await;
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), if overloaded { 3 } else { 2 }, "{result:?}");
        assert_eq!(result.is_ok(), !fail_again);
        assert!(requests[0].headers["authorization"] == requests[1].headers["authorization"]);
        assert_only_inline_ids_removed(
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
async fn inline_cache_remembers_recovered_batch_within_the_callers_thread() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &wiremock::Request| {
            let body = captured_request_body(request);
            for item in body["input"].as_array().unwrap() {
                if item["type"] == "reasoning"
                    && item["encrypted_content"].is_null()
                    && let Some(id) = item["id"].as_str()
                {
                    return ResponseTemplate::new(404)
                        .set_body_json(json!({"error":rejected_id(id)}));
                }
            }
            ResponseTemplate::new(200).set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream")
        })
        .mount(&server)
        .await;
    let accounts = Arc::new(MemoryAccountStore::default());
    create_account(&accounts, "acct_provider_contract").await;
    let cache = Arc::new(HistoryCache::default());
    let provider = with_cache(
        provider_with_base_url(&accounts, server.uri()),
        cache.clone(),
    );

    let base = metadata_history();
    let mut with_encrypted = base.clone();
    with_encrypted["input"].as_array_mut().unwrap().push(json!({
        "type": "reasoning",
        "id": "rs_new_encrypted",
        "encrypted_content": "fresh-ciphertext",
        "summary": [],
    }));
    let mut with_later_plain = with_encrypted.clone();
    with_later_plain["input"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "type": "reasoning",
            "id": "rs_later_missing",
            "encrypted_content": null,
            "summary": [{"type": "summary_text", "text": "later plain summary"}],
        }));

    let mut traces = Vec::new();
    for (key, thread, mut body) in [
        ("key_a", "thread-a", base.clone()),
        ("key_a", "thread-a", base.clone()),
        ("key_a", "thread-a", with_encrypted.clone()),
        ("key_a", "thread-a", with_later_plain.clone()),
        ("key_a", "thread-a", with_later_plain.clone()),
        ("key_a", "thread-b", base.clone()),
        ("key_b", "thread-a", base.clone()),
    ] {
        body["thread_id"] = json!(thread);
        body["session_id"] = json!(thread);
        let mut session = start_history(
            provider.clone(),
            history_operation(body, false, false),
            1,
            true,
            key,
        )
        .await
        .unwrap();
        let trace = session.trace();
        session.collect_uncommitted().await.unwrap();
        traces.push(trace.snapshot().unwrap());
    }

    let requests = server.received_requests().await.unwrap();
    let full = &base["input"];
    let repaired = repaired_input(&base, MISSING_INDEX, OTHER_INDEX);
    let mut encrypted_repaired = repaired_input(&with_encrypted, MISSING_INDEX, OTHER_INDEX);
    assert_eq!(
        encrypted_repaired.as_array().unwrap().last().unwrap()["id"],
        json!("rs_new_encrypted")
    );
    let mut later_pre_filtered = repaired_input(&with_later_plain, MISSING_INDEX, OTHER_INDEX);
    let mut later_all_repaired = later_pre_filtered.clone();
    later_all_repaired
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("id");

    // 首轮整批缓存后，同线程后续请求不再为同批旧 ID 重复触发 404，同时保留新密文 ID
    // 后续再混入新的失效明文 ID 时仅需额外恢复一次并增量合并；跨线程和跨调用方继续隔离
    let inputs = requests
        .iter()
        .map(|req| captured_request_body(req)["input"].take())
        .collect::<Vec<_>>();
    assert_eq!(
        inputs.iter().collect::<Vec<_>>(),
        [
            full,
            &repaired,
            &repaired,
            &encrypted_repaired,
            &later_pre_filtered,
            &later_all_repaired,
            &later_all_repaired,
            full,
            &repaired,
            full,
            &repaired,
        ]
    );
    assert_eq!(cache.writes.load(Ordering::SeqCst), 4);
    assert_eq!(
        encrypted_repaired.as_array_mut().unwrap().pop().unwrap()["encrypted_content"],
        json!("fresh-ciphertext")
    );
    assert_eq!(
        later_pre_filtered.as_array_mut().unwrap().last().unwrap()["id"],
        json!("rs_later_missing")
    );

    let find_event = |snapshot: &Value, stage: &str| {
        snapshot["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["stage"] == stage)
            .map(|event| &event["data"])
            .cloned()
    };
    assert_eq!(
        find_event(&traces[0], "provider.request.portable_history"),
        Some(json!({
            "removedReasoningItems": 0,
            "removedInlineReasoningIds": 2,
            "requestRecovery": true,
        }))
    );
    assert_eq!(
        find_event(&traces[0], "provider.history_cache"),
        Some(json!({
            "operation": "merge_inline",
            "stored": true,
            "excludedItems": 2,
        }))
    );
    assert_eq!(
        find_event(&traces[1], "provider.request.portable_history"),
        Some(json!({
            "removedReasoningItems": 0,
            "removedInlineReasoningIds": 2,
            "requestRecovery": false,
        }))
    );
    assert_eq!(
        find_event(&traces[3], "provider.history_cache"),
        Some(json!({
            "operation": "merge_inline",
            "stored": true,
            "excludedItems": 3,
        }))
    );
}

#[tokio::test]
async fn inline_cache_falls_back_to_rejected_id_when_batch_exceeds_limit() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &wiremock::Request| {
            let body = captured_request_body(request);
            for item in body["input"].as_array().unwrap() {
                if item["type"] == "reasoning"
                    && item["encrypted_content"].is_null()
                    && let Some(id) = item["id"].as_str()
                {
                    return ResponseTemplate::new(404)
                        .set_body_json(json!({"error":rejected_id(id)}));
                }
            }
            ResponseTemplate::new(200).set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream")
        })
        .mount(&server)
        .await;
    let accounts = Arc::new(MemoryAccountStore::default());
    create_account(&accounts, "acct_provider_contract").await;
    let cache = Arc::new(HistoryCache::default());
    let provider = with_cache(
        provider_with_base_url(&accounts, server.uri()),
        cache.clone(),
    );

    let over_limit = gateway_core::provider_ports::MAX_HISTORY_EXCLUSIONS + 1;
    let mut large = metadata_history();
    large["thread_id"] = json!("thread-over-limit");
    large["session_id"] = json!("thread-over-limit");
    let input = large["input"].as_array_mut().unwrap();
    input.truncate(1);
    input.push(json!({
        "type": "reasoning",
        "id": MISSING,
        "encrypted_content": null,
        "summary": [{"type": "summary_text", "text": "rejected first"}],
    }));
    for index in 1..over_limit {
        input.push(json!({
            "type": "reasoning",
            "id": format!("rs_bulk_{index}"),
            "encrypted_content": null,
            "summary": [],
        }));
    }

    let mut session = start_history(
        provider.clone(),
        history_operation(large, false, false),
        1,
        true,
        "key_over_limit",
    )
    .await
    .unwrap();
    let trace = session.trace();
    session.collect_uncommitted().await.unwrap();
    let snapshot = trace.snapshot().unwrap();
    let cache_event = snapshot["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["stage"] == "provider.history_cache")
        .map(|event| &event["data"])
        .cloned();
    assert_eq!(
        cache_event,
        Some(json!({
            "operation": "merge_inline",
            "stored": true,
            "excludedItems": 1,
        }))
    );
    assert_eq!(cache.writes.load(Ordering::SeqCst), 1);
    let stored_counts = cache
        .values
        .lock()
        .unwrap()
        .values()
        .map(BTreeSet::len)
        .collect::<Vec<_>>();
    assert_eq!(stored_counts, vec![1]);

    // 历史缩减回上限内时，降级缓存的点名 ID 仍可预先剥离，其余未缓存 ID 保留到首次拒绝
    let mut compact = metadata_history();
    compact["thread_id"] = json!("thread-over-limit");
    compact["session_id"] = json!("thread-over-limit");
    start_history(
        provider,
        history_operation(compact.clone(), false, false),
        1,
        true,
        "key_over_limit",
    )
    .await
    .unwrap()
    .collect_uncommitted()
    .await
    .unwrap();

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4);
    let mut only_missing_stripped = compact["input"].clone();
    only_missing_stripped[MISSING_INDEX]
        .as_object_mut()
        .unwrap()
        .remove("id");
    assert_eq!(
        captured_request_body(&requests[2])["input"],
        only_missing_stripped
    );
    assert_eq!(
        captured_request_body(&requests[3])["input"],
        repaired_input(&compact, MISSING_INDEX, OTHER_INDEX)
    );
}

#[tokio::test]
async fn missing_item_recovers_single_and_long_histories_in_one_retry() {
    for count in [1, 10, 100] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &wiremock::Request| {
                let body = captured_request_body(request);
                if let Some(id) = body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find_map(|item| item["id"].as_str())
                {
                    return ResponseTemplate::new(404)
                        .set_body_json(json!({"error":rejected_id(id)}));
                }
                ResponseTemplate::new(200).set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream")
            })
            .mount(&server)
            .await;
        let accounts = Arc::new(MemoryAccountStore::default());
        create_account(&accounts, "acct_provider_contract").await;
        let mut body = mixed_history();
        let input = body["input"].as_array_mut().unwrap();
        input.truncate(1);
        for index in 0..count {
            input.push(json!({"type":"reasoning","id":format!("rs_{index}"),"summary":[{"type":"summary_text","text":format!("summary {index}")}]}));
        }
        run_history(
            provider_with_base_url(&accounts, server.uri()),
            history_operation(body, false, false),
            1,
            true,
        )
        .await
        .unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        let mut expected = captured_request_body(&requests[0]);
        for item in &mut expected["input"].as_array_mut().unwrap()[1..] {
            assert!(item.as_object_mut().unwrap().remove("id").is_some());
        }
        assert_eq!(
            captured_request_body(&requests[1])["input"],
            expected["input"]
        );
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
        let case = MetadataRules::Both;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let frames = Arc::new(Mutex::new(Vec::new()));
        let captured = frames.clone();
        let server = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let mut headers = None;
                let mut ws = crate::transport::accept_codex_test_websocket_with(
                    stream,
                    |request, response| {
                        headers = Some(request.headers().clone());
                        response.headers_mut().insert(
                            "sec-websocket-extensions",
                            "permessage-deflate".parse().unwrap(),
                        );
                    },
                )
                .await;
                let frame = ws.next().await.unwrap().unwrap();
                let body: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                let first = {
                    let mut frames = captured.lock().unwrap();
                    frames.push((body, headers.unwrap()));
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
        let body = metadata_history();
        let result = timeout(
            Duration::from_secs(5),
            run_history_committed_with_settings(
                provider_with_base_url(&accounts, base),
                history_operation(body.clone(), true, false),
                metadata_settings(case),
            ),
        )
        .await
        .unwrap();
        server.abort();
        let frames = frames.lock().unwrap();
        assert_eq!(frames.len(), if visible { 1 } else { 2 }, "{result:?}");
        assert_eq!(result.is_ok(), !visible, "{result:?}");
        for ((frame, headers), expected) in frames.iter().zip([
            body["input"].clone(),
            repaired_input(&body, MISSING_INDEX, OTHER_INDEX),
        ]) {
            assert!(headers["authorization"] == frames[0].1["authorization"]);
            assert_eq!(headers[TURN_METADATA], frames[0].1[TURN_METADATA]);
            assert_private_history(
                frame,
                headers[TURN_METADATA].to_str().unwrap(),
                &expected,
                case,
            );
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
        "missing_call_id",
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
            "missing_call_id" => {
                body["input"][4].as_object_mut().unwrap().remove("call_id");
            }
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
