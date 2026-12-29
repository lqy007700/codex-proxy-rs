//! 验证网关特化恢复与普通上游错误透传的边界

use super::precommit::stream_failure;
use super::*;
use gateway_core::error::TransientRetryPolicy;

#[tokio::test]
async fn transient_failure_recovery_requires_open_replay_boundary() {
    for websocket in [false, true] {
        for (status, code) in [
            (Some(500), Some("server_error")),
            (Some(500), Some("Vendor.Future.v2")),
            (Some(500), None),
            (Some(503), Some("server_error")),
            (Some(503), Some("Vendor.Future.v2")),
            (Some(503), None),
            (None, Some("server_error")),
            (Some(503), Some("server_is_overloaded")),
            (None, Some("server_is_overloaded")),
            (None, Some("slow_down")),
        ] {
            let capacity = matches!(code, Some("server_is_overloaded" | "slow_down"));
            for (response_failed, boundary_event) in [false, true].into_iter().flat_map(|failed| {
                [
                    None,
                    Some(json!({"type":"response.output_text.delta","response_id":"resp_503","item_id":"msg_503","output_index":0,"content_index":0,"delta":"hello"})),
                    Some(json!({"type":"response.function_call_arguments.delta","item_id":"call_1","output_index":0,"delta":"{}"})),
                    Some(json!({"type":"vendor.future.event","data":{"unknown":true}})),
                ].map(|event| (failed, event))
            }) {
                let replay_closed = boundary_event.is_some();
                let store = Arc::new(MemoryAccountStore::default());
                create_account(&store, "acct_provider_contract").await;
                let mut error =
                    json!({"type":"server_error","message":"You can retry your request."});
                if let Some(code) = code {
                    error["code"] = json!(code);
                }
                let mut failure = if response_failed {
                    json!({"type":"response.failed","response":{"id":"resp_503","status":"failed","error":error}})
                } else {
                    json!({"type":"error","sequence_number":3,"error":error})
                };
                if let Some(status) = status {
                    failure["status"] = json!(status);
                }
                let mut upstream_events = vec![
                    json!({"type":"codex.response.metadata","metadata":{}}),
                    json!({"type":"response.created","response":{"id":"resp_503","status":"in_progress","output":[]}}),
                    json!({"type":"response.in_progress","response":{"id":"resp_503","status":"in_progress","output":[]}}),
                ];
                if let Some(event) = boundary_event {
                    upstream_events.push(event);
                }
                upstream_events.push(json!({"type":"keepalive","sequence_number":2}));
                // 元数据可替换，但不能重新打开已被输出或未知事件关闭的恢复窗口
                upstream_events.push(json!({
                    "type": "response.metadata",
                    "response_id": "resp_503",
                    "headers": {"x-codex-turn-state": "turn-503"},
                    "metadata": {"type": "safety_buffering", "use_cases": ["cyber"]}
                }));
                let last_prelude_type = upstream_events.last().unwrap()["type"].as_str().unwrap().to_owned();
                let terminal = failure.clone();
                let (release, released) = oneshot::channel();
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let base = format!("http://{}", listener.local_addr().unwrap());
                let server = tokio::spawn(async move {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    if websocket {
                        let mut socket = accept_codex_test_websocket(socket).await;
                        socket.next().await.unwrap().unwrap();
                        for event in upstream_events {
                            socket
                                .send(Message::Text(event.to_string().into()))
                                .await
                                .unwrap();
                        }
                        released.await.unwrap();
                        socket.send(Message::Text(terminal.to_string().into())).await.unwrap();
                    } else {
                        read_http_request(&mut socket).await;
                        let body = upstream_events
                            .iter()
                            .map(|event| {
                                gateway_protocol::openai::sse::encode_sse_event(
                                    event["type"].as_str().unwrap(),
                                    &event.to_string(),
                                )
                            })
                            .collect::<String>();
                        let terminal = gateway_protocol::openai::sse::encode_sse_event(
                            terminal["type"].as_str().unwrap(), &terminal.to_string(),
                        );
                        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}", body.len() + terminal.len()).as_bytes()).await.unwrap();
                        released.await.unwrap();
                        socket.write_all(terminal.as_bytes()).await.unwrap();
                    }
                });
                let operation = if websocket {
                    capacity_websocket_operation()
                } else {
                    http_generate_operation()
                };
                let mut stream = provider_with_base_url(&store, base)
                    .execute(
                        planned_request("openai", operation),
                        context("req_service_unavailable", CancellationToken::new()),
                    )
                    .await
                    .unwrap();
                let mut events = Vec::new();
                // 明确验证已交付事件的屏障，不让 HTTP chunk 合并把事件留在原子失败批次
                loop {
                    let event = timeout(Duration::from_secs(3), stream.next()).await.unwrap().unwrap().unwrap();
                    let last_prelude = event.wire_event().is_some_and(|wire| wire.event_type() == Some(last_prelude_type.as_str()));
                    events.push(event);
                    if last_prelude { break; }
                }
                release.send(()).unwrap();
                let (terminal_events, mut error) = stream_failure(&mut stream).await;
                events.extend(terminal_events);
                assert_eq!(
                    error.kind(),
                    if capacity {
                        ProviderErrorKind::UpstreamCapacityUnavailable
                    } else {
                        ProviderErrorKind::Unavailable
                    }
                );
                assert_eq!(error.upstream_status(), status);
                assert_eq!(error.send_state(), UpstreamSendState::Sent);
                assert_eq!(error.replay_is_safe(), !replay_closed);
                if replay_closed {
                    assert!(error.pre_delivery_retry().is_none());
                    assert!(events.iter().any(
                        |event| event.has_client_event() && !event.is_replayable_prelude()
                    ));
                } else {
                    assert!(!error.retry_is_prohibited());
                    let Some(PreDeliveryRetry::SameAccountTransientRetry {
                        max_retries,
                        initial_delay,
                        max_delay,
                        jitter,
                        policy:
                            TransientRetryPolicy::RetryThenRotateAccountWithBudget {
                                max_total_retries,
                                track_client_retry_failure,
                            },
                    }) = error.pre_delivery_retry()
                    else {
                        panic!("expected shared bounded service failure recovery")
                    };
                    assert_eq!(
                        (max_retries.get(), max_total_retries.get()),
                        (2, gateway_core::account::MAX_RECOVERY_ATTEMPTS)
                    );
                    assert_eq!(track_client_retry_failure, !capacity);
                    assert_eq!(initial_delay, Duration::from_millis(500));
                    assert_eq!(max_delay, Duration::from_secs(2));
                    assert!(
                        (Duration::from_millis(50)..Duration::from_millis(250)).contains(&jitter)
                    );
                    assert!(
                        events
                            .iter()
                            .filter(|event| event.has_client_event())
                            .all(|event| event.is_replayable_prelude())
                    );
                }
                assert_eq!(
                    serde_json::from_str::<Value>(error.raw_upstream_error().unwrap().as_str())
                        .unwrap(),
                    failure
                );
                events.extend(error.take_atomic_client_events());
                assert_eq!(
                    events.last().unwrap().wire_event().unwrap().data(),
                    &failure
                );
                let account = store.account("acct_provider_contract").unwrap();
                assert_eq!(account.credential_state(), CredentialState::Ready);
                assert_eq!(account.quota().access(), QuotaAccessState::Unknown);
                server.await.unwrap();
            }
        }
    }
}

