//! Images 与 Live 的账号资格、混合池、亲和和失败换号回归

use super::*;
use gateway_core::account::{AccountAffinity, ProviderAccountUpdate};
use wiremock::matchers::path_regex;

const PLUS: &str = "acct_provider_contract";
const FREE: [&str; 3] = ["acct_scope_new", "acct_scope_old", "acct_scope_same"];

pub(super) async fn oauth_account(store: &MemoryAccountStore, id: &str, plan: Option<&str>) {
    let mut verified_account = profile(&format!("chatgpt-{id}"));
    verified_account.plan_type = plan.map(str::to_owned);
    store
        .seed_oauth_credential(ImportCodexOAuthCredential {
            account_id: id.to_owned(),
            name: id.to_owned(),
            secret: secret(&format!("at-{id}")),
            verified_account,
            next_refresh_at: Some(Utc::now() + chrono::Duration::minutes(30)),
            enabled: true,
        })
        .await;
}

fn image(kind: ImageRequestKind, body: Value) -> Operation {
    Operation::GenerateImage(ImageRequest::from_raw_json(
        kind,
        RawJsonPayload::new("openai", Bytes::from(serde_json::to_vec(&body).unwrap())).unwrap(),
    ))
}

fn plan_restricted_requests(body: Value) -> [ProviderRequest; 3] {
    let headers = body
        .get("session_id")
        .and_then(Value::as_str)
        .map(|session| {
            gateway_core::operation::ProviderHttpHeader::new(
                "session-id",
                Bytes::copy_from_slice(session.as_bytes()),
            )
        })
        .into_iter()
        .collect();
    [
        planned_provider_endpoint_request(
            "openai",
            image(ImageRequestKind::Generation, body.clone()),
        ),
        planned_provider_endpoint_request("openai", image(ImageRequestKind::Edit, body)),
        super::super::live::live_request_with_headers(headers),
    ]
}

fn selection_attempt(
    accounts: AccountAttemptContext,
    affinity: AccountAffinity,
    index: u32,
) -> AttemptContext {
    AttemptContext::new(
        RequestAttemptContext::new(
            ModelRequestId::new("req_account_eligibility").unwrap(),
            ClientApiKeyId::new("key_openai_contract").unwrap(),
        ),
        NonZeroU32::new(index).unwrap(),
        SystemTime::now() + Duration::from_secs(30),
        account_policy().with_openai_account_affinity(affinity),
        accounts.with_account_scope(contract_account_scope()),
        None,
        CancellationToken::new(),
    )
}

#[tokio::test]
async fn images_and_live_use_plus_in_a_pool_with_higher_weight_free_accounts() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(header("chatgpt-account-id", format!("chatgpt-{PLUS}")))
        .and(path_regex("/codex/images/.*"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[]})))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/codex/realtime/calls"))
        .and(header("chatgpt-account-id", format!("chatgpt-{PLUS}")))
        .respond_with(
            ResponseTemplate::new(201)
                .insert_header("location", "/v1/live/call_eligibility")
                .insert_header("content-type", "application/sdp")
                .set_body_string("v=0\r\n"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let store = Arc::new(MemoryAccountStore::default());
    oauth_account(&store, PLUS, Some("plus")).await;
    for id in FREE {
        oauth_account(&store, id, Some("free")).await;
        store.set_scheduling(id, None, AccountWeight::new(100).unwrap());
    }
    let leases = Arc::new(TestLeaseCoordinator::default());
    let provider = provider_with_affinity_and_base_url_and_leases(
        &store,
        Arc::default(),
        server.uri(),
        leases.clone(),
    );
    for request in plan_restricted_requests(json!({"model":"gpt-image-2","prompt":"test"})) {
        let mut stream = provider
            .clone()
            .execute(
                request,
                context("req_plus_endpoints", CancellationToken::new()),
            )
            .await
            .unwrap();
        assert_eq!(stream.metadata().provider_account_id().as_str(), PLUS);
        while let Some(event) = stream.next().await {
            event.unwrap();
        }
    }
    assert!(
        leases
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| request.account_id().as_str() == PLUS)
    );
}

