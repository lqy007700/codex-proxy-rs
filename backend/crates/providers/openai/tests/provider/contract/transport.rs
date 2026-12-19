//! 验证压缩请求的上游传输选择、显式策略与 WS 连接内的历史隔离

use super::*;
use crate::transport::read_http_request_with_body;

async fn receive_completed(provider: Arc<CodexProvider>, id: &str) {
    let mut stream = provider
        .execute(
            planned_request("openai", http_generate_operation()),
            context(id, CancellationToken::new()),
        )
        .await
        .unwrap();
    while let Some(event) = stream.next().await {
        let event = event.unwrap();
        if event
            .canonical_facts()
            .iter()
            .any(|fact| matches!(fact, GatewayEvent::Completed(_)))
        {
            assert_eq!(
                event.wire_event().unwrap().data()["x_extension"],
                "preserved"
            );
            return;
        }
    }
    panic!("missing completed response");
}

async fn chunked_upstream() -> (
    Arc<CodexProvider>,
    Arc<CodexCredentialQuotaService>,
    TcpListener,
) {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_provider_contract").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (provider, quota) = provider_and_quota_with_affinity_and_base_url_and_leases(
        &store,
        Arc::new(MemorySessionAffinity::default()),
        format!("http://{}", listener.local_addr().unwrap()),
        Arc::new(TestLeaseCoordinator::default()),
        0,
    );
    (provider, quota, listener)
}

async fn start_chunked_completion(socket: &mut TcpStream, encoding: Option<&str>) -> String {
    let request = read_http_request_with_body(socket).await;
    assert!(request.starts_with(b"POST /codex/responses HTTP/1.1"));
    let headers = concat!(
        "HTTP/1.1 200 OK\r\n",
        "Content-Type: text/event-stream\r\n",
        "Transfer-Encoding: chunked\r\n",
    );
    socket.write_all(headers.as_bytes()).await.unwrap();
    if let Some(encoding) = encoding {
        socket
            .write_all(format!("Content-Encoding: {encoding}\r\n").as_bytes())
            .await
            .unwrap();
    }
    socket.write_all(b"\r\n").await.unwrap();
    let response =
        json!({"id":"resp_chunked", "model":"gpt-5.4", "status":"completed", "output":[]});
    let created =
        json!({"type":"response.created","response":{"id":"resp_chunked","model":"gpt-5.4"}});
    let completed =
        json!({"type":"response.completed","response":response,"x_extension":"preserved"});
    format!("data: {created}\n\ndata: {completed}\n\n")
}

async fn write_chunked_completion(socket: &mut TcpStream) {
    let body = start_chunked_completion(socket, None).await;
    write_http_chunk(socket, &body).await;
}

async fn accept_chunked_response(listener: &TcpListener) -> TcpStream {
    let (mut socket, _) = listener.accept().await.unwrap();
    socket.set_nodelay(true).unwrap();
    write_chunked_completion(&mut socket).await;
    socket
}

async fn completed_before_final_chunk() -> (Arc<CodexProvider>, TcpListener, TcpStream) {
    let (provider, _, listener) = chunked_upstream().await;
    // 先交付完成事件并释放消费端，随后上游才会写入结束块
    let ((), socket) = timeout(Duration::from_secs(3), async {
        tokio::join!(
            receive_completed(provider.clone(), "req_first"),
            accept_chunked_response(&listener)
        )
    })
    .await
    .unwrap();
    (provider, listener, socket)
}