#[tokio::test]
async fn tunnel_retry_requires_cloudflare_http_530_and_exact_1033_body() {
    for (status, body, ray, retry) in [
        (530, "error code: 1033\n", true, true),
        (530, "error code: 1033", false, false),
        (530, "error code: 10330", true, false),
        (502, "error code: 1033", true, false),
    ] {
        let store = Arc::new(MemoryAccountStore::default());
        create_account(&store, "acct_provider_contract").await;
        let server = MockServer::start().await;
        let mut response = ResponseTemplate::new(status).set_body_string(body);
        if ray {
            response = response.insert_header("cf-ray", "123456789abcdef0-LAX");
        }
        Mock::given(method("POST"))
            .and(path("/codex/responses"))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        let mut stream = provider_with_base_url(&store, server.uri())
            .execute(
                planned_request("openai", http_generate_operation()),
                context("req_tunnel", CancellationToken::new()),
            )
            .await
            .unwrap();
        let (_, error) = stream_failure(&mut stream).await;
        assert_eq!(error.retry_is_prohibited(), !retry);
        assert_eq!(error.replay_is_safe(), retry);
        assert_eq!(
            error
                .client_visible_upstream_response()
                .unwrap()
                .body()
                .as_ref(),
            body.as_bytes()
        );
        assert_eq!(
            matches!(error.pre_delivery_retry(),
            Some(PreDeliveryRetry::SameAccountTransientRetry {
                policy: TransientRetryPolicy::RetryOncePerRequest, initial_delay, max_retries, ..
            }) if initial_delay == Duration::from_secs(1) && max_retries.get() == 1),
            retry
        );
    }
}

