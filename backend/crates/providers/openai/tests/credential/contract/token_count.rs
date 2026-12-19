//! 可信 Token 请求计数、固定切换目标与原生续接安全

use super::*;
use gateway_core::policy::{CallerIdentity, NewApiTokenAffinityRule};
use gateway_core::provider_ports::{
    ProviderAffinityScope, ProviderSessionAffinityPort, SessionBindingDirective,
};

fn counted_attempt(id: &str, attempt: u32, owner: Option<&str>, limit: u32) -> AttemptContext {
    configured_attempt(id, attempt, owner, limit, None, Some("acct_second"))
}

fn configured_attempt(
    id: &str,
    attempt: u32,
    owner: Option<&str>,
    limit: u32,
    initial: Option<&str>,
    target: Option<&str>,
) -> AttemptContext {
    let key = ClientApiKeyId::new("key_codex_contract").unwrap();
    let caller = CallerIdentity::NewApi {
        source_id: "source".into(),
        user_id: "user".into(),
        token_id: "token".into(),
    };
    let continuation = owner.map(|owner| {
        ContinuationBinding::Pinned(NativeContinuationPin::new(
            PreviousResponseId::new("client-response"),
            PreviousResponseId::new("upstream-response"),
            key.clone(),
            ProviderKind::new("openai").unwrap(),
            ProviderAccountId::new(owner).unwrap(),
        ))
    });
    AttemptContext::new(
        RequestAttemptContext::new(ModelRequestId::new(format!("req_{id}")).unwrap(), key)
            .with_caller_identity(caller)
            .with_newapi_token_affinity_rule(target.map(|target| NewApiTokenAffinityRule {
                request_limit: NonZeroU32::new(limit).unwrap(),
                initial_account: initial.map(|id| ProviderAccountId::new(id).unwrap()),
                target_account: ProviderAccountId::new(target).unwrap(),
                allow_failure_fallback: false,
            })),
        NonZeroU32::new(attempt).unwrap(),
        SystemTime::now() + Duration::from_secs(5),
        account_policy().with_openai_account_affinity(AccountAffinity::Preferred),
        AccountAttemptContext::new(BTreeSet::new(), None, None)
            .with_account_scope(contract_account_scope()),
        continuation,
        CancellationToken::new(),
    )
}

async fn select_for(
    selector: &CodexCredentialSelector,
    attempt: &AttemptContext,
    key: &ProviderSessionAffinityKey,
) -> Result<provider_openai::credential::CodexCredentialLease, CredentialSelectionError> {
    let url = Url::parse(OFFICIAL_CODEX_BASE_URL).unwrap();
    selector
        .select(&SelectCodexCredential {
            upstream_model: "gpt-5.4",
            request_url: &url,
            attempt,
            session_affinity_key: Some(key),
        })
        .await
}

fn queue_replay_attempt(id: &str, owner: &str, limit: u32) -> AttemptContext {
    let key = ClientApiKeyId::new("key_codex_contract").unwrap();
    let owner = ProviderAccountId::new(owner).unwrap();
    let pin = NativeContinuationPin::new(
        PreviousResponseId::new("client-response"),
        PreviousResponseId::new("upstream-response"),
        key.clone(),
        ProviderKind::new("openai").unwrap(),
        owner.clone(),
    );
    AttemptContext::new(
        RequestAttemptContext::new(ModelRequestId::new(format!("req_{id}")).unwrap(), key)
            .with_caller_identity(CallerIdentity::NewApi {
                source_id: "source".into(),
                user_id: "user".into(),
                token_id: "token".into(),
            })
            .with_newapi_token_affinity_rule(Some(NewApiTokenAffinityRule {
                request_limit: NonZeroU32::new(limit).unwrap(),
                initial_account: None,
                target_account: ProviderAccountId::new("acct_second").unwrap(),
                allow_failure_fallback: false,
            })),
        NonZeroU32::new(2).unwrap(),
        SystemTime::now() + Duration::from_secs(5),
        account_policy().with_openai_account_affinity(AccountAffinity::Preferred),
        AccountAttemptContext::new(BTreeSet::from([owner]), None, None)
            .with_account_scope(contract_account_scope()),
        Some(ContinuationBinding::Pinned(pin)),
        CancellationToken::new(),
    )
    .with_continuation_attempt(
        gateway_core::engine::ContinuationAttempt::RotateForClientReplay(
            gateway_core::engine::ClientReplayTrigger::AccountQueueTimeout,
        ),
    )
}