async fn assert_reused(provider: Arc<CodexProvider>, listener: TcpListener, mut socket: TcpStream) {
    let upstream = async {
        tokio::select! {
            () = write_chunked_completion(&mut socket) => {},
            _ = listener.accept() => panic!("second request opened a new connection"),
        }
        socket.write_all(b"0\r\n\r\n").await.unwrap();
    };
    timeout(Duration::from_secs(3), async {
        tokio::join!(receive_completed(provider, "req_second"), upstream);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn chunked_responses_reuse_http_connection_after_a_late_split_done() {
    let (provider, listener, mut socket) = completed_before_final_chunk().await;
    write_http_chunk(&mut socket, "data: [DO").await;
    write_http_chunk(&mut socket, "NE]\r\n\r\n").await;
    socket.write_all(b"0\r\n\r\n").await.unwrap();
    // 让 HTTP 驱动读到 EOF 并将连接放回空闲池
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_reused(provider, listener, socket).await;
}

#[tokio::test]
async fn compressed_sse_delivers_before_the_footer_and_reuses_the_connection() {
    for encoding in ["gzip", "zstd"] {
        let (provider, _, listener) = chunked_upstream().await;
        let upstream = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            socket.set_nodelay(true).unwrap();
            let body = start_chunked_completion(&mut socket, Some(encoding)).await;
            // 只送出 flush 的数据，等调用方收到终态后才发送压缩尾部和结束块
            let (bytes, split) = if encoding == "gzip" {
                let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Default::default());
                encoder.write_all(body.as_bytes()).unwrap();
                encoder.flush().unwrap();
                let split = encoder.get_ref().len();
                (encoder.finish().unwrap(), split)
            } else {
                let mut encoder = zstd::stream::Encoder::new(Vec::new(), 1).unwrap();
                encoder.write_all(body.as_bytes()).unwrap();
                encoder.flush().unwrap();
                let split = encoder.get_ref().len();
                (encoder.finish().unwrap(), split)
            };
            write_http_chunk_bytes(&mut socket, &bytes[..split]).await;
            (socket, bytes, split)
        };
        let ((), (mut socket, bytes, split)) = timeout(Duration::from_secs(3), async {
            tokio::join!(
                receive_completed(provider.clone(), "req_compressed"),
                upstream
            )
        })
        .await
        .expect("SSE must not wait for the compression footer");
        assert!(bytes.len() > split);
        write_http_chunk_bytes(&mut socket, &bytes[split..]).await;
        socket.write_all(b"0\r\n\r\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_reused(provider, listener, socket).await;
    }
}

#[tokio::test]
async fn generation_reuses_warmup_connection_after_a_late_final_chunk() {
    let (provider, quota, listener) = chunked_upstream().await;
    let upstream = async {
        let mut socket = accept_chunked_response(&listener).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        socket.write_all(b"0\r\n\r\n").await.unwrap();
        socket
    };
    let (summary, socket) = timeout(Duration::from_secs(5), async {
        tokio::join!(quota.execute_warmup("gpt-5.4"), upstream)
    })
    .await
    .unwrap();
    assert_eq!(summary.unwrap().warmed_up, 1);
    assert_reused(provider, listener, socket).await;
}

#[tokio::test]
async fn stalled_final_chunk_releases_the_http_connection() {
    let (_provider, _listener, mut socket) = completed_before_final_chunk().await;
    let mut byte = [0];
    let read = timeout(Duration::from_secs(1), socket.read(&mut byte))
        .await
        .expect("bounded wait for final chunk");
    assert_eq!(read.unwrap(), 0);
}

#[tokio::test]
async fn excess_tail_across_chunks_closes_before_the_final_chunk_timeout() {
    let (_provider, _listener, mut socket) = completed_before_final_chunk().await;
    socket
        .write_all(b"9\r\ndata: [DO\r\n8\r\nNE]\r\n\r\n!\r\n")
        .await
        .unwrap();
    let mut byte = [0];
    let read = timeout(Duration::from_millis(75), socket.read(&mut byte))
        .await
        .expect("oversized tail should stop reading immediately");
    // 超限后关闭时，若内核还有未读的分块边界，服务端会收到 RST
    match read {
        Ok(0) => {}
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
        other => panic!("expected a closed connection, got {other:?}"),
    }
}

#[tokio::test]
async fn chat_history_requires_the_same_logical_session_even_with_a_shared_cache_header() {
    let store = Arc::new(MemoryAccountStore::default());
    let account = "acct_provider_contract";
    create_account(&store, account).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider =
        provider_with_base_url(&store, format!("http://{}", listener.local_addr().unwrap()));
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = accept_codex_test_websocket(socket).await;
        let mut frames = Vec::new();
        for turn in 0..3 {
            let frame = ws.next().await.unwrap().unwrap();
            frames.push(serde_json::from_str::<Value>(frame.to_text().unwrap()).unwrap());
            let event = json!({"type":"response.completed","response":{
                "id":format!("resp_{turn}"),"status":"completed","model":"gpt-5.4",
                "output":[{"type":"message","role":"assistant","id":format!("msg_{turn}"),
                    "content":[{"type":"output_text","text":"ok","annotations":[]}]}]
            }});
            ws.send(Message::Text(event.to_string().into()))
                .await
                .unwrap();
        }
        frames
    });
    let mut messages = Vec::new();
    for (turn, session) in ["root-a", "root-a", "root-b"].into_iter().enumerate() {
        messages.push(json!({"role":"user","content":format!("question {turn}")}));
        let chat = gateway_protocol::openai::chat::decode_chat_request(
            &serde_json::to_vec(&json!({"model":"gpt-5.4","messages":messages})).unwrap(),
        )
        .unwrap();
        let mut body = Value::Object(chat.responses);
        body["client_metadata"] = json!({"session_id":session});
        let generate = request(
            body,
            Map::from_iter([
                ("session_id".into(), json!("shared-cache")),
                ("chat_completions".into(), json!(true)),
                ("use_websocket".into(), json!(true)),
            ]),
        )
        .with_provider_session_state(
            ProviderSessionState::new(
                "openai",
                Map::from_iter([
                    ("account_id".into(), json!(account)),
                    ("conversation_id".into(), json!("shared-connection")),
                    ("continuation_scope".into(), json!("persisted")),
                ]),
            )
            .unwrap(),
        );
        let mut stream = Arc::clone(&provider)
            .execute(
                planned_request("openai", Operation::Generate(generate)),
                context(&format!("req_chat_{turn}"), CancellationToken::new()),
            )
            .await
            .unwrap();
        while let Some(event) = stream.next().await {
            event.unwrap();
        }
        messages.push(json!({"role":"assistant","content":"ok"}));
    }
    let frames = server.await.unwrap();
    assert_eq!(frames[1]["previous_response_id"], "resp_0");
    assert_eq!(frames[1]["input"].as_array().unwrap().len(), 1);
    assert!(frames[2].get("previous_response_id").is_none());
    assert_eq!(frames[2]["input"].as_array().unwrap().len(), 5);
}

