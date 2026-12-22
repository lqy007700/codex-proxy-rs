//! 验证账号冷却缓存的版本隔离、期限延长与到期清理

use std::time::{Duration as StdDuration, SystemTime};

use chrono::{DateTime, Duration, Utc};
use gateway_core::{
    account::{CredentialRevision, ProviderAccountId},
    provider_ports::{
        ProviderCooldownKind, ProviderCooldownPort, ProviderCooldownScope, ProviderScopedCooldown,
    },
};
use gateway_store::{
    Revision,
    redis::{CredentialCooldown, CredentialCooldownRepository, RedisCredentialCooldownRepository},
};
use redis::aio::ConnectionManager;
use uuid::Uuid;

#[test]
fn credential_cooldown_is_revision_fenced() {
    let cooldown = CredentialCooldown {
        provider_account_id: "account-1".to_owned(),
        credential_revision: Revision::new(2).expect("positive revision"),
        cooldown_until: Utc::now() + Duration::seconds(30),
        kind: ProviderCooldownKind::RateLimit,
    };
    assert_eq!(cooldown.credential_revision.get(), 2);
}

#[tokio::test]
async fn credential_cooldown_round_trips_and_indexes_active_account_without_raw_id_in_keys() {
    let Some((repository, mut connection, namespace)) = repository().await else {
        return;
    };
    let cooldown = cooldown("acct_cooldown_round_trip", 1, 30);

    assert!(
        repository
            .cache_credential_cooldown(&cooldown)
            .await
            .expect("cache cooldown")
    );
    assert_eq!(
        repository
            .read_credential_cooldown(&cooldown.provider_account_id)
            .await
            .expect("read cooldown"),
        Some(cooldown.clone())
    );
    let mut keys = namespace_keys(&mut connection, &namespace).await;
    keys.sort();
    assert_eq!(keys.len(), 2);
    assert!(
        keys.iter()
            .all(|key| !key.contains(&cooldown.provider_account_id))
    );

    let index_key = keys
        .iter()
        .find(|key| key.ends_with(":account:active-cooldowns"))
        .expect("active cooldown index key");
    let indexed_accounts: Vec<String> = redis::cmd("ZRANGE")
        .arg(index_key)
        .arg(0)
        .arg(-1)
        .query_async(&mut connection)
        .await
        .expect("read active cooldown index");
    assert_eq!(indexed_accounts, [cooldown.provider_account_id]);
}

#[tokio::test]
async fn credential_cooldown_rejects_older_revision_and_fences_invalidation() {
    let Some((repository, _connection, _namespace)) = repository().await else {
        return;
    };
    let current = cooldown("acct_cooldown_revision", 2, 30);
    let stale = cooldown("acct_cooldown_revision", 1, 60);
    repository
        .cache_credential_cooldown(&current)
        .await
        .expect("cache current cooldown");

    assert!(
        !repository
            .cache_credential_cooldown(&stale)
            .await
            .expect("reject stale cooldown")
    );
    assert!(
        !repository
            .invalidate_credential_cooldown(
                &current.provider_account_id,
                Revision::new(1).expect("positive revision"),
            )
            .await
            .expect("fence stale invalidation")
    );
    assert!(
        repository
            .invalidate_credential_cooldown(
                &current.provider_account_id,
                current.credential_revision,
            )
            .await
            .expect("invalidate current cooldown")
    );
    assert_eq!(
        repository
            .read_credential_cooldown(&current.provider_account_id)
            .await
            .expect("read invalidated cooldown"),
        None
    );
}

#[tokio::test]
async fn credential_cooldown_same_revision_only_extends_deadline() {
    let Some((repository, _connection, _namespace)) = repository().await else {
        return;
    };
    let initial = cooldown("acct_cooldown_extend", 3, 30);
    let shorter = CredentialCooldown {
        cooldown_until: initial.cooldown_until - Duration::seconds(5),
        ..initial.clone()
    };
    let longer = CredentialCooldown {
        cooldown_until: initial.cooldown_until + Duration::seconds(5),
        ..initial.clone()
    };
    repository
        .cache_credential_cooldown(&initial)
        .await
        .expect("cache initial cooldown");

    assert!(
        !repository
            .cache_credential_cooldown(&shorter)
            .await
            .expect("reject shorter cooldown")
    );
    assert!(
        repository
            .cache_credential_cooldown(&longer)
            .await
            .expect("extend cooldown")
    );
    assert_eq!(
        repository
            .read_credential_cooldown(&initial.provider_account_id)
            .await
            .expect("read extended cooldown"),
        Some(longer)
    );
}