#[tokio::test]
async fn queue_replay_probe_does_not_count_or_change_bindings_and_respects_directives() {
    for manual in [false, true] {
        let store = Arc::new(MemoryAccountStore::default());
        for id in ["acct_first", "acct_second"] {
            create_account(&store, id, "token");
        }
        store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
        let affinity = Arc::new(MemorySessionAffinity::default());
        let leases = Arc::new(TestLeaseCoordinator::default());
        let selector = selector_with_affinity(&store, leases.clone(), affinity.clone());
        let session = ProviderSessionAffinityKey::try_new("queue-probe-session").unwrap();
        let first = select_for(
            &selector,
            &counted_attempt("probe-seed", 1, None, 3),
            &session,
        )
        .await
        .unwrap();
        assert_eq!(first.account_id().as_str(), "acct_first");
        drop(first);
        let (token, _) = affinity.binding_for_scope(ProviderAffinityScope::Token);
        if manual {
            affinity.set_directive(
                &token,
                SessionBindingDirective::Target {
                    account_id: "acct_second".into(),
                },
            );
        }
        let token_key = ProviderSessionAffinityKey::try_new(token.1).unwrap();
        let provider = ProviderKind::new("openai").unwrap();
        let before = affinity
            .load_token_request_state(&provider, &token_key, "req_probe")
            .await
            .unwrap();
        let bindings = affinity.bindings_snapshot();
        let renewals = affinity.renewal_ttls();
        let cursor = leases.scheduling_cursor();
        let attempt = queue_replay_attempt("probe", "acct_first", 3);
        if manual {
            attempt.record_newapi_token_affinity_round(true, before.round.clone().unwrap());
            attempt.deactivate_newapi_token_affinity_target();
        }
        let error = select_for(&selector, &attempt, &session).await.unwrap_err();
        if manual {
            assert!(matches!(error, CredentialSelectionError::SessionBound(_)));
        } else {
            assert!(matches!(
                error,
                CredentialSelectionError::ClientReplayAvailable
            ));
        }
        assert_eq!(
            affinity
                .load_token_request_state(&provider, &token_key, "req_probe")
                .await
                .unwrap(),
            before
        );
        assert_eq!(affinity.bindings_snapshot(), bindings);
        assert_eq!(affinity.renewal_ttls(), renewals);
        assert_eq!(leases.scheduling_cursor(), cursor);
        if !manual {
            let requests = leases.requests.lock().unwrap();
            let probe = requests.last().unwrap();
            assert!(!probe.records_start());
            assert!(probe.metadata().is_none());
        }
        assert_eq!(
            attempt.newapi_token_affinity_admission(),
            manual.then_some(true)
        );
        assert!(!attempt.newapi_token_affinity_target_active());
    }
}

#[tokio::test]
async fn queue_replay_probe_does_not_claim_an_absent_token_or_session() {
    let store = Arc::new(MemoryAccountStore::default());
    for id in ["acct_first", "acct_second"] {
        create_account(&store, id, "token");
    }
    let affinity = Arc::new(MemorySessionAffinity::default());
    let selector = selector_with_affinity(
        &store,
        Arc::new(TestLeaseCoordinator::default()),
        affinity.clone(),
    );
    let session = ProviderSessionAffinityKey::try_new("queue-unbound-session").unwrap();
    let attempt = queue_replay_attempt("unbound-probe", "acct_first", 3);
    let error = select_for(&selector, &attempt, &session).await.unwrap_err();
    assert!(matches!(
        error,
        CredentialSelectionError::ClientReplayAvailable
    ));
    assert_eq!(affinity.binding_count(), 0);
    assert!(affinity.renewal_ttls().is_empty());
    assert_eq!(attempt.newapi_token_affinity_admission(), None);
}

#[tokio::test]
async fn queue_replay_probe_respects_the_fixed_token_target() {
    let store = Arc::new(MemoryAccountStore::default());
    for id in ["acct_first", "acct_second"] {
        create_account(&store, id, "token");
    }
    store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
    let affinity = Arc::new(MemorySessionAffinity::default());
    let selector =
        selector_with_affinity(&store, Arc::new(TestLeaseCoordinator::default()), affinity);
    let session = ProviderSessionAffinityKey::try_new("queue-fixed-session").unwrap();
    drop(
        select_for(
            &selector,
            &counted_attempt("fixed-seed", 1, None, 1),
            &session,
        )
        .await
        .unwrap(),
    );
    let error = select_for(
        &selector,
        &queue_replay_attempt("fixed-probe", "acct_first", 1),
        &session,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, CredentialSelectionError::SessionBound(_)));
}