#[tokio::test]
async fn header_preference_spillover_preserves_unowned_turn_state_without_binding_a_turn() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let leases = Arc::new(TestLeaseCoordinator::default());
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream"),
        )
        .expect(3)
        .mount(&server)
        .await;
    let provider = provider_with_affinity_and_base_url_and_leases(
        &store,
        affinity.clone(),
        server.uri(),
        leases.clone(),
    );
    let operation = Operation::Generate(request(
        json!({"model":"gpt-5.4", "input":"hello"}),
        Map::from_iter([
            (
                "opaque_request_headers".into(),
                json!([["x-session-id", STANDARD.encode("external")]]),
            ),
            ("use_websocket".into(), json!(false)),
            ("turn_id".into(), json!("unowned-turn")),
            ("turn_state".into(), json!("client-turn-state")),
        ]),
    ));
    // 扩展头只表示选号偏好，临时分流不能推断客户端轮次属于原账号
    for (index, expected) in ["acct_subagent_a", "acct_subagent_b", "acct_subagent_a"]
        .into_iter()
        .enumerate()
    {
        if index == 1 {
            create_account(&store, "acct_subagent_b").await;
            leases
                .busy_accounts
                .lock()
                .unwrap()
                .insert(ProviderAccountId::new("acct_subagent_a").unwrap());
        } else {
            leases.busy_accounts.lock().unwrap().clear();
        }
        let attempt = session_binding::preferred_context(
            &format!("req_hint_{index}"),
            contract_account_scope(),
        );
        let mut stream = provider
            .clone()
            .execute(planned_request("openai", operation.clone()), attempt)
            .await
            .unwrap();
        assert_eq!(stream.metadata().provider_account_id().as_str(), expected);
        while let Some(event) = stream.next().await {
            event.unwrap();
        }
    }
    assert_eq!(affinity.binding_count(), 1);
    assert!(affinity.alias_ttls().is_empty());
    for sent in server.received_requests().await.unwrap() {
        assert_eq!(sent.headers["x-codex-turn-state"], "client-turn-state");
    }
}