#[tokio::test]
async fn credential_cooldown_read_removes_expired_grace_key() {
    let Some((repository, mut connection, namespace)) = repository().await else {
        return;
    };
    let cooldown_until = Utc::now() + Duration::milliseconds(40);
    let cooldown = CredentialCooldown {
        provider_account_id: "acct_cooldown_expiry".to_owned(),
        credential_revision: Revision::new(1).expect("positive revision"),
        cooldown_until: millisecond_precision(cooldown_until),
        kind: ProviderCooldownKind::RateLimit,
    };
    repository
        .cache_credential_cooldown(&cooldown)
        .await
        .expect("cache short cooldown");
    tokio::time::sleep(StdDuration::from_millis(80)).await;

    assert_eq!(
        repository
            .read_credential_cooldown(&cooldown.provider_account_id)
            .await
            .expect("read expired cooldown"),
        None
    );
    assert!(namespace_keys(&mut connection, &namespace).await.is_empty());
}

#[tokio::test]
async fn scoped_cooldown_isolated_by_model_and_revision_fenced() {
    let Some((repository, mut connection, namespace)) = repository().await else {
        return;
    };
    let account_id = ProviderAccountId::new("acct_scoped_cooldown").expect("valid account ID");
    let revision = CredentialRevision::new(2).expect("positive revision");
    let model_a = ProviderCooldownScope::upstream_model(
        gateway_core::routing::UpstreamModelId::new("grok-4.5").expect("model"),
    );
    let model_b = ProviderCooldownScope::upstream_model(
        gateway_core::routing::UpstreamModelId::new("grok-4.6").expect("model"),
    );
    let until_a: SystemTime = millisecond_precision(Utc::now() + Duration::seconds(30)).into();
    let until_b: SystemTime = millisecond_precision(Utc::now() + Duration::seconds(60)).into();

    assert!(
        repository
            .put_scoped_if_later(ProviderScopedCooldown::new(
                account_id.clone(),
                revision,
                model_a.clone(),
                until_a,
            ))
            .await
            .expect("cache model A cooldown")
    );
    assert!(
        !repository
            .put_scoped_if_later(ProviderScopedCooldown::new(
                account_id.clone(),
                CredentialRevision::new(1).expect("stale revision"),
                model_a.clone(),
                until_b,
            ))
            .await
            .expect("reject stale model A cooldown")
    );
    assert!(
        repository
            .put_scoped_if_later(ProviderScopedCooldown::new(
                account_id.clone(),
                revision,
                model_b.clone(),
                until_b,
            ))
            .await
            .expect("cache model B cooldown")
    );
    assert_eq!(
        repository
            .read_scoped(&account_id, &model_a)
            .await
            .expect("read model A cooldown")
            .expect("model A cooldown")
            .until(),
        until_a
    );
    assert_eq!(
        repository
            .read_scoped(&account_id, &model_b)
            .await
            .expect("read model B cooldown")
            .expect("model B cooldown")
            .until(),
        until_b
    );
    assert!(
        !repository
            .clear_scoped(
                &account_id,
                &model_a,
                CredentialRevision::new(1).expect("stale revision"),
            )
            .await
            .expect("fence stale model A invalidation")
    );
    assert!(
        repository
            .clear_scoped(&account_id, &model_a, revision)
            .await
            .expect("clear model A cooldown")
    );
    assert!(
        repository
            .read_scoped(&account_id, &model_a)
            .await
            .expect("read cleared model A cooldown")
            .is_none()
    );
    assert!(
        repository
            .read_scoped(&account_id, &model_b)
            .await
            .expect("read retained model B cooldown")
            .is_some()
    );
    let keys = namespace_keys(&mut connection, &namespace).await;
    assert_eq!(keys.len(), 1);
    assert!(!keys[0].contains(account_id.as_str()));
    assert!(!keys[0].contains(model_b.value()));
}

fn cooldown(account_id: &str, revision: u64, seconds: i64) -> CredentialCooldown {
    CredentialCooldown {
        provider_account_id: account_id.to_owned(),
        credential_revision: Revision::new(revision).expect("positive revision"),
        cooldown_until: millisecond_precision(Utc::now() + Duration::seconds(seconds)),
        kind: ProviderCooldownKind::RateLimit,
    }
}