#[tokio::test]
async fn service_failure_opening_rejections_request_bounded_retry_and_keep_response() {
    for (websocket, status) in [false, true]
        .into_iter()
        .flat_map(|ws| [500, 503].map(|status| (ws, status)))
    {
        for body in [
            r#"{ "error":{"code":"server_error","type":"server_error","message":"retry later"} }"#,
            r#"{"error":{"code":"Vendor.Future.v2","message":"retry later"}}"#,
            r#"{"error":{"message":"retry later"}}"#,
            "Service temporarily unavailable",
        ] {
            let store = Arc::new(MemoryAccountStore::default());
            create_account(&store, "acct_provider_contract").await;
            let server = MockServer::start().await;

            Mock::given(method(if websocket { "GET" } else { "POST" }))
                .and(path("/codex/responses"))
                .respond_with(
                    ResponseTemplate::new(status)
                        .insert_header("retry-after", "17")
                        .set_body_string(body),
                )
                .expect(1)
                .mount(&server)
                .await;
            let operation = if websocket {
                capacity_websocket_operation()
            } else {
                http_generate_operation()
            };
            let mut stream = provider_with_base_url(&store, server.uri())
                .execute(
                    planned_request("openai", operation),
                    context("req_server_error_opening", CancellationToken::new()),
                )
                .await
                .unwrap();
            let (_, error) = stream_failure(&mut stream).await;
            assert!(error.replay_is_safe());
            assert!(!error.retry_is_prohibited());
            assert!(matches!(
                error.pre_delivery_retry(),
                Some(PreDeliveryRetry::SameAccountTransientRetry {
                    policy: TransientRetryPolicy::RetryThenRotateAccountWithBudget { max_total_retries, track_client_retry_failure: true },
                    max_retries,
                    ..
                }) if max_retries.get() == 2 && max_total_retries.get() == gateway_core::account::MAX_RECOVERY_ATTEMPTS
            ));
            assert_eq!(error.retry_after(), Some(Duration::from_secs(17)));
            let response = error.client_visible_upstream_response().unwrap();
            assert_eq!(response.status(), status);
            assert_eq!(response.body().as_ref(), body.as_bytes());
            server.verify().await;
        }
    }
}

#[tokio::test]
async fn ordinary_http_and_websocket_opening_errors_remain_client_decisions() {
    for websocket in [false, true] {
        for status in [409, 502, 504] {
            let store = Arc::new(MemoryAccountStore::default());
            create_account(&store, "acct_provider_contract").await;
            let server = MockServer::start().await;
            let body = r#"{ "error":{"code":"Vendor.Future.v2","type":"server_error","message":"upstream failed","future":9007199254740993} }"#;
            Mock::given(method(if websocket { "GET" } else { "POST" }))
                .and(path("/codex/responses"))
                .respond_with(
                    ResponseTemplate::new(status)
                        .insert_header("content-type", "application/json")
                        .insert_header("retry-after", "17")
                        .set_body_string(body),
                )
                .expect(2)
                .mount(&server)
                .await;
            let provider = provider_with_base_url_and_retry_budget(&store, server.uri(), 0);
            // 同一会话的下一次请求仍使用原传输，普通拒绝不污染 WS 回退状态
            for _ in 0..2 {
                let operation = if websocket {
                    capacity_websocket_operation()
                } else {
                    http_generate_operation()
                };
                let mut stream = provider
                    .clone()
                    .execute(
                        planned_request("openai", operation),
                        context("req_passthrough_recovery", CancellationToken::new()),
                    )
                    .await
                    .unwrap();
                let (_, error) = stream_failure(&mut stream).await;
                assert!(
                    error.retry_is_prohibited(),
                    "websocket={websocket}, status={status}"
                );
                assert!(!error.replay_is_safe());
                assert!(error.pre_delivery_retry().is_none());
                let response = error.client_visible_upstream_response().unwrap();
                assert_eq!(response.status(), status);
                assert_eq!(response.body().as_ref(), body.as_bytes());
                assert!(response.headers().iter().any(
                    |header| header.name() == "retry-after" && header.value().as_ref() == b"17"
                ));
            }
            server.verify().await;
        }
    }
}