fn compaction_body() -> Value {
    json!({
        "model": "gpt-5.4", "stream": true, "store": false,
        "input": [{"role": "user", "content": "Summarize this conversation."}]
    })
}

fn request(body: Value, protocol_context: Map<String, Value>) -> GenerateRequest {
    GenerateRequest::from_protocol_payload(
        ProtocolPayload::json_object("openai", body.as_object().unwrap().clone())
            .unwrap()
            .with_context(protocol_context),
    )
}

#[tokio::test]
async fn http_compaction_preserves_http_and_account_policy() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_provider_contract").await;
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .and(header("x-codex-turn-state", "compaction-routing-token"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream"),
        )
        .expect(5)
        .mount(&upstream)
        .await;

    for case in [
        "header",
        "metadata",
        "trigger",
        "explicit_http",
        "account_http",
    ] {
        let mut body = compaction_body();
        let mut protocol_context =
            Map::from_iter([("turn_state".to_owned(), json!("compaction-routing-token"))]);
        let turn_metadata = json!({"request_kind": "compaction"}).to_string();
        match case {
            "header" => {
                protocol_context.insert("turn_metadata".to_owned(), json!(turn_metadata));
            }
            "metadata" => {
                body["client_metadata"] = json!({"x-codex-turn-metadata": turn_metadata});
            }
            _ => {
                body["input"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"type": "compaction_trigger"}));
                if case == "explicit_http" {
                    protocol_context.insert("use_websocket".to_owned(), json!(false));
                } else if case == "account_http" {
                    store.set_oauth_transport(
                        "acct_provider_contract",
                        provider_openai::credential::ResponsesTransport::Http,
                    );
                    protocol_context.insert("use_websocket".to_owned(), json!(true));
                }
            }
        }
        let provider = provider_with_base_url(&store, upstream.uri());
        timeout(Duration::from_secs(10), async {
            let mut stream = provider
                .execute(
                    planned_request(
                        "openai",
                        Operation::Generate(request(body, protocol_context)),
                    ),
                    context("req_compaction_http", CancellationToken::new()),
                )
                .await
                .unwrap();
            assert_eq!(stream.metadata().transport().as_str(), "http_sse", "{case}");
            let mut completed = false;
            while let Some(event) = stream.next().await {
                completed |= event
                    .unwrap()
                    .wire_event()
                    .is_some_and(|wire| wire.data()["type"] == "response.completed");
            }
            assert!(
                completed,
                "{case}: HTTP compaction must deliver a terminal event"
            );
        })
        .await
        .expect("HTTP compaction completes");
    }
    assert_eq!(
        upstream.received_requests().await.unwrap().len(),
        5,
        "no WS opening or replay"
    );
    upstream.verify().await;
}