#[tokio::test]
async fn cooldown_batch_preserves_order_partial_errors_and_due_probe_freezes() {
    let Some((repository, mut connection, namespace)) = repository().await else {
        return;
    };
    let mut accounts = (0..131)
        .map(|index| ProviderAccountId::new(format!("acct_batch_{index}")).unwrap())
        .collect::<Vec<_>>();
    accounts.push(accounts[130].clone());
    repository
        .cache_credential_cooldown(&cooldown(accounts[1].as_str(), 1, 60))
        .await
        .unwrap();
    let bad_type_key = namespace_keys(&mut connection, &namespace)
        .await
        .into_iter()
        .find(|key| key.ends_with(":cooldown"))
        .unwrap();
    redis::cmd("SET")
        .arg(&bad_type_key)
        .arg("invalid")
        .query_async::<()>(&mut connection)
        .await
        .unwrap();
    repository
        .cache_credential_cooldown(&cooldown(accounts[2].as_str(), 2, 60))
        .await
        .unwrap();
    let bad_value_key = namespace_keys(&mut connection, &namespace)
        .await
        .into_iter()
        .find(|key| key.ends_with(":cooldown") && key != &bad_type_key)
        .unwrap();
    redis::cmd("HSET")
        .arg(bad_value_key)
        .arg("kind")
        .arg("unknown")
        .query_async::<i64>(&mut connection)
        .await
        .unwrap();
    repository
        .cache_credential_cooldown(&CredentialCooldown {
            kind: ProviderCooldownKind::CapacityFreezeProbe,
            ..cooldown(accounts[3].as_str(), 3, -60)
        })
        .await
        .unwrap();
    repository
        .cache_credential_cooldown(&cooldown(accounts[130].as_str(), 4, 60))
        .await
        .unwrap();

    assert!(repository.read_many(&[]).await.is_empty());
    let results = repository.read_many(&accounts).await;
    assert_eq!(results.len(), accounts.len());
    assert!(
        results[3]
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .kind()
            .requires_probe()
    );
    assert!(results[130].as_ref().unwrap().is_some());
    for (index, (account, result)) in accounts.iter().zip(results).enumerate() {
        if matches!(index, 1 | 2) {
            assert!(result.is_err(), "{index}");
        } else {
            assert_eq!(
                result.unwrap(),
                repository.read(account).await.unwrap(),
                "{index}"
            );
        }
    }
}

#[tokio::test]
async fn scoped_cooldown_batch_preserves_model_revision_and_partial_errors() {
    let Some((repository, mut connection, namespace)) = repository().await else {
        return;
    };
    let mut accounts = (0..130)
        .map(|index| ProviderAccountId::new(format!("acct_scoped_batch_{index}")).unwrap())
        .collect::<Vec<_>>();
    accounts.push(accounts[129].clone());
    let scope = ProviderCooldownScope::upstream_model(
        gateway_core::routing::UpstreamModelId::new("gpt-test").unwrap(),
    );
    let other_scope = ProviderCooldownScope::upstream_model(
        gateway_core::routing::UpstreamModelId::new("gpt-other").unwrap(),
    );
    let revision = CredentialRevision::new(3).unwrap();
    let until = millisecond_precision(Utc::now() + Duration::seconds(60)).into();
    repository
        .put_scoped_if_later(ProviderScopedCooldown::new(
            accounts[1].clone(),
            revision,
            scope.clone(),
            until,
        ))
        .await
        .unwrap();
    let bad_key = namespace_keys(&mut connection, &namespace)
        .await
        .pop()
        .unwrap();
    redis::cmd("SET")
        .arg(bad_key)
        .arg("invalid")
        .query_async::<()>(&mut connection)
        .await
        .unwrap();
    for (account, model) in [(&accounts[2], &other_scope), (&accounts[129], &scope)] {
        repository
            .put_scoped_if_later(ProviderScopedCooldown::new(
                account.clone(),
                revision,
                model.clone(),
                until,
            ))
            .await
            .unwrap();
    }

    assert!(repository.read_scoped_many(&[], &scope).await.is_empty());
    let results = repository.read_scoped_many(&accounts, &scope).await;
    assert_eq!(results.len(), accounts.len());
    assert!(results[2].as_ref().unwrap().is_none());
    assert_eq!(
        results[129]
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .credential_revision(),
        revision
    );
    for (index, (account, result)) in accounts.iter().zip(results).enumerate() {
        if index == 1 {
            assert!(result.is_err());
        } else {
            assert_eq!(
                result.unwrap(),
                repository.read_scoped(account, &scope).await.unwrap(),
                "{index}"
            );
        }
    }
}

fn millisecond_precision(value: DateTime<Utc>) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(value.timestamp_millis()).expect("valid timestamp")
}

async fn repository() -> Option<(RedisCredentialCooldownRepository, ConnectionManager, String)> {
    let redis_url = crate::support::test_env("CPR_TEST_REDIS_URL")?;
    let client = redis::Client::open(redis_url).expect("valid CPR_TEST_REDIS_URL");
    let connection = client
        .get_connection_manager()
        .await
        .expect("connect test Redis");
    let namespace = format!("gateway-store-cooldown-test-{}", Uuid::new_v4());
    let repository = RedisCredentialCooldownRepository::new(connection.clone(), &namespace)
        .expect("valid cooldown namespace");
    Some((repository, connection, namespace))
}

async fn namespace_keys(connection: &mut ConnectionManager, namespace: &str) -> Vec<String> {
    redis::cmd("KEYS")
        .arg(format!("{namespace}:*"))
        .query_async(connection)
        .await
        .expect("list isolated cooldown keys")
}