#[tokio::test]
async fn images_and_live_never_fall_back_to_free_when_plus_is_excluded_or_free_is_pinned() {
    let server = MockServer::start().await;
    let store = Arc::new(MemoryAccountStore::default());
    oauth_account(&store, PLUS, Some("plus")).await;
    oauth_account(&store, FREE[0], Some("free")).await;
    let leases = Arc::new(TestLeaseCoordinator::default());
    let provider = provider_with_affinity_and_base_url_and_leases(
        &store,
        Arc::default(),
        server.uri(),
        leases.clone(),
    );
    let requests = plan_restricted_requests(json!({"model":"gpt-image-2"}))
        .into_iter()
        .chain(
            [ImageRequestKind::Generation, ImageRequestKind::Edit].map(|kind| {
                planned_provider_endpoint_request("openai", image(kind, json!({"prompt":"test"})))
            }),
        );
    for request in requests {
        for (required, excluded) in [
            (
                Some(ProviderAccountId::new(FREE[0]).unwrap()),
                BTreeSet::new(),
            ),
            (
                None,
                BTreeSet::from([ProviderAccountId::new(PLUS).unwrap()]),
            ),
        ] {
            for index in [1, 2] {
                let error = provider
                    .clone()
                    .execute(
                        request.clone(),
                        selection_attempt(
                            AccountAttemptContext::new(excluded.clone(), required.clone(), None),
                            AccountAffinity::Strict,
                            index,
                        ),
                    )
                    .await
                    .err()
                    .expect("Free must remain ineligible for Images and Live");
                assert_eq!(error.kind(), ProviderErrorKind::NoEligibleAccount);
                assert_eq!(error.send_state(), UpstreamSendState::NotSent);
            }
        }
    }
    assert!(leases.requests.lock().unwrap().is_empty());
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn images_and_live_escape_free_session_bindings_while_search_remains_available() {
    for mode in [
        AccountAffinity::Strict,
        AccountAffinity::Preferred,
        AccountAffinity::Relaxed,
    ] {
        let server = MockServer::start().await;
        let store = Arc::new(MemoryAccountStore::default());
        oauth_account(&store, PLUS, Some("plus")).await;
        oauth_account(&store, FREE[0], Some("free")).await;
        store.set_scheduling(FREE[0], None, AccountWeight::new(100).unwrap());
        let affinity = Arc::new(MemorySessionAffinity::default());
        let provider = provider_with_affinity_and_base_url(&store, affinity.clone(), server.uri());
        let search = Operation::Search(StandaloneSearchRequest::from_raw_json(
            RawJsonPayload::new(
                "openai",
                Bytes::from_static(br#"{"id":"plan-session","commands":{}}"#),
            )
            .unwrap(),
        ));
        let stream = provider
            .clone()
            .execute(
                planned_provider_endpoint_request("openai", search),
                selection_attempt(
                    AccountAttemptContext::new(BTreeSet::new(), None, None),
                    mode,
                    1,
                ),
            )
            .await
            .unwrap();
        assert_eq!(stream.metadata().provider_account_id().as_str(), FREE[0]);
        drop(stream);
        assert_eq!(affinity.binding_count(), 1);
        for request in plan_restricted_requests(json!({
            "model":"gpt-image-2", "session_id":"plan-session"
        })) {
            let key = affinity.lookup_keys()[0].clone();
            affinity.seed_binding(
                &ProviderKind::new("openai").unwrap(),
                &key,
                ProviderAccountId::new(FREE[0]).unwrap(),
            );
            let stream = provider
                .clone()
                .execute(
                    request,
                    selection_attempt(
                        AccountAttemptContext::new(BTreeSet::new(), None, None),
                        mode,
                        1,
                    ),
                )
                .await
                .unwrap();
            assert_eq!(stream.metadata().provider_account_id().as_str(), PLUS);
            drop(stream);
            assert_eq!(affinity.binding_count(), 1);
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn plan_eligibility_tracks_account_updates_without_affecting_text() {
    let server = MockServer::start().await;
    let store = Arc::new(MemoryAccountStore::default());
    oauth_account(&store, PLUS, Some("free")).await;
    let provider = provider_with_base_url(&store, server.uri());
    drop(
        provider
            .clone()
            .execute(
                planned_request("openai", generate_operation()),
                context("req_free_text", CancellationToken::new()),
            )
            .await
            .expect("Free can still use Responses"),
    );
    for plan in [
        Some("free"),
        Some(" FrEe "),
        Some("plus"),
        Some("free"),
        None,
        Some("future-plan"),
    ] {
        store
            .update_account(ProviderAccountUpdate {
                account_id: ProviderAccountId::new(PLUS).unwrap(),
                name: PLUS.to_owned(),
                email: None,
                plan_type: plan.map(str::to_owned),
            })
            .await
            .unwrap();
        for request in plan_restricted_requests(json!({"model":"gpt-image-2"})) {
            let result = provider
                .clone()
                .execute(
                    request,
                    context("req_plan_change", CancellationToken::new()),
                )
                .await;
            if matches!(plan, Some("free" | " FrEe ")) {
                let error = result.err().expect("Free must be excluded");
                assert_eq!(error.kind(), ProviderErrorKind::NoEligibleAccount);
                assert_eq!(error.send_state(), UpstreamSendState::NotSent);
            } else {
                drop(result.expect("unknown plans are not inferred to be Free"));
            }
        }
    }
}

#[tokio::test]
async fn api_key_images_bypass_chatgpt_plan_but_live_requires_oauth() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[]})))
        .expect(2)
        .mount(&server)
        .await;
    let store = Arc::new(MemoryAccountStore::default());
    store
        .seed_api_key(
            PLUS,
            server.uri(),
            provider_openai::credential::ResponsesTransport::Http,
        )
        .await;
    store
        .update_account(ProviderAccountUpdate {
            account_id: ProviderAccountId::new(PLUS).unwrap(),
            name: PLUS.to_owned(),
            email: None,
            plan_type: Some("free".to_owned()),
        })
        .await
        .unwrap();
    let provider = provider_with_base_url(&store, server.uri());
    let error = provider
        .clone()
        .execute(
            super::super::live::live_request_with_headers(Vec::new()),
            context("req_api_key_live", CancellationToken::new()),
        )
        .await
        .err()
        .expect("Live requires OAuth even when API Key credentials are available");
    assert_eq!(error.kind(), ProviderErrorKind::NoEligibleAccount);
    assert_eq!(error.send_state(), UpstreamSendState::NotSent);
    for kind in [ImageRequestKind::Generation, ImageRequestKind::Edit] {
        let mut stream = provider
            .clone()
            .execute(
                planned_provider_endpoint_request(
                    "openai",
                    image(kind, json!({"model":"gpt-image-2"})),
                ),
                context("req_api_key_images", CancellationToken::new()),
            )
            .await
            .unwrap();
        while let Some(event) = stream.next().await {
            event.unwrap();
        }
    }
}

