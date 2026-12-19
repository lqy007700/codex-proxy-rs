//! 验证 New API Token 自动切换后的故障临时绕行、计数和交付边界

use super::*;
use gateway_core::engine::EngineError;
use gateway_core::engine::execution::StartedExecution;
use gateway_core::policy::NewApiTokenAffinityConfig;
use gateway_core::provider_ports::{
    ProviderAffinityScope, ProviderCooldown, ProviderSessionAffinityKey,
    ProviderSessionAffinityPort, ProviderTokenRequestState,
};
use std::sync::atomic::{AtomicBool, Ordering};

const TARGET: &str = "acct_affinity_switch_a";
const OTHER: &str = "acct_affinity_switch_b";

struct FailureFallbackFixture {
    accounts: Arc<MemoryAccountStore>,
    affinity: Arc<MemorySessionAffinity>,
    cooldowns: Arc<MemoryCooldownPort>,
    provider: Arc<CodexProvider>,
    rule: NewApiTokenAffinityConfig,
}

impl FailureFallbackFixture {
    async fn new(base_url: String, allow_failure_fallback: bool) -> Self {
        let accounts = Arc::new(MemoryAccountStore::default());
        create_account(&accounts, OTHER).await;
        let affinity = Arc::new(MemorySessionAffinity::default());
        let cooldowns = Arc::new(MemoryCooldownPort::new());
        let (provider, _, _, _) = provider_and_quota_with_runtime_ports(
            &accounts,
            affinity.clone(),
            base_url,
            Arc::new(TestLeaseCoordinator::default()),
            u32::try_from(DEFAULT_STREAM_MAX_RETRIES).unwrap(),
            cooldowns.clone(),
            crate::support::runtime_policy(),
        );
        let mut rule = NewApiTokenAffinityConfig {
            enabled: true,
            request_limit: 1,
            initial_account: Some(OTHER.into()),
            target_account: Some(TARGET.into()),
            ..Default::default()
        };
        if allow_failure_fallback {
            rule.allow_failure_fallback = true;
        }
        Self {
            accounts,
            affinity,
            cooldowns,
            provider,
            rule,
        }
    }

    async fn start(
        &self,
        operation: Operation,
        scope: Arc<FrozenAccountScope>,
    ) -> StartedExecution {
        super::trusted_execution::start_with_snapshot(
            self.provider.clone(),
            operation,
            SettingsValues::new(3, "smart", Default::default(), None, None)
                .with_request_location(global_request_location(), true)
                .with_recovery_attempts(1)
                .with_recovery_rotation_attempts(2),
            scope,
            "key_shared",
            |snapshot| snapshot.with_newapi_token_affinity(self.rule.clone(), BTreeMap::new()),
        )
        .await
    }

    async fn complete(mut execution: StartedExecution) -> ModelRequestId {
        let events = execution.session.collect_uncommitted().await.unwrap();
        assert!(events.iter().any(|event| {
            event.wire_event().and_then(|event| event.event_type()) == Some("response.completed")
        }));
        execution
            .session
            .commit_downstream(Some(200))
            .await
            .unwrap();
        assert!(execution.session.is_finalized());
        execution.request_id
    }

    async fn target_ready(&self, operation: fn() -> Operation) {
        let execution = self.start(operation(), contract_account_scope()).await;
        let first = Self::complete(execution).await;
        let state = self.assert_binding(&first, OTHER, 1, false).await;
        create_account(&self.accounts, TARGET).await;
        self.accounts
            .set_scheduling(TARGET, None, AccountWeight::new(100).unwrap());
        self.accounts
            .set_scheduling(OTHER, None, AccountWeight::new(1).unwrap());
        let execution = self.start(operation(), contract_account_scope()).await;
        let switched = Self::complete(execution).await;
        let switched_state = self.assert_binding(&switched, TARGET, 2, true).await;
        assert_eq!(switched_state.round, state.round);
    }