#[tokio::test]
async fn fixed_token_target_queue_timeout_remains_session_bound() {
    let store = Arc::new(MemoryAccountStore::default());
    for id in ["acct_first", "acct_second"] {
        create_account(&store, id, "token");
    }
    store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
    let affinity = Arc::new(MemorySessionAffinity::default());
    let leases = Arc::new(TestLeaseCoordinator::default());
    let selector = selector_with_affinity(&store, leases.clone(), affinity);
    let session = ProviderSessionAffinityKey::try_new("fixed-queue-session").unwrap();
    drop(
        select_for(
            &selector,
            &counted_attempt("fixed-first", 1, None, 1),
            &session,
        )
        .await
        .unwrap(),
    );
    let switched = select_for(
        &selector,
        &counted_attempt("fixed-switch", 1, None, 1),
        &session,
    )
    .await
    .unwrap();
    assert_eq!(switched.account_id().as_str(), "acct_second");
    drop(switched);
    leases
        .busy_accounts
        .lock()
        .unwrap()
        .insert(ProviderAccountId::new("acct_second").unwrap());
    let key = ClientApiKeyId::new("key_codex_contract").unwrap();
    let owner = ProviderAccountId::new("acct_second").unwrap();
    let pin = NativeContinuationPin::new(
        PreviousResponseId::new("client-response"),
        PreviousResponseId::new("upstream-response"),
        key.clone(),
        ProviderKind::new("openai").unwrap(),
        owner,
    );
    let attempt = AttemptContext::new(
        RequestAttemptContext::new(ModelRequestId::new("req_fixed_busy").unwrap(), key)
            .with_caller_identity(CallerIdentity::NewApi {
                source_id: "source".into(),
                user_id: "user".into(),
                token_id: "token".into(),
            })
            .with_newapi_token_affinity_rule(Some(NewApiTokenAffinityRule {
                request_limit: NonZeroU32::MIN,
                initial_account: None,
                target_account: ProviderAccountId::new("acct_second").unwrap(),
                allow_failure_fallback: false,
            })),
        NonZeroU32::MIN,
        SystemTime::now() + Duration::from_secs(5),
        account_policy()
            .with_openai_account_affinity(AccountAffinity::Preferred)
            .with_queue(gateway_core::concurrency::ConcurrencyQueuePolicy {
                max_waiting: 3,
                timeout: Duration::from_millis(30),
            }),
        AccountAttemptContext::new(BTreeSet::new(), None, None)
            .with_account_scope(contract_account_scope()),
        Some(ContinuationBinding::Pinned(pin)),
        CancellationToken::new(),
    )
    .with_continuation_attempt(gateway_core::engine::ContinuationAttempt::Native);
    let error = select_for(&selector, &attempt, &session).await.unwrap_err();
    assert!(
        matches!(error, CredentialSelectionError::SessionBound(inner)
        if matches!(*inner, CredentialSelectionError::QueueRejected(gateway_core::concurrency::QueueRejection::Timeout)))
    );
}

#[tokio::test]
async fn repeated_attempt_does_not_count_again_and_old_native_owner_must_replay() {
    let store = Arc::new(MemoryAccountStore::default());
    for id in ["acct_first", "acct_second", "acct_other"] {
        create_account(&store, id, "token");
    }
    store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
    let affinity = Arc::new(MemorySessionAffinity::default());
    let selector =
        selector_with_affinity(&store, Arc::new(TestLeaseCoordinator::default()), affinity);
    let session = ProviderSessionAffinityKey::try_new("counted-session").unwrap();
    for (id, index) in [("request-one", 1), ("request-one", 2), ("request-two", 1)] {
        let lease = select_for(&selector, &counted_attempt(id, index, None, 2), &session)
            .await
            .unwrap();
        assert_eq!(lease.account_id().as_str(), "acct_first");
    }
    let error = select_for(
        &selector,
        &counted_attempt("request-three", 1, Some("acct_first"), 2),
        &session,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error,
        CredentialSelectionError::ContinuationOwnerChanged
    ));
    for id in ["request-three-replay", "request-four"] {
        let lease = select_for(&selector, &counted_attempt(id, 1, None, 2), &session)
            .await
            .unwrap();
        assert_eq!(lease.account_id().as_str(), "acct_second");
    }
    let lease = select_for(
        &selector,
        &counted_attempt("higher-limit", 1, None, 100),
        &session,
    )
    .await
    .unwrap();
    assert_eq!(lease.account_id().as_str(), "acct_second");
}