fn runtime_store(
    repository: &RedisCredentialCooldownRepository,
    connection: ConnectionManager,
    namespace: &str,
) -> gateway_store::redis::RedisAdminAccountRuntimeStore {
    gateway_store::redis::RedisAdminAccountRuntimeStore::new(
        repository.clone(),
        gateway_store::redis::RedisCredentialLeaseRepository::new(connection, namespace)
            .expect("lease repository"),
    )
}

#[tokio::test]
async fn capacity_freeze_survives_due_time_and_runtime_restart_until_probe_succeeds() {
    use gateway_admin::ports::store::AccountRuntimeStore as _;
    let Some((repository, mut connection, namespace)) = repository().await else {
        return;
    };
    let frozen = CredentialCooldown {
        kind: ProviderCooldownKind::CapacityFreezeProbe,
        cooldown_until: millisecond_precision(Utc::now() - Duration::seconds(90)),
        ..cooldown("acct_probe_due", 1, 30)
    };
    repository
        .cache_credential_cooldown(&frozen)
        .await
        .expect("write due freeze");
    let runtime = runtime_store(&repository, connection.clone(), &namespace);
    let snapshot = runtime.active_rate_limits().await.unwrap_or_else(|error| {
        // 来源默认不参与 Debug；只输出错误类别，保留诊断线索且不展开连接信息
        let mut source: Option<&(dyn std::error::Error + 'static)> = Some(&error);
        while let Some(cause) = source {
            if let Some(redis_error) = cause.downcast_ref::<redis::RedisError>() {
                panic!(
                    "status snapshot: Redis {:?}, timeout={}",
                    redis_error.kind(),
                    redis_error.is_timeout()
                );
            }
            source = cause.source();
        }
        panic!("status snapshot: {error}");
    });
    assert!(snapshot.cooldown[&frozen.provider_account_id].is_active(SystemTime::now()));
    assert!(
        snapshot.cooldown[&frozen.provider_account_id]
            .kind
            .requires_probe()
    );
    let key = namespace_keys(&mut connection, &namespace)
        .await
        .into_iter()
        .find(|key| key.ends_with(":error-protection"))
        .expect("freeze key");
    let ttl: i64 = redis::cmd("PTTL")
        .arg(key)
        .query_async(&mut connection)
        .await
        .expect("TTL");
    assert_eq!(
        ttl, -1,
        "awaiting probe must not expire while worker is unavailable"
    );
    drop(runtime);
    let restarted = runtime_store(&repository, connection, &namespace);
    let freezes = restarted
        .active_freezes()
        .await
        .expect("due freezes after restart");
    assert_eq!(freezes.len(), 1);
    assert!(
        restarted
            .finish_freeze(
                &frozen.provider_account_id,
                &freezes[&frozen.provider_account_id],
                None
            )
            .await
            .expect("probe completion")
    );
    assert!(
        repository
            .read_credential_cooldown(&frozen.provider_account_id)
            .await
            .expect("read")
            .is_none()
    );
}

#[tokio::test]
async fn stale_probe_cannot_recreate_manual_recovery_or_clear_or_extend_new_freeze() {
    use gateway_admin::ports::store::AccountRuntimeStore as _;
    let Some((repository, connection, namespace)) = repository().await else {
        return;
    };
    let frozen = CredentialCooldown {
        kind: ProviderCooldownKind::CapacityFreezeProbe,
        ..cooldown("acct_probe_generation", 1, 30)
    };
    let runtime = runtime_store(&repository, connection, &namespace);
    repository
        .cache_credential_cooldown(&frozen)
        .await
        .expect("freeze");
    let original =
        runtime.active_freezes().await.expect("snapshot")[&frozen.provider_account_id].clone();
    repository
        .delete_account_cooldowns(&frozen.provider_account_id)
        .await
        .expect("manual recovery");
    let postponed = Utc::now() + Duration::hours(2);
    assert!(
        !runtime
            .finish_freeze(&frozen.provider_account_id, &original, Some(postponed))
            .await
            .expect("stale failure")
    );
    assert!(
        repository
            .read_credential_cooldown(&frozen.provider_account_id)
            .await
            .expect("read")
            .is_none()
    );
    // 同凭据版本、相同截止时间的新冻结仍必须视为不同代次
    repository
        .cache_credential_cooldown(&frozen)
        .await
        .expect("new freeze");
    assert!(
        !runtime
            .finish_freeze(&frozen.provider_account_id, &original, None)
            .await
            .expect("stale success")
    );
    assert!(
        !runtime
            .finish_freeze(&frozen.provider_account_id, &original, Some(postponed))
            .await
            .expect("stale failure")
    );
    let current =
        runtime.active_freezes().await.expect("new snapshot")[&frozen.provider_account_id].clone();
    assert_ne!(current.generation, original.generation);
    assert!(
        runtime
            .finish_freeze(&frozen.provider_account_id, &current, Some(postponed))
            .await
            .expect("postpone current freeze")
    );
    assert!(
        !runtime
            .finish_freeze(&frozen.provider_account_id, &current, None)
            .await
            .expect("result from previous probe cycle")
    );
    let extended = runtime.active_freezes().await.expect("extended snapshot")
        [&frozen.provider_account_id]
        .clone();
    assert!(extended.until >= current.until);
    assert!(
        runtime
            .finish_freeze(&frozen.provider_account_id, &extended, None)
            .await
            .expect("recover current cycle")
    );
}

fn protection_policy(threshold: u32) -> gateway_core::account::AccountErrorProtection {
    serde_json::from_value(serde_json::json!({
        "enabled": true,
        "groups": [{
            "id": "group-a",
            "name": "策略组 A",
            "enabled": true,
            "threshold": threshold,
            "windowSeconds": 60,
            "durationSeconds": 300,
            "probeEnabled": true,
            "probeModel": "probe-snapshot",
            "rules": [{
                "id": "custom",
                "name": "自定义拒绝",
                "conditions": [{"field": "code", "operator": "equals", "values": ["arbitrary_rejection"], "ignoreCase": false}]
            }]
        }]
    }))
    .unwrap()
}

fn matched_groups(
    policy: &gateway_core::account::AccountErrorProtection,
) -> Vec<gateway_core::account::AccountProtectionGroupMatch> {
    policy.matching_groups(gateway_core::account::AccountErrorFacts {
        provider: "openai",
        status: None,
        code: Some("arbitrary_rejection"),
        error_type: None,
        message: None,
    })
}

async fn protection_guard(
    repository: &RedisCredentialCooldownRepository,
    id: &ProviderAccountId,
    revision: u64,
    policy: &gateway_core::account::AccountErrorProtection,
    policy_revision: u64,
) -> gateway_core::provider_ports::AccountProtectionGuard {
    repository
        .begin_protection(
            id,
            CredentialRevision::new(revision).unwrap(),
            &policy.fingerprint(),
            gateway_core::routing::ConfigRevision::new(policy_revision).unwrap(),
        )
        .await
        .unwrap()
        .expect("active protection guard")
}

fn matched() -> Vec<gateway_core::account::AccountProtectionMatch> {
    vec![gateway_core::account::AccountProtectionMatch {
        id: "custom".into(),
        name: "自定义拒绝".into(),
        group_id: Some("group-a".into()),
        group_name: Some("策略组 A".into()),
    }]
}

#[tokio::test]
async fn protection_threshold_is_atomic_and_recovery_preserves_later_rate_limit() {
    use gateway_admin::ports::store::AccountRuntimeStore;
    let Some((repository, connection, namespace)) = repository().await else {
        return;
    };
    let policy = protection_policy(2);
    repository
        .publish_protection_policy(
            &policy,
            gateway_core::routing::ConfigRevision::new(1).unwrap(),
        )
        .await
        .unwrap();
    let id = ProviderAccountId::new("acct_custom").unwrap();
    let a = protection_guard(&repository, &id, 1, &policy, 1).await;
    let b = protection_guard(&repository, &id, 1, &policy, 1).await;
    let groups = matched_groups(&policy);
    let matches = matched();
    let (one, two) = tokio::join!(
        repository.record_protection_failure(&a, &groups),
        repository.record_protection_failure(&b, &groups)
    );
    assert_ne!(one.unwrap(), two.unwrap());
    let runtime = runtime_store(&repository, connection, &namespace);
    let snapshot = runtime
        .active_freezes()
        .await
        .unwrap()
        .remove(id.as_str())
        .unwrap();
    assert_eq!(snapshot.protection_rules, matches);
    assert_eq!(snapshot.group_id.as_deref(), Some("group-a"));
    assert_eq!(snapshot.group_name.as_deref(), Some("策略组 A"));
    assert_eq!(snapshot.duration_seconds, Some(300));
    assert_eq!(snapshot.probe_model.as_deref(), Some("probe-snapshot"));
    assert!(
        !repository
            .record_protection_failure(&a, &groups)
            .await
            .unwrap()
    );
    repository
        .clear_after_success(&id, CredentialRevision::new(1).unwrap())
        .await
        .unwrap();
    assert!(
        repository
            .read(&id)
            .await
            .unwrap()
            .unwrap()
            .kind()
            .is_error_protection()
    );
    let rate = cooldown(id.as_str(), 1, 600);
    assert!(repository.cache_credential_cooldown(&rate).await.unwrap());
    assert!(
        runtime
            .finish_freeze(id.as_str(), &snapshot, None)
            .await
            .unwrap()
    );
    assert_eq!(
        repository
            .read_credential_cooldown(id.as_str())
            .await
            .unwrap(),
        Some(rate)
    );
    assert!(
        !runtime
            .finish_freeze(id.as_str(), &snapshot, None)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn scheduling_cooldown_does_not_depend_on_protection_display_details() {
    use gateway_admin::ports::store::AccountRuntimeStore;

    let Some((repository, mut connection, namespace)) = repository().await else {
        return;
    };
    let policy = protection_policy(2);
    repository
        .publish_protection_policy(
            &policy,
            gateway_core::routing::ConfigRevision::new(1).unwrap(),
        )
        .await
        .unwrap();
    let id = ProviderAccountId::new("acct_display_details").unwrap();
    let guard = protection_guard(&repository, &id, 1, &policy, 1).await;
    let groups = matched_groups(&policy);
    repository
        .record_protection_failure(&guard, &groups)
        .await
        .unwrap();
    assert!(
        repository
            .record_protection_failure(&guard, &groups)
            .await
            .unwrap()
    );
    let expected = repository.read(&id).await.unwrap().unwrap();
    let key = namespace_keys(&mut connection, &namespace)
        .await
        .into_iter()
        .find(|key| key.ends_with(":error-protection"))
        .unwrap();

    // 管理展示快照损坏不能让调度丢失已生效的冻结事实
    redis::cmd("HSET")
        .arg(key)
        .arg("rules")
        .arg("invalid display snapshot")
        .query_async::<i64>(&mut connection)
        .await
        .unwrap();
    assert_eq!(repository.read(&id).await.unwrap(), Some(expected));
    let runtime = runtime_store(&repository, connection, &namespace);
    assert!(runtime.account_runtime(&[id.to_string()]).await.is_err());
}

#[tokio::test]
async fn protection_feedback_is_fenced_by_success_manual_recovery_and_policy_revision() {
    let Some((repository, _, _)) = repository().await else {
        return;
    };
    let policy = protection_policy(2);
    let revision = gateway_core::routing::ConfigRevision::new(1).unwrap();
    repository
        .publish_protection_policy(&policy, revision)
        .await
        .unwrap();
    let id = ProviderAccountId::new("acct_fenced").unwrap();
    let before_failure = protection_guard(&repository, &id, 1, &policy, 1).await;
    let failure = protection_guard(&repository, &id, 1, &policy, 1).await;
    let groups = matched_groups(&policy);
    assert!(
        !repository
            .record_protection_failure(&failure, &groups)
            .await
            .unwrap()
    );
    assert!(
        !repository
            .record_protection_success(&before_failure)
            .await
            .unwrap()
    );
    let success = protection_guard(&repository, &id, 1, &policy, 1).await;
    assert!(
        repository
            .record_protection_success(&success)
            .await
            .unwrap()
    );
    assert!(
        !repository
            .record_protection_failure(&failure, &groups)
            .await
            .unwrap()
    );
    let before_manual = protection_guard(&repository, &id, 1, &policy, 1).await;
    repository
        .clear(&id, CredentialRevision::new(1).unwrap())
        .await
        .unwrap();
    assert!(
        !repository
            .record_protection_failure(&before_manual, &groups)
            .await
            .unwrap()
    );
    let old_a = protection_guard(&repository, &id, 1, &policy, 1).await;
    // 同一策略的发布不推进代次；专属版本变化则即使内容相同也拒绝旧快照
    repository
        .publish_protection_policy(&policy, revision)
        .await
        .unwrap();
    assert!(
        !repository
            .record_protection_failure(&old_a, &groups)
            .await
            .unwrap()
    );
    repository
        .publish_protection_policy(
            &policy,
            gateway_core::routing::ConfigRevision::new(3).unwrap(),
        )
        .await
        .unwrap();
    assert!(
        !repository
            .record_protection_failure(&old_a, &groups)
            .await
            .unwrap()
    );
    assert!(
        repository
            .begin_protection(
                &id,
                CredentialRevision::new(1).unwrap(),
                &policy.fingerprint(),
                revision
            )
            .await
            .unwrap()
            .is_none()
    );
    // 组内容未变且总开关未重启时保留该组已有计数，只需再失败一次即触发冻结
    let new_a = protection_guard(&repository, &id, 1, &policy, 3).await;
    assert!(
        repository
            .record_protection_failure(&new_a, &groups)
            .await
            .unwrap()
    );
    // 手动恢复后，关闭再重新启用总开关应清零未冻结计数
    repository
        .clear(&id, CredentialRevision::new(1).unwrap())
        .await
        .unwrap();
    let before_disable = protection_guard(&repository, &id, 1, &policy, 3).await;
    assert!(
        !repository
            .record_protection_failure(&before_disable, &groups)
            .await
            .unwrap()
    );
    let mut disabled_policy = policy.clone();
    disabled_policy.enabled = false;
    repository
        .publish_protection_policy(
            &disabled_policy,
            gateway_core::routing::ConfigRevision::new(4).unwrap(),
        )
        .await
        .unwrap();
    repository
        .publish_protection_policy(
            &policy,
            gateway_core::routing::ConfigRevision::new(5).unwrap(),
        )
        .await
        .unwrap();
    let after_reenable = protection_guard(&repository, &id, 1, &policy, 5).await;
    assert!(
        !repository
            .record_protection_failure(&after_reenable, &groups)
            .await
            .unwrap()
    );
    let second = protection_guard(&repository, &id, 1, &policy, 5).await;
    assert!(
        repository
            .record_protection_failure(&second, &groups)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn credential_rotation_and_redis_state_loss_reject_old_protection_feedback() {
    let Some((repository, mut connection, namespace)) = repository().await else {
        return;
    };
    let policy = protection_policy(2);
    repository
        .publish_protection_policy(
            &policy,
            gateway_core::routing::ConfigRevision::new(1).unwrap(),
        )
        .await
        .unwrap();
    let id = ProviderAccountId::new("acct_rotated").unwrap();
    let old = protection_guard(&repository, &id, 1, &policy, 1).await;
    let new = protection_guard(&repository, &id, 2, &policy, 1).await;
    let groups = matched_groups(&policy);
    assert!(
        !repository
            .record_protection_failure(&old, &groups)
            .await
            .unwrap()
    );
    assert!(
        !repository
            .record_protection_failure(&new, &groups)
            .await
            .unwrap()
    );
    let state = namespace_keys(&mut connection, &namespace)
        .await
        .into_iter()
        .find(|key| key.ends_with(":error-protection-state"))
        .unwrap();
    redis::cmd("DEL")
        .arg(state)
        .query_async::<i64>(&mut connection)
        .await
        .unwrap();
    assert!(
        !repository
            .record_protection_failure(&new, &groups)
            .await
            .unwrap()
    );
    let recovered = protection_guard(&repository, &id, 2, &policy, 1).await;
    assert_ne!(recovered.reset_generation, new.reset_generation);
    assert!(
        !repository
            .record_protection_failure(&recovered, &groups)
            .await
            .unwrap()
    );
    assert!(repository.read(&id).await.unwrap().is_none());
}

#[tokio::test]
async fn group_counters_are_isolated_and_editing_one_group_preserves_other_group() {
    use gateway_admin::ports::store::AccountRuntimeStore;
    let Some((repository, connection, namespace)) = repository().await else {
        return;
    };
    let make_group =
        |id: &str, name: &str, threshold: u32, duration: u64, probe: bool, codes: &[&str]| {
            gateway_core::account::AccountErrorProtectionGroup {
                id: id.into(),
                name: name.into(),
                enabled: true,
                threshold,
                window_seconds: 120,
                duration_seconds: duration,
                probe_enabled: probe,
                probe_model: None,
                rules: codes
                    .iter()
                    .enumerate()
                    .map(|(i, code)| gateway_core::account::AccountErrorRule {
                        id: format!("r{i}"),
                        name: format!("规则 {i}"),
                        conditions: vec![gateway_core::account::AccountErrorCondition {
                            field: gateway_core::account::AccountErrorField::Code,
                            operator: gateway_core::account::AccountErrorOperator::Equals,
                            values: vec![Some((*code).into())],
                            ignore_case: false,
                        }],
                    })
                    .collect(),
            }
        };
    let mut policy = gateway_core::account::AccountErrorProtection {
        enabled: true,
        groups: vec![
            make_group("ga", "组 A", 2, 300, true, &["err_a", "err_a"]),
            make_group("gb", "组 B", 2, 600, false, &["err_b"]),
        ],
    };
    repository
        .publish_protection_policy(
            &policy,
            gateway_core::routing::ConfigRevision::new(1).unwrap(),
        )
        .await
        .unwrap();
    let id = ProviderAccountId::new("acct_group_isolation").unwrap();
    let guard = protection_guard(&repository, &id, 1, &policy, 1).await;

    // 同一组命中多条规则只计一次
    let hit_a = policy.matching_groups(gateway_core::account::AccountErrorFacts {
        provider: "openai",
        status: None,
        code: Some("err_a"),
        error_type: None,
        message: None,
    });
    assert_eq!(hit_a.len(), 1);
    assert_eq!(hit_a[0].rules.len(), 2);
    assert!(
        !repository
            .record_protection_failure(&guard, &hit_a)
            .await
            .unwrap()
    );

    // 组 B 独立计数 1 次
    let hit_b = policy.matching_groups(gateway_core::account::AccountErrorFacts {
        provider: "openai",
        status: None,
        code: Some("err_b"),
        error_type: None,
        message: None,
    });
    assert!(
        !repository
            .record_protection_failure(&guard, &hit_b)
            .await
            .unwrap()
    );

    // 修改组 A 参数并发布新版本，不应清零组 B 计数
    policy.groups[0].duration_seconds = 900;
    repository
        .publish_protection_policy(
            &policy,
            gateway_core::routing::ConfigRevision::new(2).unwrap(),
        )
        .await
        .unwrap();
    let guard2 = protection_guard(&repository, &id, 1, &policy, 2).await;

    // 组 A 因指纹变化计数重置，再失败 1 次不冻结
    let hit_a2 = policy.matching_groups(gateway_core::account::AccountErrorFacts {
        provider: "openai",
        status: None,
        code: Some("err_a"),
        error_type: None,
        message: None,
    });
    assert!(
        !repository
            .record_protection_failure(&guard2, &hit_a2)
            .await
            .unwrap()
    );

    // 组 B 计数被保留，再失败 1 次直接达到阈值 2 并触发冻结
    let hit_b2 = policy.matching_groups(gateway_core::account::AccountErrorFacts {
        provider: "openai",
        status: None,
        code: Some("err_b"),
        error_type: None,
        message: None,
    });
    assert!(
        repository
            .record_protection_failure(&guard2, &hit_b2)
            .await
            .unwrap()
    );
    let runtime = runtime_store(&repository, connection, &namespace);
    let freeze = runtime
        .active_freezes()
        .await
        .unwrap()
        .remove(id.as_str())
        .unwrap();
    assert_eq!(freeze.group_id.as_deref(), Some("gb"));
    assert_eq!(freeze.group_name.as_deref(), Some("组 B"));
    assert_eq!(freeze.duration_seconds, Some(600));
    assert!(!freeze.requires_probe);
}

#[tokio::test]
async fn simultaneous_threshold_hits_pick_longest_duration_then_probe_enabled() {
    use gateway_admin::ports::store::AccountRuntimeStore;
    let Some((repository, connection, namespace)) = repository().await else {
        return;
    };
    let make_group = |id: &str, name: &str, duration: u64, probe: bool| {
        gateway_core::account::AccountErrorProtectionGroup {
            id: id.into(),
            name: name.into(),
            enabled: true,
            threshold: 1,
            window_seconds: 120,
            duration_seconds: duration,
            probe_enabled: probe,
            probe_model: None,
            rules: vec![gateway_core::account::AccountErrorRule {
                id: "r1".into(),
                name: "规则".into(),
                conditions: vec![gateway_core::account::AccountErrorCondition {
                    field: gateway_core::account::AccountErrorField::Code,
                    operator: gateway_core::account::AccountErrorOperator::Equals,
                    values: vec![Some("shared".into())],
                    ignore_case: false,
                }],
            }],
        }
    };
    let shared_facts = gateway_core::account::AccountErrorFacts {
        provider: "openai",
        status: None,
        code: Some("shared"),
        error_type: None,
        message: None,
    };
    let runtime = runtime_store(&repository, connection, &namespace);

    // 更长 duration 胜出（即使不开启探测）
    let policy_duration = gateway_core::account::AccountErrorProtection {
        enabled: true,
        groups: vec![
            make_group("short", "短组", 300, true),
            make_group("long", "长组", 900, false),
        ],
    };
    repository
        .publish_protection_policy(
            &policy_duration,
            gateway_core::routing::ConfigRevision::new(1).unwrap(),
        )
        .await
        .unwrap();
    let id1 = ProviderAccountId::new("acct_tie_duration").unwrap();
    let g1 = protection_guard(&repository, &id1, 1, &policy_duration, 1).await;
    assert!(
        repository
            .record_protection_failure(&g1, &policy_duration.matching_groups(shared_facts))
            .await
            .unwrap()
    );
    let f1 = runtime
        .active_freezes()
        .await
        .unwrap()
        .remove(id1.as_str())
        .unwrap();
    assert_eq!(f1.group_id.as_deref(), Some("long"));
    assert_eq!(f1.duration_seconds, Some(900));
    assert!(!f1.requires_probe);

    // 相同 duration 时 probe_enabled == true 胜出
    let policy_probe = gateway_core::account::AccountErrorProtection {
        enabled: true,
        groups: vec![
            make_group("no-probe", "无探测", 600, false),
            make_group("with-probe", "有探测", 600, true),
        ],
    };
    repository
        .publish_protection_policy(
            &policy_probe,
            gateway_core::routing::ConfigRevision::new(2).unwrap(),
        )
        .await
        .unwrap();
    let id2 = ProviderAccountId::new("acct_tie_probe").unwrap();
    let g2 = protection_guard(&repository, &id2, 1, &policy_probe, 2).await;
    assert!(
        repository
            .record_protection_failure(&g2, &policy_probe.matching_groups(shared_facts))
            .await
            .unwrap()
    );
    let f2 = runtime
        .active_freezes()
        .await
        .unwrap()
        .remove(id2.as_str())
        .unwrap();
    assert_eq!(f2.group_id.as_deref(), Some("with-probe"));
    assert!(f2.requires_probe);
}