#[tokio::test]
async fn ordinary_stream_failures_preserve_original_events_without_proxy_retry() {
    for websocket in [false, true] {
        for (status, code) in [
            (None, Some("Vendor.Future.v2")),
            (None, None),
            (Some(500), Some("invalid_prompt")),
            (Some(503), Some("invalid_prompt")),
            (Some(502), Some("server_error")),
            (Some(504), Some("server_error")),
        ] {
            let store = Arc::new(MemoryAccountStore::default());
            create_account(&store, "acct_provider_contract").await;
            let created = json!({"type":"response.created","response":{"id":"resp_failure","status":"in_progress","output":[]}});
            let mut failed = json!({"type":"response.failed","response":{"id":"resp_failure","status":"failed","output":[],"error":{"type":"server_error","message":"original failure","headers":{"Retry-After":"17"},"future":{"keep":true}}}});
            if let Some(code) = code {
                failed["response"]["error"]["code"] = json!(code);
            }
            if let Some(status) = status {
                failed["status_code"] = json!(status);
            }
            let expected = vec![created.clone(), failed.clone()];
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                if websocket {
                    let mut socket = accept_codex_test_websocket(socket).await;
                    socket.next().await.unwrap().unwrap();
                    for event in [created, failed] {
                        socket
                            .send(Message::Text(event.to_string().into()))
                            .await
                            .unwrap();
                    }
                } else {
                    read_http_request(&mut socket).await;
                    let body = [created, failed]
                        .iter()
                        .map(|event| {
                            gateway_protocol::openai::sse::encode_sse_event(
                                event["type"].as_str().unwrap(),
                                &event.to_string(),
                            )
                        })
                        .collect::<String>();
                    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                }
            });
            let operation = if websocket {
                capacity_websocket_operation()
            } else {
                http_generate_operation()
            };
            let mut stream = provider_with_base_url(&store, base)
                .execute(
                    planned_request("openai", operation),
                    context("req_stream_passthrough", CancellationToken::new()),
                )
                .await
                .unwrap();
            let (mut events, mut error) = stream_failure(&mut stream).await;
            assert!(
                events
                    .iter()
                    .filter(|event| event.has_client_event())
                    .all(|event| event.is_replayable_prelude())
            );
            assert!(error.retry_is_prohibited());
            assert_eq!(error.upstream_status(), status);
            assert!(error.pre_delivery_retry().is_none());
            assert_eq!(error.retry_after(), Some(Duration::from_secs(17)));
            events.extend(error.take_atomic_client_events());
            let atomic = events;
            assert_eq!(
                atomic
                    .iter()
                    .filter_map(|event| event.wire_event().map(|wire| wire.data().clone()))
                    .collect::<Vec<_>>(),
                expected
            );
            server.await.unwrap();
        }
    }
}

#[cfg(target_os = "linux")]
mod native_tls {
    use super::*;

    fn run_isolated_default_tls() -> bool {
        const CHILD: &str = "CPR_TEST_NATIVE_TLS_RECOVERY";
        if std::env::var_os(CHILD).is_some() {
            return false;
        }
        // Cargo 的 SSL_CERT_FILE 会选择 rustls；只在子进程中固定默认 native TLS 路径
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(CHILD, "1")
            .env_remove(provider_openai::transport::tls::CODEX_CA_CERT_ENV)
            .env_remove(provider_openai::transport::tls::SSL_CERT_FILE_ENV)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        true
    }

    async fn failure_at(base: String) -> gateway_core::error::ProviderError {
        let store = Arc::new(MemoryAccountStore::default());
        create_account(&store, "acct_provider_contract").await;
        let mut stream = provider_with_base_url(&store, base)
            .execute(
                planned_request("openai", http_generate_operation()),
                context("req_tls_recovery", CancellationToken::new()),
            )
            .await
            .unwrap();
        let (_, error) = timeout(Duration::from_secs(5), stream_failure(&mut stream))
            .await
            .unwrap();
        assert_eq!(error.send_state(), UpstreamSendState::NotSent);
        error
    }

    enum HandshakeFailure {
        Eof,
        Reset,
        Alert,
    }

    async fn rejected_handshake(failure: HandshakeFailure) -> gateway_core::error::ProviderError {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!(
            "https://localhost:{}",
            listener.local_addr().unwrap().port()
        );
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut header = [0_u8; 5];
            socket.read_exact(&mut header).await.unwrap();
            assert_eq!(header[0], 22);
            let mut hello = vec![0; usize::from(u16::from_be_bytes([header[3], header[4]]))];
            socket.read_exact(&mut hello).await.unwrap();
            // 读完 ClientHello 再断开，确保故障发生在 TLS 握手期间
            match failure {
                HandshakeFailure::Eof => socket.shutdown().await.unwrap(),
                HandshakeFailure::Reset => socket.set_zero_linger().unwrap(),
                HandshakeFailure::Alert => {
                    socket.write_all(&[21, 3, 3, 0, 2, 2, 40]).await.unwrap();
                    socket.shutdown().await.unwrap();
                }
            }
        });
        let error = failure_at(base).await;
        server.await.unwrap();
        error
    }

    #[tokio::test]
    async fn handshake_eof_requests_bounded_same_account_connection_recovery() {
        if run_isolated_default_tls() {
            return;
        }
        let error = rejected_handshake(HandshakeFailure::Eof).await;
        assert!(error.error_details().unwrap().contains("unexpected EOF"));
        assert_eq!(
            error.pre_delivery_retry(),
            Some(PreDeliveryRetry::SameAccountConnectionRetry {
                transport: AttemptTransport::Fallback
            })
        );
    }

    #[tokio::test]
    async fn handshake_reset_requests_bounded_same_account_connection_recovery() {
        if run_isolated_default_tls() {
            return;
        }
        let error = rejected_handshake(HandshakeFailure::Reset).await;
        assert_eq!(error.diagnostic().unwrap().code(), Some("tcp_reset"));
        assert_eq!(
            error.pre_delivery_retry(),
            Some(PreDeliveryRetry::SameAccountConnectionRetry {
                transport: AttemptTransport::Fallback
            })
        );
    }

    #[tokio::test]
    async fn handshake_alert_does_not_request_connection_recovery() {
        if run_isolated_default_tls() {
            return;
        }
        let error = rejected_handshake(HandshakeFailure::Alert).await;
        assert!(error.error_details().unwrap().contains("handshake failure"));
        assert!(error.pre_delivery_retry().is_none());
    }

    #[tokio::test]
    async fn untrusted_certificate_does_not_request_connection_recovery() {
        if run_isolated_default_tls() {
            return;
        }
        use openssl::{
            asn1::Asn1Time,
            hash::MessageDigest,
            pkey::PKey,
            rsa::Rsa,
            ssl::{SslAcceptor, SslMethod},
            x509::{X509, X509NameBuilder},
        };
        let key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
        let mut name = X509NameBuilder::new().unwrap();
        name.append_entry_by_text("CN", "localhost").unwrap();
        let name = name.build();
        let mut certificate = X509::builder().unwrap();
        certificate.set_version(2).unwrap();
        certificate.set_subject_name(&name).unwrap();
        certificate.set_issuer_name(&name).unwrap();
        certificate.set_pubkey(&key).unwrap();
        certificate
            .set_not_before(&Asn1Time::days_from_now(0).unwrap())
            .unwrap();
        certificate
            .set_not_after(&Asn1Time::days_from_now(1).unwrap())
            .unwrap();
        certificate.sign(&key, MessageDigest::sha256()).unwrap();
        let mut acceptor = SslAcceptor::mozilla_intermediate(SslMethod::tls()).unwrap();
        acceptor.set_private_key(&key).unwrap();
        acceptor.set_certificate(&certificate.build()).unwrap();
        let acceptor = acceptor.build();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!(
            "https://localhost:{}",
            listener.local_addr().unwrap().port()
        );
        let server = tokio::task::spawn_blocking(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            assert!(acceptor.accept(socket).is_err());
        });
        let error = failure_at(base).await;
        assert!(
            error
                .error_details()
                .unwrap()
                .contains("certificate verify failed")
        );
        assert!(error.pre_delivery_retry().is_none());
        server.await.unwrap();
    }
}