#[tokio::test]
async fn weekly_limit_blocks_the_next_request_after_an_inflight_update() {
    use provider_openai::transport::CodexRateLimitObservation;

    for change_limits in [false, true] {
        let store = Arc::new(MemoryAccountStore::default());
        let id = "acct_provider_contract";
        create_account(&store, id).await;
        let configure = || {
            store.set_quota_limits(
                id,
                serde_json::from_value(json!({
                    "codex:18000s": 95,
                    "codex:604800s": 98
                }))
                .unwrap(),
            );
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (release, released) = oneshot::channel::<()>();
        let reset_at = Utc::now().timestamp() + 604_800;
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0_u8; 4096];
            let _ = socket.read(&mut buffer).await.unwrap();
            let created = json!({
                "type": "response.created",
                "response": {"id": "resp_weekly_limit", "model": "gpt-5.4"}
            });
            let completed = json!({
                "type": "response.completed",
                "response": {"id": "resp_weekly_limit", "status": "completed", "output": []}
            });
            let head = format!(
                "HTTP/1.1 200 OK\r\n\
                 content-type: text/event-stream\r\n\
                 x-codex-primary-used-percent: 98\r\n\
                 x-codex-primary-window-minutes: 10080\r\n\
                 x-codex-primary-reset-at: {reset_at}\r\n\
                 transfer-encoding: chunked\r\n\r\n"
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            let first = format!("event: response.created\ndata: {created}\n\n");
            let first_chunk = format!("{:x}\r\n{first}\r\n", first.len());
            socket.write_all(first_chunk.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            let _ = released.await;
            let last = format!("event: response.completed\ndata: {completed}\n\n");
            let last_chunk = format!("{:x}\r\n{last}\r\n0\r\n\r\n", last.len());
            socket.write_all(last_chunk.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
        });
        let leases = Arc::new(TestLeaseCoordinator::default());
        let (provider, quota) = provider_and_quota_with_affinity_and_base_url_and_leases(
            &store,
            Arc::new(MemorySessionAffinity::default()),
            format!("http://{address}"),
            leases.clone(),
            0,
        );
        let initial = [CodexRateLimitObservation {
            observed_at: SystemTime::now(),
            rate_limits: gateway_protocol::openai::events::parse_rate_limit_headers(&[
                ("x-codex-primary-used-percent".to_owned(), "94".to_owned()),
                (
                    "x-codex-primary-window-minutes".to_owned(),
                    "300".to_owned(),
                ),
                ("x-codex-secondary-used-percent".to_owned(), "97".to_owned()),
                (
                    "x-codex-secondary-window-minutes".to_owned(),
                    "10080".to_owned(),
                ),
            ])
            .unwrap(),
        }];
        assert!(
            quota
                .synchronize_passive_observations(&store.account(id).unwrap(), &initial)
                .await
                .unwrap()
        );
        if !change_limits {
            configure();
        }
        let execute = |request_id| {
            provider.clone().execute(
                planned_request("openai", http_generate_operation()),
                context(request_id, CancellationToken::new()),
            )
        };
        let mut stream = execute("req_weekly_limit").await.unwrap();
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
            panic!("stream ended before quota update");
        })
        .await
        .unwrap();
        if change_limits {
            configure();
        } else {
            let named = [CodexRateLimitObservation {
                observed_at: SystemTime::now(),
                rate_limits: gateway_protocol::openai::events::parse_rate_limit_headers(&[
                    (
                        "x-codex-bengalfox-primary-used-percent".to_owned(),
                        "13".to_owned(),
                    ),
                    (
                        "x-codex-bengalfox-primary-window-minutes".to_owned(),
                        "300".to_owned(),
                    ),
                ])
                .unwrap(),
            }];
            assert!(
                quota
                    .synchronize_passive_observations(&store.account(id).unwrap(), &named)
                    .await
                    .unwrap()
            );
        }
        release.send(()).unwrap();
        while let Some(event) = stream.next().await {
            event.unwrap();
        }
        server.await.unwrap();
        drop(stream);
        assert!(
            store.account(id).unwrap().quota_paused(),
            "change_limits={change_limits}"
        );
        let Err(error) = execute("req_after_weekly_limit").await else {
            panic!("paused account admitted a new request")
        };
        assert_eq!(error.kind(), ProviderErrorKind::NoEligibleAccount);
        assert_eq!(error.send_state(), UpstreamSendState::NotSent);
        assert_eq!(leases.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn exhausted_paused_pool_reports_the_earliest_complete_reset_in_scope() {
    let store = Arc::new(MemoryAccountStore::default());
    let server = MockServer::start().await;
    let (provider, quota) = provider_and_quota_with_affinity_and_base_url_and_leases(
        &store,
        Arc::new(MemorySessionAffinity::default()),
        server.uri(),
        Arc::new(TestLeaseCoordinator::default()),
        0,
    );
    let now = Utc::now().timestamp();
    let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds as u64);
    for (id, short_offset, short_used, weekly_used, weekly_reset) in [
        ("acct_provider_contract", 60, 100, 100, Some(now + 7200)),
        ("acct_scope_new", 3600, 100, 40, Some(now + 7200)),
        ("acct_outside_scope", 30, 100, 40, Some(now + 7200)),
        // 达到本地上限且上游整号拒绝，两个窗口均未用完
        ("acct_scope_old", 120, 95, 40, Some(now + 7200)),
        // 两个窗口均已耗尽，其中一个缺少重置时间
        ("acct_scope_same", 180, 100, 100, None),
    ] {
        create_account(&store, id).await;
        store.set_quota_limits(
            id,
            serde_json::from_value(json!({"codex:18000s": 95})).unwrap(),
        );
        let account = store.account(id).unwrap();
        let short = now + short_offset;
        let mut weekly = json!({"used_percent": weekly_used, "limit_window_seconds": 604800});
        if let Some(reset) = weekly_reset {
            weekly["reset_at"] = json!(reset);
        }
        let _usage = Mock::given(method("GET"))
            .and(path("/api/codex/usage"))
            .and(header("authorization", format!("Bearer at-{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "rate_limit": {
                    "allowed": false,
                    "primary_window": {
                        "used_percent": short_used,
                        "limit_window_seconds": 18000,
                        "reset_at": short
                    },
                    "secondary_window": weekly
                }
            })))
            .mount_as_scoped(&server)
            .await;
        quota.refresh_account(account.id()).await.unwrap();
        let refreshed = store.account(id).unwrap();
        assert!(refreshed.quota_paused());
        assert!(refreshed.quota().is_exhausted());
        assert_eq!(refreshed.quota().reset_at(), Some(at(short)));
    }
    // 同时验证热缓存和重新从持久化额度恢复的投影
    for provider in [provider, provider_with_base_url(&store, server.uri())] {
        for operation in [http_generate_operation(), generate_operation()] {
            let Err(error) = Arc::clone(&provider)
                .execute(
                    planned_request("openai", operation),
                    context("req_exhausted_pool_reset", CancellationToken::new()),
                )
                .await
            else {
                panic!("exhausted pool must fail before opening an upstream stream");
            };
            assert_eq!(error.kind(), ProviderErrorKind::QuotaExhausted);
            assert_eq!(error.send_state(), UpstreamSendState::NotSent);
            assert_eq!(error.retry_after(), None);
            let gateway = gateway_core::error::GatewayError::from_provider(&error);
            assert_eq!(gateway.quota_reset_at(), Some(at(now + 3600)));
        }
    }
}