#[tokio::test]
async fn concurrent_requests_cross_threshold_once() {
    let store = Arc::new(MemoryAccountStore::default());
    for id in ["acct_first", "acct_second", "acct_other"] {
        create_account(&store, id, "token");
    }
    store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
    let affinity = Arc::new(MemorySessionAffinity::default());
    let selector =
        selector_with_affinity(&store, Arc::new(TestLeaseCoordinator::default()), affinity);
    let session = ProviderSessionAffinityKey::try_new("concurrent-counted-session").unwrap();
    let first = counted_attempt("concurrent-first", 1, None, 1);
    let second = counted_attempt("concurrent-second", 1, None, 1);
    let (first, second) = tokio::join!(
        select_for(&selector, &first, &session),
        select_for(&selector, &second, &session)
    );
    let mut selected = [
        first.unwrap().account_id().as_str().to_owned(),
        second.unwrap().account_id().as_str().to_owned(),
    ];
    selected.sort();
    assert_eq!(selected, ["acct_first", "acct_second"]);
}

#[tokio::test]
async fn fixed_target_unavailable_never_uses_another_account() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_first", "token");
    create_account(&store, "acct_other", "token");
    store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
    let affinity = Arc::new(MemorySessionAffinity::default());
    let selector =
        selector_with_affinity(&store, Arc::new(TestLeaseCoordinator::default()), affinity);
    let session = ProviderSessionAffinityKey::try_new("fixed-target-session").unwrap();
    let first = select_for(
        &selector,
        &counted_attempt("missing-first", 1, None, 1),
        &session,
    )
    .await
    .unwrap();
    assert_eq!(first.account_id().as_str(), "acct_first");
    let error = select_for(
        &selector,
        &counted_attempt("missing-second", 1, None, 1),
        &session,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error,
        CredentialSelectionError::SessionBound(inner)
            if matches!(*inner, CredentialSelectionError::NoEligibleCredential)
    ));
    create_account(&store, "acct_second", "token");
    let next = select_for(
        &selector,
        &counted_attempt("missing-third", 1, None, 1),
        &session,
    )
    .await
    .unwrap();
    assert_eq!(next.account_id().as_str(), "acct_second");
}

#[tokio::test]
async fn disabled_fixed_target_falls_back_and_recovers() {
    for disable_after_switch in [false, true] {
        let store = Arc::new(MemoryAccountStore::default());
        for id in ["acct_first", "acct_second"] {
            create_account(&store, id, "token");
        }
        store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
        let affinity = Arc::new(MemorySessionAffinity::default());
        let selector = selector_with_affinity(
            &store,
            Arc::new(TestLeaseCoordinator::default()),
            affinity.clone(),
        );
        let session = ProviderSessionAffinityKey::try_new("disabled-fixed-target").unwrap();
        let first = select_for(
            &selector,
            &counted_attempt("disabled-first", 1, None, 1),
            &session,
        )
        .await
        .unwrap();
        assert_eq!(first.account_id().as_str(), "acct_first");
        drop(first);
        if disable_after_switch {
            let switched = select_for(
                &selector,
                &counted_attempt("disabled-switch", 1, None, 1),
                &session,
            )
            .await
            .unwrap();
            assert_eq!(switched.account_id().as_str(), "acct_second");
            drop(switched);
        }
        let target = ProviderAccountId::new("acct_second").unwrap();
        store.set_enabled(&target, false).await.unwrap();
        for id in ["disabled-next", "disabled-again"] {
            let lease = select_for(&selector, &counted_attempt(id, 1, None, 1), &session)
                .await
                .unwrap();
            assert_eq!(lease.account_id().as_str(), "acct_first");
            let (_, binding) = affinity.binding_for_scope(ProviderAffinityScope::Token);
            assert_eq!(binding.account_id().as_str(), "acct_first");
        }
        store.set_enabled(&target, true).await.unwrap();
        let recovered = select_for(
            &selector,
            &counted_attempt("disabled-recovered", 1, None, 1),
            &session,
        )
        .await
        .unwrap();
        assert_eq!(recovered.account_id().as_str(), "acct_second");
    }
}