#[tokio::test]
async fn compaction_preserves_websocket_requirements_and_explicit_preference() {
    for case in [
        "explicit_ws",
        "ws_frame",
        "ws_connection",
        "ws_chain",
        "warmup",
        "ordinary_turn",
    ] {
        let store = Arc::new(MemoryAccountStore::default());
        create_account(&store, "acct_provider_contract").await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = accept_codex_test_websocket(socket).await;
            let message = socket.next().await.unwrap().unwrap();
            let request: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
            socket.send(Message::text(json!({
                "type": "response.completed",
                "response": {"id": "resp_compaction", "model": "gpt-5.4", "status": "completed", "output": []}
            }).to_string())).await.unwrap();
            request
        });
        let mut body = compaction_body();
        body["input"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type": "compaction_trigger"}));
        let mut protocol_context = Map::new();
        match case {
            "explicit_ws" => {
                protocol_context.insert("use_websocket".to_owned(), json!(true));
            }
            "ws_frame" => {
                body["store"] = json!(true);
                protocol_context.insert("websocket_frame".to_owned(), json!(true));
            }
            "ws_connection" | "ws_chain" => {
                body["store"] = json!(case == "ws_connection");
                protocol_context.insert(
                    "downstream_websocket_connection_id".to_owned(),
                    json!("client-compaction-ws"),
                );
            }
            "warmup" => {
                body["generate"] = json!(false);
            }
            "ordinary_turn" => {
                // 历史中的压缩结果不是本次压缩触发，普通请求继续使用账号的 WS 优先策略
                body["input"] = json!([{"type": "compaction", "encrypted_content": "prior-compaction"},
                    {"role": "user", "content": "Continue."}]);
            }
            _ => unreachable!(),
        }
        // 测试 Provider 未安装会话身份服务，显式提供本地会话以满足 WS 连接池约束
        let request = request(body.clone(), protocol_context).with_provider_session_state(
            ProviderSessionState::new(
                "openai",
                Map::from_iter([
                    ("account_id".to_owned(), json!("acct_provider_contract")),
                    (
                        "conversation_id".to_owned(),
                        json!("compaction-transport-session"),
                    ),
                    ("continuation_scope".to_owned(), json!("persisted")),
                ]),
            )
            .unwrap(),
        );
        let provider = provider_with_base_url(&store, base_url);
        timeout(Duration::from_secs(10), async {
            let mut stream = Arc::clone(&provider)
                .execute(
                    planned_request("openai", Operation::Generate(request)),
                    context("req_compaction_ws", CancellationToken::new()),
                )
                .await
                .unwrap();
            assert_eq!(
                stream.metadata().transport().as_str(),
                "websocket",
                "{case}"
            );
            while let Some(event) = stream.next().await {
                event.unwrap_or_else(|error| panic!("{case}: {error:?}"));
            }
            let request = server.await.unwrap();
            assert_eq!(request["type"], "response.create", "{case}");
            assert_eq!(request["input"], body["input"], "{case}");
        })
        .await
        .expect("WS request completes");
    }
}