    async fn assert_binding(
        &self,
        request: &ModelRequestId,
        account: &str,
        count: u32,
        switched: bool,
    ) -> ProviderTokenRequestState {
        let ((provider, key), binding) = self
            .affinity
            .binding_for_scope(ProviderAffinityScope::Token);
        assert_eq!(binding.account_id().as_str(), account);
        let state = self
            .affinity
            .load_token_request_state(
                &ProviderKind::new(provider).unwrap(),
                &ProviderSessionAffinityKey::try_new(key).unwrap(),
                request.as_str(),
            )
            .await
            .unwrap();
        assert_eq!(state.count, Some(count));
        assert_eq!(state.latched, switched);
        assert_eq!(state.switched, Some(switched));
        assert!(state.round.is_some());
        assert_eq!(state.request_round, state.round);
        state
    }
}

fn server_busy() -> Value {
    json!({
        "type": "response.failed",
        "response": {"status":"failed", "error": {
            "type": "service_unavailable_error", "code": "server_busy",
            "message": "Our servers are currently busy. Please try again in a moment.",
            "param": null
        }}
    })
}

fn keepalive() -> Value {
    json!({"type":"keepalive","sequence_number":2})
}

async fn sse_upstream(
    busy: Arc<AtomicBool>,
    after_output: bool,
    busy_on_other: bool,
) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(move |request: &wiremock::Request| {
            let target = format!("Bearer at-{TARGET}");
            let is_target = request.headers["authorization"].to_str().unwrap() == target;
            let body = if busy.load(Ordering::SeqCst) && (is_target || busy_on_other) {
                let output = if after_output {
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\",\"output_index\":0,\"content_index\":0}\n\n"
                } else {
                    ""
                };
                format!("data: {}\n\n{output}data: {}\n\n", keepalive(), server_busy())
            } else {
                CAPTURE_COMPLETED_SSE.into()
            };
            ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
        })
        .mount(&server)
        .await;
    server
}

async fn sse_accounts(server: &MockServer) -> Vec<String> {
    let requests = server.received_requests().await.unwrap();
    requests
        .iter()
        .map(|request| {
            request.headers["authorization"]
                .to_str()
                .unwrap()
                .strip_prefix("Bearer at-")
                .unwrap()
                .to_owned()
        })
        .collect()
}

async fn assert_server_busy(execution: &mut StartedExecution) {
    let error = execution.session.collect_uncommitted().await.unwrap_err();
    let EngineError::Provider(error) = error else {
        panic!("expected upstream failure, got {error:?}");
    };
    assert_eq!(error.upstream_code().unwrap().as_str(), "server_busy");
}

#[tokio::test]
async fn newapi_failure_fallback_after_sse_keepalive_counts_once_and_returns_to_target() {
    let busy = Arc::new(AtomicBool::new(false));
    let server = sse_upstream(busy.clone(), false, false).await;
    let fixture = FailureFallbackFixture::new(server.uri(), true).await;
    fixture.target_ready(http_generate_operation).await;
    busy.store(true, Ordering::SeqCst);
    let execution = fixture
        .start(http_generate_operation(), contract_account_scope())
        .await;
    // 下游响应头可因保活已写出，业务输出仍可安全重试
    execution.session.response_commit().record(Some(200));
    let request = FailureFallbackFixture::complete(execution).await;
    let fallback = fixture.assert_binding(&request, TARGET, 3, true).await;
    assert_rotated(&sse_accounts(&server).await);

    busy.store(false, Ordering::SeqCst);
    let execution = fixture
        .start(http_generate_operation(), contract_account_scope())
        .await;
    let next = FailureFallbackFixture::complete(execution).await;
    let recovered = fixture.assert_binding(&next, TARGET, 4, true).await;
    assert_eq!(recovered.round, fallback.round);
    let accounts = sse_accounts(&server).await;
    let (last, failed_turn) = accounts.split_last().unwrap();
    assert_eq!(last, TARGET);
    assert_rotated(failed_turn);
}