fn overload_event(no_more_retry: bool) -> Value {
    let mut headers = json!({"retry-after": "30", "retry-after-ms": "30000"});
    if no_more_retry {
        headers["x-retry-metadata"] = json!("NO_MORE_RETRY");
    }
    json!({
        "type": "error",
        "error": {
            "type": "service_unavailable_error",
            "code": "server_is_overloaded",
            "message": "Our servers are currently overloaded. Please try again later.",
            "headers": headers
        }
    })
}

#[tokio::test]
async fn upstream_no_more_retry_blocks_same_account_recovery_for_a_short_retry_after() {
    for (name, websocket, status, body, content_type, blocked, tracks_client_failure, kind) in [
        (
            "sse-capacity",
            false,
            200,
            format!("event: error\ndata: {}\n\n", overload_event(true)),
            "text/event-stream",
            true,
            false,
            ProviderErrorKind::UpstreamCapacityUnavailable,
        ),
        (
            "sse-capacity-without-signal",
            false,
            200,
            format!("event: error\ndata: {}\n\n", overload_event(false)),
            "text/event-stream",
            false,
            false,
            ProviderErrorKind::UpstreamCapacityUnavailable,
        ),
        (
            "http-server-error",
            false,
            503,
            json!({"error":{"code":"server_error","type":"server_error","message":"retry later","headers":{"x-retry-metadata":"NO_MORE_RETRY","retry-after":"30"}}}).to_string(),
            "application/json",
            true,
            true,
            ProviderErrorKind::Unavailable,
        ),
        (
            "websocket-capacity",
            true,
            503,
            json!({"error":{"code":"server_is_overloaded","type":"server_error","message":"Selected model is at capacity. Please try a different model.","headers":{"x-retry-metadata":"NO_MORE_RETRY","retry-after":"30"}}}).to_string(),
            "application/json",
            true,
            false,
            ProviderErrorKind::UpstreamCapacityUnavailable,
        ),
    ] {
        let store = Arc::new(MemoryAccountStore::default());
        create_account(&store, "acct_provider_contract").await;
        let server = MockServer::start().await;
        let mut response = ResponseTemplate::new(status).insert_header("content-type", content_type);
        if status != 200 {
            response = response.insert_header("retry-after", "30");
        }
        Mock::given(method(if websocket { "GET" } else { "POST" }))
            .and(path("/codex/responses"))
            .respond_with(response.set_body_string(body))
            .expect(1)
            .mount(&server)
            .await;
        let operation = if websocket {
            capacity_websocket_operation()
        } else {
            http_generate_operation()
        };
        let mut stream = provider_with_base_url(&store, server.uri())
            .execute(
                planned_request("openai", operation),
                context("req_no_more_retry", CancellationToken::new()),
            )
            .await
            .unwrap();
        let (_, error) = stream_failure(&mut stream).await;
        assert_eq!(error.kind(), kind, "{name}");
        assert_eq!(error.same_account_retry_blocked(), blocked, "{name}");
        assert!(!error.retry_is_prohibited(), "{name}");
        assert_eq!(error.retry_after(), Some(Duration::from_secs(30)), "{name}");
        assert!(
            matches!(
                error.pre_delivery_retry(),
                Some(PreDeliveryRetry::SameAccountTransientRetry {
                    policy: TransientRetryPolicy::RetryThenRotateAccountWithBudget {
                        track_client_retry_failure,
                        ..
                    },
                    ..
                }) if track_client_retry_failure == tracks_client_failure
            ),
            "{name} preserved the exhaustion policy: {:?}",
            error.pre_delivery_retry()
        );
        server.verify().await;
    }
}