#[tokio::test]
async fn separate_sessions_share_the_threshold_and_key_target_wins_over_pending_session() {
    let store = Arc::new(MemoryAccountStore::default());
    for id in ["acct_first", "acct_second", "acct_other"] {
        create_account(&store, id, "token");
    }
    store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
    let affinity = Arc::new(MemorySessionAffinity::default());
    let selector = selector_with_affinity(
        &store,
        Arc::new(TestLeaseCoordinator::default()),
        affinity.clone(),
    );
    let first = ProviderSessionAffinityKey::try_new("window-first").unwrap();
    let second = ProviderSessionAffinityKey::try_new("window-second").unwrap();
    let choose = async |id: &str, session: &ProviderSessionAffinityKey| {
        select_for(&selector, &counted_attempt(id, 1, None, 3), session)
            .await
            .unwrap()
            .account_id()
            .as_str()
            .to_owned()
    };
    assert_eq!(choose("one", &first).await, "acct_first");
    let (session, _) = affinity.binding_for_scope(ProviderAffinityScope::Session);
    affinity.set_directive(
        &session,
        SessionBindingDirective::Target {
            account_id: "acct_other".into(),
        },
    );
    assert_eq!(choose("two", &first).await, "acct_other");
    assert_eq!(choose("three", &second).await, "acct_first");
    affinity.set_directive(
        &session,
        SessionBindingDirective::Target {
            account_id: "acct_first".into(),
        },
    );
    assert_eq!(choose("four", &first).await, "acct_second");
    assert_eq!(choose("five", &second).await, "acct_second");
    let bindings = affinity.bindings_snapshot();
    assert_eq!(bindings.len(), 3);
    assert!(bindings.iter().all(
        |(_, binding)| binding.account_id().as_str() == "acct_second"
            && binding.directive().is_none()
    ));
}

#[tokio::test]
async fn manual_directive_pauses_counting_and_automatic_switch() {
    for defer in [false, true] {
        let store = Arc::new(MemoryAccountStore::default());
        for id in ["acct_first", "acct_second", "acct_other"] {
            create_account(&store, id, "token");
        }
        store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
        let affinity = Arc::new(MemorySessionAffinity::default());
        let selector = selector_with_affinity(
            &store,
            Arc::new(TestLeaseCoordinator::default()),
            affinity.clone(),
        );
        let session = ProviderSessionAffinityKey::try_new("manual-token-session").unwrap();
        let first = select_for(
            &selector,
            &counted_attempt("manual-first", 1, None, 1),
            &session,
        )
        .await
        .unwrap();
        assert_eq!(first.account_id().as_str(), "acct_first");
        let (token, _) = affinity.binding_for_scope(ProviderAffinityScope::Token);
        affinity.set_directive(
            &token,
            SessionBindingDirective::Target {
                account_id: if defer { "acct_missing" } else { "acct_other" }.into(),
            },
        );
        let next = select_for(
            &selector,
            &counted_attempt("manual-second", 1, None, 1),
            &session,
        )
        .await
        .unwrap();
        assert_eq!(
            next.account_id().as_str(),
            if defer { "acct_first" } else { "acct_other" }
        );
        let token_key = ProviderSessionAffinityKey::try_new(token.1).unwrap();
        let state = affinity
            .load_token_request_state(
                &ProviderKind::new("openai").unwrap(),
                &token_key,
                "req_manual-second",
            )
            .await
            .unwrap();
        assert_eq!(state.count, Some(1));
        assert!(state.paused);
        assert_eq!(state.switched, None);
        if !defer {
            let switched = select_for(
                &selector,
                &counted_attempt("manual-third", 1, None, 1),
                &session,
            )
            .await
            .unwrap();
            assert_eq!(switched.account_id().as_str(), "acct_other");
        }
    }
}