#[tokio::test]
async fn newapi_failure_fallback_skips_cooled_target_and_reuses_it_after_cooldown() {
    let server = sse_upstream(Arc::new(AtomicBool::new(false)), false, false).await;
    let fixture = FailureFallbackFixture::new(server.uri(), true).await;
    fixture.target_ready(http_generate_operation).await;
    let target = fixture.accounts.account(TARGET).unwrap();
    fixture.cooldowns.cooldowns.lock().unwrap().insert(
        target.id().clone(),
        ProviderCooldown::new_with_kind(
            target.id().clone(),
            target.revision(),
            SystemTime::now() + Duration::from_secs(60),
            gateway_core::provider_ports::ProviderCooldownKind::ErrorProtection,
        ),
    );
    let execution = fixture
        .start(http_generate_operation(), contract_account_scope())
        .await;
    let request = FailureFallbackFixture::complete(execution).await;
    let fallback = fixture.assert_binding(&request, TARGET, 3, true).await;
    assert_eq!(sse_accounts(&server).await, [OTHER, TARGET, OTHER]);

    fixture.cooldowns.cooldowns.lock().unwrap().insert(
        target.id().clone(),
        ProviderCooldown::new_with_kind(
            target.id().clone(),
            target.revision(),
            SystemTime::now() - Duration::from_secs(10),
            gateway_core::provider_ports::ProviderCooldownKind::ErrorProtectionProbe,
        ),
    );
    let execution = fixture
        .start(http_generate_operation(), contract_account_scope())
        .await;
    let probe = FailureFallbackFixture::complete(execution).await;
    fixture.assert_binding(&probe, TARGET, 4, true).await;
    assert_eq!(sse_accounts(&server).await, [OTHER, TARGET, OTHER, OTHER]);
    fixture
        .cooldowns
        .cooldowns
        .lock()
        .unwrap()
        .remove(target.id());
    let execution = fixture
        .start(http_generate_operation(), contract_account_scope())
        .await;
    let next = FailureFallbackFixture::complete(execution).await;
    let recovered = fixture.assert_binding(&next, TARGET, 5, true).await;
    assert_eq!(recovered.round, fallback.round);
    assert_eq!(
        sse_accounts(&server).await,
        [OTHER, TARGET, OTHER, OTHER, TARGET]
    );
}

fn assert_rotated(accounts: &[String]) {
    assert_eq!(accounts, [OTHER, TARGET, TARGET, OTHER]);
}

#[tokio::test]
async fn newapi_failure_fallback_does_not_retry_a_failed_target_again_in_the_same_request() {
    let busy = Arc::new(AtomicBool::new(false));
    let server = sse_upstream(busy.clone(), false, true).await;
    let fixture = FailureFallbackFixture::new(server.uri(), true).await;
    fixture.target_ready(http_generate_operation).await;
    busy.store(true, Ordering::SeqCst);
    let mut execution = fixture
        .start(http_generate_operation(), contract_account_scope())
        .await;
    assert_server_busy(&mut execution).await;
    fixture
        .assert_binding(&execution.request_id, TARGET, 3, true)
        .await;
    assert_rotated(&sse_accounts(&server).await);
}

#[tokio::test]
async fn newapi_failure_fallback_respects_rule_default_and_frozen_scope() {
    for allow_failure_fallback in [false, true] {
        let busy = Arc::new(AtomicBool::new(false));
        let server = sse_upstream(busy.clone(), false, false).await;
        let fixture = FailureFallbackFixture::new(server.uri(), allow_failure_fallback).await;
        fixture.target_ready(http_generate_operation).await;
        let mut scope = contract_account_scope();
        if allow_failure_fallback {
            // 即使另一个健康账号存在，也不能越过当前请求冻结的账号范围
            scope = Arc::new(
                scope
                    .as_ref()
                    .clone()
                    .excluding_account(ProviderAccountId::new(OTHER).unwrap()),
            );
        }
        busy.store(true, Ordering::SeqCst);
        let mut execution = fixture.start(http_generate_operation(), scope).await;
        assert_server_busy(&mut execution).await;
        fixture
            .assert_binding(&execution.request_id, TARGET, 3, true)
            .await;
        let accounts = sse_accounts(&server).await;
        assert_eq!(accounts[..2], [OTHER, TARGET]);
        assert!(accounts.len() >= 3);
        assert!(accounts[2..].iter().all(|account| account == TARGET));
    }
}