#[tokio::test]
async fn history_rejection_replays_only_automatic_continuation_before_output() {
    use gateway_core::engine::admission::{
        ClientAdmissionDecision, ClientAdmissionError, ClientAdmissionPort,
        ClientAdmissionRecovery, ClientAdmissionRequest, ClientAdmissionRestoreResult,
    };
    use gateway_core::engine::continuation::{
        NativeContinuationPin, NativeContinuationPort, NativeContinuationStoreError,
    };
    use gateway_core::engine::execution::{
        ClientApiKeyUsageSink, DefaultExecutionService, ExecutionRequestMetadata, ExecutionService,
        StartExecution,
    };
    use gateway_core::engine::provider::{Provider, ProviderRegistry};
    use gateway_core::engine::{CommitRequirement, EngineError};
    use gateway_core::policy::{ClientPolicy, PlaintextClientApiKey, RateLimits};
    use gateway_core::runtime::RuntimeSnapshotHandle;
    use tokio_tungstenite::WebSocketStream;

    struct NoopPorts;
    impl ClientAdmissionPort for NoopPorts {
        fn abandon(&self, _: &ClientApiKeyId, _: &ModelRequestId) {}
        fn admit(
            &self,
            _: ClientAdmissionRequest,
        ) -> BoxFuture<'_, Result<ClientAdmissionDecision, ClientAdmissionError>> {
            Box::pin(async { Ok(ClientAdmissionDecision::Granted) })
        }
        fn release<'a>(
            &'a self,
            _: &'a ClientApiKeyId,
            _: &'a ModelRequestId,
        ) -> BoxFuture<'a, Result<bool, ClientAdmissionError>> {
            Box::pin(async { Ok(true) })
        }
        fn restore(
            &self,
            _: ClientAdmissionRecovery,
        ) -> BoxFuture<'_, Result<ClientAdmissionRestoreResult, ClientAdmissionError>> {
            Box::pin(async { Ok(ClientAdmissionRestoreResult::default()) })
        }
    }
    #[derive(Default)]
    struct MemoryContinuations(std::sync::Mutex<Vec<NativeContinuationPin>>);
    impl NativeContinuationPort for MemoryContinuations {
        fn resolve<'a>(
            &'a self,
            key: &'a ClientApiKeyId,
            previous: &'a PreviousResponseId,
        ) -> BoxFuture<'a, Result<Option<NativeContinuationPin>, NativeContinuationStoreError>>
        {
            Box::pin(async move {
                let pin = self
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|pin| pin.previous_response_id() == previous)
                    .cloned();
                if pin
                    .as_ref()
                    .is_some_and(|pin| pin.client_api_key_id() != key)
                {
                    return Err(NativeContinuationStoreError::ownership_mismatch());
                }
                Ok(pin)
            })
        }
        fn record<'a>(
            &'a self,
            pin: NativeContinuationPin,
        ) -> BoxFuture<'a, Result<(), NativeContinuationStoreError>> {
            Box::pin(async move {
                self.0.lock().unwrap().push(pin);
                Ok(())
            })
        }
    }
    impl ClientApiKeyUsageSink for NoopPorts {
        fn record_used(&self, _: &ClientApiKeyId) {}
    }
    #[async_trait::async_trait]
    impl gateway_core::diagnostics::OperationalDiagnostics for NoopPorts {
        async fn record_failure(
            &self,
            _: gateway_core::diagnostics::OperationalFailure,
        ) -> Result<(), gateway_core::error::StoreError> {
            Ok(())
        }
    }

    fn continuation_service(
        provider: Arc<dyn gateway_core::engine::provider::Provider>,
        settings: SettingsValues,
    ) -> DefaultExecutionService {
        let kind = ProviderKind::new("openai").unwrap();
        let scope = Arc::new(FrozenAccountScope::new(
            Arc::new(RuntimeAccountDirectory::new(BTreeMap::from([(
                ProviderAccountId::new("acct_provider_contract").unwrap(),
                RuntimeAccount::new(kind.clone(), BTreeSet::new()),
            )]))),
            ClientRoutingScope::all_accounts(),
        ));
        let snapshot = RuntimeSnapshot::new(
            ConfigRevision::new(1).unwrap(),
            settings,
            vec![kind.clone()],
            vec![ProviderModel::new(
                kind,
                UpstreamModelId::new("gpt-5.4").unwrap(),
                ModelCapabilities::new(BTreeSet::from([OperationKind::Generate]), Some(32_000))
                    .with_upstream_feature_validation(),
            )],
            vec![ClientPolicy::new(
                ClientApiKeyId::new("key_openai_contract").unwrap(),
                PlaintextClientApiKey::new("sk_openai_contract").unwrap(),
                scope,
                true,
                RateLimits::unlimited(),
            )],
        )
        .unwrap();
        DefaultExecutionService::new(
            RuntimeSnapshotHandle::new(snapshot),
            Arc::new(super::selection_retry::NoopExecutionStore),
            ProviderRegistry::new([provider as Arc<dyn Provider>]).unwrap(),
            Arc::new(NoopPorts),
            Arc::new(MemoryContinuations::default()),
            Arc::new(NoopPorts),
            Arc::new(NoopPorts),
        )
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Case {
        Bare,
        Prelude,
        Parallel,
        Repeated,
        Explicit,
        Output,
        UnknownEvent,
        OtherParam,
        OtherCode,
        OtherStatus,
        NoMoreRetry,
    }

    async fn send(ws: &mut WebSocketStream<TcpStream>, event: Value) {
        ws.send(Message::Text(event.to_string().into()))
            .await
            .unwrap();
    }

    async fn receive(ws: &mut WebSocketStream<TcpStream>, previous: Option<&str>) -> Value {
        let message = ws.next().await.unwrap().unwrap();
        let frame: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
        assert_eq!(
            frame.get("previous_response_id"),
            previous.map(Value::from).as_ref()
        );
        frame
    }

    async fn complete(ws: &mut WebSocketStream<TcpStream>, id: &str, output: Value) {
        send(ws, json!({"type":"response.created","response":{"id":id,"status":"in_progress","output":[]}})).await;
        send(ws, json!({"type":"response.completed","response":{"id":id,"status":"completed","output":output}})).await;
    }

    async fn run(
        service: &DefaultExecutionService,
        input: Value,
        explicit: bool,
    ) -> (Vec<String>, Result<String, EngineError>) {
        let mut body = json!({"model":"gpt-5.4","stream":true,"store":false,"input":input,"extra_field":{"keep":true}});
        if explicit {
            body["previous_response_id"] = json!("resp_seed");
        }
        let payload = ProtocolPayload::json_object("openai", body.as_object().unwrap().clone())
            .unwrap()
            .with_context(Map::from_iter([(
                "session_id".to_owned(),
                json!("history-session"),
            )]));
        let request = StartExecution {
            client: service.authenticate("sk_openai_contract").unwrap(),
            public_model: PublicModelId::new("gpt-5.4").unwrap(),
            operation: Operation::Generate(GenerateRequest::from_protocol_payload(payload)),
            metadata: ExecutionRequestMetadata {
                protocol: "openai".to_owned(),
                endpoint: "/v1/responses".to_owned(),
                transport: ClientTransport::HttpSse,
                stream: true,
                client_ip: None,
                user_agent: None,
                previous_response_id: explicit.then(|| PreviousResponseId::new("resp_seed")),
            },
        };
        let mut session = service.start(request).await.unwrap().session;
        let mut visible = Vec::new();
        let mut completed = None;
        loop {
            let batch = match session.next_event().await {
                Ok(Some(batch)) => batch,
                Ok(None) => return (visible, Ok(completed.unwrap())),
                Err(error) => return (visible, Err(error)),
            };
            if batch.commit_requirement() == CommitRequirement::CommitBeforeDelivery {
                session.commit_downstream(Some(200)).await.unwrap();
            }
            for event in batch.into_provider_events() {
                if let Some(name) = event.wire_event().and_then(|wire| wire.event_type()) {
                    visible.push(name.to_owned());
                }
                for fact in event.canonical_facts() {
                    if let GatewayEvent::Completed(meta) = fact {
                        assert!(completed.replace(meta.response_id().to_owned()).is_none());
                    }
                }
            }
        }
    }

    for case in [
        Case::Bare,
        Case::Prelude,
        Case::Parallel,
        Case::Repeated,
        Case::Explicit,
        Case::Output,
        Case::UnknownEvent,
        Case::OtherParam,
        Case::OtherCode,
        Case::OtherStatus,
        Case::NoMoreRetry,
    ] {
        let store = Arc::new(MemoryAccountStore::default());
        create_account(&store, "acct_provider_contract").await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = crate::admin::initialized_test_provider(
            store,
            format!("http://{}", listener.local_addr().unwrap()),
        )
        .await;
        let service = continuation_service(
            provider,
            SettingsValues::new(3, "smart", Default::default(), None, None)
                .with_max_account_rotations(0),
        );
        let first = json!({"role":"user","content":"one"});
        let assistant = json!({"type":"message","id":"msg_first","role":"assistant","status":"completed","content":[{"type":"output_text","text":"ok"}]});
        let next = json!({"role":"user","content":"two"});
        let last = json!({"role":"user","content":"three"});
        let full = json!([first, assistant, next]);
        let success = matches!(case, Case::Bare | Case::Prelude | Case::Parallel);
        let mut failure = json!({"type":"error","status":400,"error":{
            "code":"unsupported_persisted_item_context","type":"invalid_request_error",
            "param":"previous_response_id","message":"Cannot replay this history"
        }});
        match case {
            Case::OtherParam => failure["error"]["param"] = json!("input"),
            Case::OtherCode => failure["error"]["code"] = json!("invalid_value"),
            Case::OtherStatus => failure["status"] = json!(422),
            Case::NoMoreRetry => {
                failure["error"]["headers"] = json!({"x-retry-metadata":"NO_MORE_RETRY"})
            }
            _ => {}
        }
        let upstream = async {
            let mut ws = accept_codex_test_websocket(listener.accept().await.unwrap().0).await;
            receive(&mut ws, None).await;
            // 并发请求留下另一条前缀也匹配的空闲连接，恢复时不能再次缩短输入
            let _branch = if case == Case::Parallel {
                let mut other =
                    accept_codex_test_websocket(listener.accept().await.unwrap().0).await;
                receive(&mut other, None).await;
                complete(&mut other, "resp_branch", json!([])).await;
                Some(other)
            } else {
                None
            };
            complete(&mut ws, "resp_seed", json!([assistant])).await;
            assert_eq!(
                receive(&mut ws, Some("resp_seed")).await["input"],
                json!([next])
            );
            if matches!(case, Case::Prelude | Case::Output | Case::UnknownEvent) {
                send(&mut ws, json!({"type":"response.created","response":{"id":"resp_rejected","status":"in_progress","output":[]}})).await;
            }
            if case == Case::Output {
                send(&mut ws, json!({"type":"response.output_text.delta","response_id":"resp_rejected","item_id":"msg_partial","output_index":0,"content_index":0,"delta":"partial"})).await;
            } else if case == Case::UnknownEvent {
                send(
                    &mut ws,
                    json!({"type":"response.future","response_id":"resp_rejected"}),
                )
                .await;
            }
            send(&mut ws, failure.clone()).await;
            if success || case == Case::Repeated {
                let mut fresh =
                    accept_codex_test_websocket(listener.accept().await.unwrap().0).await;
                let replay = receive(&mut fresh, None).await;
                assert_eq!(replay["input"], full);
                assert_eq!(replay["extra_field"], json!({"keep":true}));
                if case == Case::Repeated {
                    send(&mut fresh, failure.clone()).await;
                    return;
                }
                complete(&mut fresh, "resp_replayed", json!([])).await;
                assert_eq!(
                    receive(&mut fresh, Some("resp_replayed")).await["input"],
                    json!([last])
                );
                complete(&mut fresh, "resp_next", json!([])).await;
            }
        };
        let client = async {
            let seed = run(&service, json!([first]), false);
            if case == Case::Parallel {
                let (a, b) = tokio::join!(seed, run(&service, json!([first]), false));
                let mut ids = [a.1.unwrap(), b.1.unwrap()];
                ids.sort();
                assert_eq!(ids, ["resp_branch", "resp_seed"]);
            } else {
                assert_eq!(seed.await.1.unwrap(), "resp_seed");
            }
            let explicit = case == Case::Explicit;
            let input = if explicit {
                json!([next])
            } else {
                full.clone()
            };
            let (visible, result) = run(&service, input, explicit).await;
            if success {
                assert_eq!(result.unwrap(), "resp_replayed");
                assert!(
                    !visible
                        .iter()
                        .any(|name| matches!(name.as_str(), "error" | "response.failed"))
                );
                let third = json!([first, assistant, next, last]);
                assert_eq!(run(&service, third, false).await.1.unwrap(), "resp_next");
            } else {
                let Err(EngineError::Provider(error)) = result else {
                    panic!("expected original error for {case:?} with {visible:?}");
                };
                assert_eq!(
                    error.upstream_code().unwrap().as_str(),
                    failure["error"]["code"]
                );
                assert!(error.retry_is_prohibited());
                if case == Case::Output {
                    assert!(
                        visible
                            .iter()
                            .any(|name| name == "response.output_text.delta")
                    );
                }
            }
        };
        timeout(Duration::from_secs(5), async {
            tokio::join!(upstream, client)
        })
        .await
        .unwrap_or_else(|_| panic!("unexpected request sequence for {case:?}"));
    }
}