#[tokio::test]
async fn retry_after_expiry_does_not_recreate_or_claim_a_binding() {
    let store = Arc::new(MemoryAccountStore::default());
    for id in ["acct_first", "acct_second"] {
        create_account(&store, id, "token");
    }
    store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
    let affinity = Arc::new(MemorySessionAffinity::default());
    let selector = selector_with_affinity(
        &store,
        Arc::new(TestLeaseCoordinator::default()),
        affinity.clone(),
    );
    let session = ProviderSessionAffinityKey::try_new("expired-in-flight").unwrap();
    let first = counted_attempt("expiry-first", 1, None, 1);
    select_for(&selector, &first, &session).await.unwrap();
    let switched = counted_attempt("expiry-second", 1, None, 1);
    let lease = select_for(&selector, &switched, &session).await.unwrap();
    assert_eq!(lease.account_id().as_str(), "acct_second");
    affinity.expire_all_bindings();
    let lease = select_for(&selector, &switched, &session).await.unwrap();
    assert_eq!(lease.account_id().as_str(), "acct_first");
    assert_eq!(affinity.binding_count(), 0);
    let next = select_for(
        &selector,
        &counted_attempt("expiry-third", 1, None, 1),
        &session,
    )
    .await
    .unwrap();
    assert_eq!(next.account_id().as_str(), "acct_first");
    let switched_again = select_for(
        &selector,
        &counted_attempt("expiry-fourth", 1, None, 1),
        &session,
    )
    .await
    .unwrap();
    assert_eq!(switched_again.account_id().as_str(), "acct_second");
}

#[tokio::test]
async fn admitted_old_owner_retry_does_not_undo_a_later_switch() {
    let store = Arc::new(MemoryAccountStore::default());
    for id in ["acct_first", "acct_second"] {
        create_account(&store, id, "token");
    }
    store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
    let affinity = Arc::new(MemorySessionAffinity::default());
    let selector = selector_with_affinity(
        &store,
        Arc::new(TestLeaseCoordinator::default()),
        affinity.clone(),
    );
    let session = ProviderSessionAffinityKey::try_new("old-in-flight").unwrap();
    let old = counted_attempt("old-in-flight", 1, Some("acct_first"), 1);
    assert_eq!(
        select_for(&selector, &old, &session)
            .await
            .unwrap()
            .account_id()
            .as_str(),
        "acct_first"
    );
    assert_eq!(
        select_for(
            &selector,
            &counted_attempt("switch-after-old", 1, None, 1),
            &session
        )
        .await
        .unwrap()
        .account_id()
        .as_str(),
        "acct_second"
    );
    assert_eq!(
        select_for(&selector, &old, &session)
            .await
            .unwrap()
            .account_id()
            .as_str(),
        "acct_first"
    );
    let (_, token) = affinity.binding_for_scope(ProviderAffinityScope::Token);
    assert_eq!(token.account_id().as_str(), "acct_second");
    assert_eq!(
        affinity
            .load(&ProviderKind::new("openai").unwrap(), &session)
            .await
            .unwrap()
            .unwrap()
            .as_str(),
        "acct_second"
    );
}

#[tokio::test]
async fn initial_account_qualification_is_fixed_until_expiry() {
    for matches in [false, true] {
        let store = Arc::new(MemoryAccountStore::default());
        for id in ["acct_first", "acct_second", "acct_other"] {
            create_account(&store, id, "token");
        }
        store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
        let affinity = Arc::new(MemorySessionAffinity::default());
        let selector = selector_with_affinity(
            &store,
            Arc::new(TestLeaseCoordinator::default()),
            affinity.clone(),
        );
        let session = ProviderSessionAffinityKey::try_new("initial-qualification").unwrap();
        let initial = if matches { "acct_first" } else { "acct_other" };
        for id in ["initial-one", "initial-two"] {
            let lease = select_for(
                &selector,
                &configured_attempt(id, 1, None, 2, Some(initial), Some("acct_second")),
                &session,
            )
            .await
            .unwrap();
            assert_eq!(lease.account_id().as_str(), "acct_first");
        }
        let (key, _) = affinity.binding_for_scope(ProviderAffinityScope::Token);
        let token = ProviderSessionAffinityKey::try_new(key.1).unwrap();
        let state = affinity
            .load_token_request_state(
                &ProviderKind::new("openai").unwrap(),
                &token,
                "req_initial-two",
            )
            .await
            .unwrap();
        assert_eq!(
            state.initial_account.as_ref().unwrap().as_str(),
            "acct_first"
        );
        assert_eq!(state.eligible, Some(matches));
        assert_eq!(state.count, matches.then_some(2));
        // 修改首账号条件不改变当前轮次的判定
        let changed = if matches { "acct_other" } else { "acct_first" };
        let lease = select_for(
            &selector,
            &configured_attempt(
                "initial-three",
                1,
                None,
                2,
                Some(changed),
                Some("acct_second"),
            ),
            &session,
        )
        .await
        .unwrap();
        assert_eq!(
            lease.account_id().as_str(),
            if matches { "acct_second" } else { "acct_first" }
        );
        affinity.expire_all_bindings();
        let lease = select_for(
            &selector,
            &configured_attempt(
                "initial-four",
                1,
                None,
                2,
                Some("acct_first"),
                Some("acct_second"),
            ),
            &session,
        )
        .await
        .unwrap();
        assert_eq!(lease.account_id().as_str(), "acct_first");
        let state = affinity
            .load_token_request_state(
                &ProviderKind::new("openai").unwrap(),
                &token,
                "req_initial-four",
            )
            .await
            .unwrap();
        assert_eq!(state.count, Some(1));
        assert_eq!(state.eligible, Some(true));
    }
}