#[tokio::test]
async fn inflight_quota_observations_preserve_a_newer_refresh() {
    for websocket in [false, true] {
        for headers in [false, true] {
            for ending in ["completed", "failed", "disconnect"] {
                let store = Arc::new(MemoryAccountStore::default());
                let id = "acct_provider_contract";
                create_account(&store, id).await;
                let reset_at = Utc::now().timestamp() + 604800;
                let (base_url, release, server) =
                    paused_quota_stream(websocket, headers, ending, reset_at - 3600).await;
                let provider = provider_with_base_url(&store, base_url);
                let operation = Operation::Generate(GenerateRequest::from_protocol_payload(
                    ProtocolPayload::json_object(
                        "openai",
                        json!({"model": "gpt-5.4", "input": "hello"})
                            .as_object()
                            .unwrap()
                            .clone(),
                    )
                    .unwrap()
                    .with_context(Map::from_iter([(
                        "use_websocket".to_owned(),
                        json!(websocket),
                    )])),
                ));
                let mut stream = provider
                    .execute(
                        planned_request("openai", operation),
                        context("req_quota_order", CancellationToken::new()),
                    )
                    .await
                    .unwrap();
                // 已消费首个业务事件，保证此前额度头或事件已被采集，流仍未结束
                timeout(Duration::from_secs(5), async {
                    while let Some(event) = stream.next().await {
                        if event
                            .unwrap()
                            .wire_event()
                            .is_some_and(|wire| wire.event_type() == Some("response.created"))
                        {
                            return;
                        }
                    }
                    panic!("stream ended before refresh");
                })
                .await
                .unwrap();

                let usage_server = MockServer::start().await;
                Mock::given(method("GET"))
                    .and(path("/api/codex/usage"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(json!({"rate_limit": {
                        "allowed": true, "primary_window": {
                            "used_percent": 0, "limit_window_seconds": 604800, "reset_at": reset_at
                        }
                    }})))
                    .expect(1).mount(&usage_server).await;
                let (_, quota) = provider_and_quota_with_affinity_and_base_url_and_leases(
                    &store,
                    Arc::new(MemorySessionAffinity::default()),
                    usage_server.uri(),
                    Arc::new(TestLeaseCoordinator::default()),
                    0,
                );
                let account_id = ProviderAccountId::new(id).unwrap();
                quota.refresh_account(&account_id).await.unwrap();
                let refreshed = store.quota_json(id).unwrap();
                let refreshed_at = quota
                    .read_account(&account_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .observed_at();
                release.send(()).unwrap();
                let mut failed = false;
                timeout(Duration::from_secs(5), async {
                    while let Some(event) = stream.next().await {
                        failed |= event.is_err();
                    }
                })
                .await
                .unwrap();
                server.await.unwrap();
                assert_eq!(
                    failed,
                    ending != "completed",
                    "{websocket}/{headers}/{ending}"
                );
                assert_eq!(
                    store.quota_json(id).unwrap(),
                    refreshed,
                    "{websocket}/{headers}/{ending}"
                );
                assert_eq!(
                    quota
                        .read_account(&account_id)
                        .await
                        .unwrap()
                        .unwrap()
                        .observed_at(),
                    refreshed_at
                );
            }
        }
    }
}

async fn paused_quota_stream(
    websocket: bool,
    headers: bool,
    ending: &'static str,
    reset_at: i64,
) -> (String, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let (release, released) = oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let quota_headers = [
            ("x-codex-primary-used-percent", "95".to_owned()),
            ("x-codex-primary-window-minutes", "10080".to_owned()),
            ("x-codex-primary-reset-at", reset_at.to_string()),
        ];
        let mut initial = Vec::new();
        if !headers {
            initial.push(json!({"type": "codex.rate_limits", "rate_limits": {
                "primary": {"used_percent": 95, "window_minutes": 10080, "reset_at": reset_at}
            }}));
        }
        initial.push(json!({"type": "response.created", "response": {"id": "resp_quota_usage", "model": "gpt-5.4"}}));
        let terminal = if ending == "completed" {
            json!({"type": "response.completed", "response": {"id": "resp_quota_usage", "model": "gpt-5.4", "status": "completed", "output": [], "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}})
        } else {
            json!({"type": "response.failed", "response": {"error": {"code": "server_error", "message": "failed"}}})
        };
        if websocket {
            let mut socket =
                crate::transport::accept_codex_test_websocket_with(socket, |_, response| {
                    if headers {
                        for (name, value) in &quota_headers {
                            response.headers_mut().insert(*name, value.parse().unwrap());
                        }
                    }
                })
                .await;
            socket.next().await.unwrap().unwrap();
            for event in initial {
                socket
                    .send(Message::Text(event.to_string().into()))
                    .await
                    .unwrap();
            }
            released.await.unwrap();
            if ending != "disconnect" {
                socket
                    .send(Message::Text(terminal.to_string().into()))
                    .await
                    .unwrap();
            }
        } else {
            read_http_request(&mut socket).await;
            let mut response = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n".to_owned();
            if headers {
                for (name, value) in &quota_headers {
                    response.push_str(&format!("{name}: {value}\r\n"));
                }
            }
            response.push_str("\r\n");
            socket.write_all(response.as_bytes()).await.unwrap();
            for event in initial {
                write_http_chunk(&mut socket, &format!("data: {event}\n\n")).await;
            }
            released.await.unwrap();
            if ending != "disconnect" {
                write_http_chunk(&mut socket, &format!("data: {terminal}\n\n")).await;
                socket.write_all(b"0\r\n\r\n").await.unwrap();
            }
        }
    });
    (base_url, release, task)
}