#[tokio::test]
async fn newapi_failure_fallback_stops_after_client_output() {
    let busy = Arc::new(AtomicBool::new(false));
    let server = sse_upstream(busy.clone(), true, false).await;
    let fixture = FailureFallbackFixture::new(server.uri(), true).await;
    fixture.target_ready(http_generate_operation).await;
    busy.store(true, Ordering::SeqCst);
    let mut execution = fixture
        .start(http_generate_operation(), contract_account_scope())
        .await;
    let mut saw_output = false;
    let mut committed = false;
    let error = loop {
        match execution.session.next_event().await {
            Ok(Some(batch)) => {
                saw_output |= batch.into_provider_events().iter().any(|event| {
                    event.wire_event().and_then(|event| event.event_type())
                        == Some("response.output_text.delta")
                });
                if !committed {
                    execution
                        .session
                        .commit_downstream(Some(200))
                        .await
                        .unwrap();
                    committed = true;
                }
            }
            Ok(None) => panic!("expected failure after partial output"),
            Err(error) => break error,
        }
    };
    assert!(saw_output);
    assert!(matches!(error, EngineError::Provider(_)));
    fixture
        .assert_binding(&execution.request_id, TARGET, 3, true)
        .await;
    assert_eq!(sse_accounts(&server).await, [OTHER, TARGET, TARGET]);
}

#[tokio::test]
async fn newapi_failure_fallback_after_websocket_keepalive_counts_once_and_returns_to_target() {
    use crate::transport::accept_codex_test_websocket_with;
    use tokio::task::JoinSet;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let busy = Arc::new(AtomicBool::new(false));
    let accounts = Arc::new(Mutex::new(Vec::<String>::new()));
    let upstream = tokio::spawn({
        let busy = busy.clone();
        let accounts = accounts.clone();
        async move {
            let mut connections = JoinSet::new();
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let (busy, accounts) = (busy.clone(), accounts.clone());
                connections.spawn(async move {
                    let mut account = String::new();
                    let mut socket =
                        accept_codex_test_websocket_with(socket, |request, response| {
                            account = request.headers()["authorization"]
                                .to_str()
                                .unwrap()
                                .strip_prefix("Bearer at-")
                                .unwrap()
                                .to_owned();
                            response.headers_mut().insert(
                                "sec-websocket-extensions",
                                "permessage-deflate".parse().unwrap(),
                            );
                        })
                        .await;
                    while let Some(Ok(message)) = socket.next().await {
                        match message {
                            Message::Text(_) => {}
                            Message::Close(_) => break,
                            _ => continue,
                        }
                        accounts.lock().unwrap().push(account.clone());
                        if account == TARGET && busy.load(Ordering::SeqCst) {
                            for event in [keepalive(), server_busy()] {
                                socket
                                    .send(Message::Text(event.to_string().into()))
                                    .await
                                    .unwrap();
                            }
                        } else {
                            let completed = CAPTURE_COMPLETED_SSE
                                .lines()
                                .find_map(|line| line.strip_prefix("data: "))
                                .unwrap();
                            socket.send(Message::Text(completed.into())).await.unwrap();
                        }
                    }
                });
            }
        }
    });
    let fixture = FailureFallbackFixture::new(base_url, true).await;
    fixture.target_ready(generate_operation).await;
    busy.store(true, Ordering::SeqCst);
    let execution = fixture
        .start(generate_operation(), contract_account_scope())
        .await;
    execution.session.response_commit().record(Some(200));
    let request = FailureFallbackFixture::complete(execution).await;
    let fallback = fixture.assert_binding(&request, TARGET, 3, true).await;
    assert_rotated(&accounts.lock().unwrap());

    busy.store(false, Ordering::SeqCst);
    let execution = fixture
        .start(generate_operation(), contract_account_scope())
        .await;
    let next = FailureFallbackFixture::complete(execution).await;
    let recovered = fixture.assert_binding(&next, TARGET, 4, true).await;
    assert_eq!(recovered.round, fallback.round);
    let accounts = accounts.lock().unwrap();
    let (last, failed_turn) = accounts.split_last().unwrap();
    assert_eq!(last, TARGET);
    assert_rotated(failed_turn);
    upstream.abort();
}