#[tokio::test]
async fn enabled_later_uses_recorded_first_account_and_legacy_binding_waits() {
    for legacy in [false, true] {
        let store = Arc::new(MemoryAccountStore::default());
        for id in ["acct_first", "acct_second"] {
            create_account(&store, id, "token");
        }
        store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
        let affinity = Arc::new(MemorySessionAffinity::default());
        let selector = selector_with_affinity(
            &store,
            Arc::new(TestLeaseCoordinator::default()),
            affinity.clone(),
        );
        let session = ProviderSessionAffinityKey::try_new("enabled-later").unwrap();
        if legacy {
            let attempt = configured_attempt("legacy-seed", 1, None, 1, None, None);
            let token =
                ProviderSessionAffinityKey::newapi_token_primary(&attempt.caller_identity())
                    .unwrap();
            affinity.seed_binding(
                &ProviderKind::new("openai").unwrap(),
                token.expose_to_store(),
                ProviderAccountId::new("acct_first").unwrap(),
            );
        } else {
            select_for(
                &selector,
                &configured_attempt("disabled", 1, None, 1, None, None),
                &session,
            )
            .await
            .unwrap();
        }
        for (id, expected) in [
            ("enabled-one", "acct_first"),
            (
                "enabled-two",
                if legacy { "acct_first" } else { "acct_second" },
            ),
        ] {
            let lease = select_for(
                &selector,
                &configured_attempt(id, 1, None, 1, Some("acct_first"), Some("acct_second")),
                &session,
            )
            .await
            .unwrap();
            assert_eq!(lease.account_id().as_str(), expected);
        }
    }
}

#[tokio::test]
async fn manual_override_after_latch_survives_target_change_and_old_retry() {
    let store = Arc::new(MemoryAccountStore::default());
    for id in ["acct_first", "acct_second", "acct_other"] {
        create_account(&store, id, "token");
    }
    store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
    let affinity = Arc::new(MemorySessionAffinity::default());
    let selector = selector_with_affinity(
        &store,
        Arc::new(TestLeaseCoordinator::default()),
        affinity.clone(),
    );
    let session = ProviderSessionAffinityKey::try_new("manual-latched").unwrap();
    select_for(
        &selector,
        &counted_attempt("latched-one", 1, None, 1),
        &session,
    )
    .await
    .unwrap();
    let old = counted_attempt("latched-two", 1, None, 1);
    assert_eq!(
        select_for(&selector, &old, &session)
            .await
            .unwrap()
            .account_id()
            .as_str(),
        "acct_second"
    );
    affinity.set_token_target(Some("acct_first"));
    let lease = select_for(
        &selector,
        &configured_attempt(
            "manual-after-latch",
            1,
            None,
            1,
            Some("acct_first"),
            Some("acct_other"),
        ),
        &session,
    )
    .await
    .unwrap();
    assert_eq!(lease.account_id().as_str(), "acct_first");
    select_for(&selector, &old, &session).await.unwrap();
    assert!(!old.newapi_token_affinity_target_active());
    let (_, current) = affinity.binding_for_scope(ProviderAffinityScope::Token);
    assert_eq!(current.account_id().as_str(), "acct_first");
    assert!(current.manual_target());
    let lease = select_for(
        &selector,
        &configured_attempt(
            "changed-target",
            1,
            None,
            1,
            Some("acct_first"),
            Some("acct_other"),
        ),
        &session,
    )
    .await
    .unwrap();
    assert_eq!(lease.account_id().as_str(), "acct_first");
}

#[tokio::test]
async fn later_automatic_migration_to_initial_condition_does_not_requalify() {
    let store = Arc::new(MemoryAccountStore::default());
    for id in ["acct_first", "acct_second", "acct_other"] {
        create_account(&store, id, "token");
    }
    store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
    let affinity = Arc::new(MemorySessionAffinity::default());
    let selector = selector_with_affinity(
        &store,
        Arc::new(TestLeaseCoordinator::default()),
        affinity.clone(),
    );
    let session = ProviderSessionAffinityKey::try_new("initial-migrated").unwrap();
    select_for(
        &selector,
        &configured_attempt(
            "migrate-first",
            1,
            None,
            1,
            Some("acct_other"),
            Some("acct_second"),
        ),
        &session,
    )
    .await
    .unwrap();
    let (key, binding) = affinity.binding_for_scope(ProviderAffinityScope::Token);
    let token = ProviderSessionAffinityKey::try_new(key.1).unwrap();
    let provider = ProviderKind::new("openai").unwrap();
    let other = ProviderAccountId::new("acct_other").unwrap();
    affinity
        .compare_and_bind_token(
            &provider,
            &token,
            Some(&binding),
            &other,
            Duration::from_secs(60),
        )
        .await
        .unwrap()
        .unwrap();
    for id in ["migrated-one", "migrated-two"] {
        let lease = select_for(
            &selector,
            &configured_attempt(id, 1, None, 1, Some("acct_other"), Some("acct_second")),
            &session,
        )
        .await
        .unwrap();
        // Token 记录变化不再改变会话已认领的账号，也不能重新判定首次资格
        assert_eq!(lease.account_id().as_str(), "acct_first");
    }
    let state = affinity
        .load_token_request_state(&provider, &token, "req_migrated-two")
        .await
        .unwrap();
    assert_eq!(
        state.initial_account.as_ref().unwrap().as_str(),
        "acct_first"
    );
    assert_eq!(state.eligible, Some(false));
    assert_eq!(state.count, None);
}

#[tokio::test]
async fn all_manual_actions_pause_a_previously_latched_round() {
    for directive in [
        SessionBindingDirective::Target {
            account_id: "acct_first".into(),
        },
        SessionBindingDirective::Reassign,
        SessionBindingDirective::Clear,
    ] {
        let store = Arc::new(MemoryAccountStore::default());
        for id in ["acct_first", "acct_second", "acct_other"] {
            create_account(&store, id, "token");
        }
        store.set_scheduling("acct_first", None, AccountWeight::new(100).unwrap());
        let affinity = Arc::new(MemorySessionAffinity::default());
        let selector = selector_with_affinity(
            &store,
            Arc::new(TestLeaseCoordinator::default()),
            affinity.clone(),
        );
        let session = ProviderSessionAffinityKey::try_new("manual-action-latched").unwrap();
        select_for(
            &selector,
            &counted_attempt("action-first", 1, None, 1),
            &session,
        )
        .await
        .unwrap();
        select_for(
            &selector,
            &counted_attempt("action-switch", 1, None, 1),
            &session,
        )
        .await
        .unwrap();
        let (key, _) = affinity.binding_for_scope(ProviderAffinityScope::Token);
        affinity.set_directive(&key, directive);
        let token = ProviderSessionAffinityKey::try_new(key.1).unwrap();
        for id in ["action-manual", "action-next"] {
            let lease = select_for(
                &selector,
                &configured_attempt(id, 1, None, 1, Some("acct_first"), Some("acct_other")),
                &session,
            )
            .await
            .unwrap();
            assert_ne!(lease.account_id().as_str(), "acct_other");
        }
        let state = affinity
            .load_token_request_state(
                &ProviderKind::new("openai").unwrap(),
                &token,
                "req_action-next",
            )
            .await
            .unwrap();
        assert!(state.paused);
        assert!(state.latched);
        assert_eq!(state.count, Some(2));
    }
}
