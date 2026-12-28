//! 验证会话绑定的并发认领、版本比较、过期和存储损坏边界

use std::time::Duration;

use gateway_core::account::ProviderAccountId;
use gateway_core::provider_ports::{ProviderSessionAffinityKey, ProviderSessionAffinityPort};
use gateway_core::routing::ProviderKind;
use gateway_store::redis::RedisProviderSessionAffinityRepository;
use redis::aio::ConnectionManager;
use uuid::Uuid;

#[tokio::test]
async fn concurrent_claims_admit_exactly_one_account() {
    let Some((repo, mut connection, namespace)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let key = ProviderSessionAffinityKey::try_new("secret-session").unwrap();
    let first = ProviderAccountId::new("acct_first").unwrap();
    let second = ProviderAccountId::new("acct_second").unwrap();
    let (a, b) = tokio::join!(
        repo.compare_and_bind(&provider, &key, None, &first, Duration::from_secs(60)),
        repo.compare_and_bind(&provider, &key, None, &second, Duration::from_secs(60))
    );
    let winners = [a.unwrap(), b.unwrap()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(winners.len(), 1);
    assert_eq!(
        repo.load(&provider, &key).await.unwrap().as_ref(),
        winners.first()
    );
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{namespace}:*"))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(keys.len(), 1);
    assert!(!keys[0].contains("secret-session"));
    let ttl: i64 = redis::cmd("PTTL")
        .arg(&keys[0])
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!((1..=60_000).contains(&ttl));
}

#[tokio::test]
async fn stale_revision_cannot_overwrite_an_account_that_returned_to_the_session() {
    let Some((repo, _, _)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let key = ProviderSessionAffinityKey::try_new("aba-session").unwrap();
    let a = ProviderAccountId::new("acct_a").unwrap();
    let b = ProviderAccountId::new("acct_b").unwrap();
    let ttl = Duration::from_secs(60);
    let first = repo
        .compare_and_bind(&provider, &key, None, &a, ttl)
        .await
        .unwrap()
        .unwrap();
    let second = repo
        .compare_and_bind(&provider, &key, Some(&first), &b, ttl)
        .await
        .unwrap()
        .unwrap();
    let third = repo
        .compare_and_bind(&provider, &key, Some(&second), &a, ttl)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(first.revision(), third.revision());
    assert!(
        repo.compare_and_bind(&provider, &key, Some(&first), &b, ttl)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(repo.load(&provider, &key).await.unwrap(), Some(third));
}

#[tokio::test]
async fn renewal_preserves_revision_but_expiration_requires_fresh_claim() {
    let Some((repo, mut connection, namespace)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let key = ProviderSessionAffinityKey::try_new("expired-session").unwrap();
    let a = ProviderAccountId::new("acct_a").unwrap();
    let ttl = Duration::from_secs(60);
    let first = repo
        .compare_and_bind(&provider, &key, None, &a, ttl)
        .await
        .unwrap()
        .unwrap();
    let renewed = repo
        .compare_and_bind(&provider, &key, Some(&first), &a, ttl)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, renewed);
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{namespace}:*"))
        .query_async(&mut connection)
        .await
        .unwrap();
    let _: bool = redis::cmd("PEXPIRE")
        .arg(&keys[0])
        .arg(0)
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(
        repo.compare_and_bind(&provider, &key, Some(&first), &a, ttl)
            .await
            .unwrap()
            .is_none()
    );
    assert!(repo.load(&provider, &key).await.unwrap().is_none());
    let fresh = repo
        .compare_and_bind(&provider, &key, None, &a, ttl)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(first.revision(), fresh.revision());
}

#[tokio::test]
async fn damaged_binding_is_an_error_and_cannot_be_claimed_as_absent() {
    let Some((repo, mut connection, namespace)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let key = ProviderSessionAffinityKey::try_new("damaged-session").unwrap();
    let a = ProviderAccountId::new("acct_a").unwrap();
    let ttl = Duration::from_secs(60);
    repo.compare_and_bind(&provider, &key, None, &a, ttl)
        .await
        .unwrap()
        .unwrap();
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{namespace}:*"))
        .query_async(&mut connection)
        .await
        .unwrap();
    let _: () = redis::cmd("SET")
        .arg(&keys[0])
        .arg("invalid-binding")
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(repo.load(&provider, &key).await.is_err());
    assert!(
        repo.compare_and_bind(&provider, &key, None, &a, ttl)
            .await
            .unwrap()
            .is_none()
    );
}

async fn affinity_repository() -> Option<(
    RedisProviderSessionAffinityRepository,
    ConnectionManager,
    String,
)> {
    let redis_url = crate::support::test_env("CPR_TEST_REDIS_URL")?;
    let connection = redis::Client::open(redis_url)
        .unwrap()
        .get_connection_manager()
        .await
        .unwrap();
    let namespace = format!("gateway-store-affinity-test-{}", Uuid::new_v4());
    let repository =
        RedisProviderSessionAffinityRepository::new(connection.clone(), &namespace).unwrap();
    Some((repository, connection, namespace))
}

#[tokio::test]
async fn token_request_count_claims_and_cursor_are_atomic_and_expire() {
    use gateway_core::policy::ClientApiKeyId;
    use gateway_core::provider_ports::{ProviderSessionClaim, ProviderTokenRequestAdmission};
    let Some((repo, _, _)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let token = ProviderSessionAffinityKey::try_new("token-count").unwrap();
    let session = ProviderSessionAffinityKey::try_new("token-session").unwrap();
    let client = ClientApiKeyId::new("count-key").unwrap();
    let account = ProviderAccountId::new("acct_a").unwrap();
    let ttl = Duration::from_millis(300);
    let initial = repo
        .load_token_request_state(&provider, &token, "request-1")
        .await
        .unwrap();
    let claims = [
        ProviderSessionClaim {
            key: &token,
            expected: None,
            account: &account,
            ttl,
        },
        ProviderSessionClaim {
            key: &session,
            expected: None,
            account: &account,
            ttl,
        },
    ];
    let make = || ProviderTokenRequestAdmission {
        token_key: &token,
        request_id: "request-1",
        expected: initial.clone(),
        next_count: Some(1),
        eligible: true,
        round: "test-round",
        latched: false,
        switched: false,
        preserve_token_directive: false,
        ttl,
        claims: &claims,
        cursor: Some((&client, 0)),
    };
    let (one, two) = tokio::join!(
        repo.admit_token_request(&provider, make()),
        repo.admit_token_request(&provider, make())
    );
    assert_ne!(one.unwrap(), two.unwrap());
    assert_eq!(
        repo.round_robin_cursor(&provider, &client).await.unwrap(),
        1
    );
    let state = repo
        .load_token_request_state(&provider, &token, "request-1")
        .await
        .unwrap();
    assert_eq!((state.count, state.switched), (Some(1), Some(false)));
    let token_binding = repo.load(&provider, &token).await.unwrap().unwrap();
    let session_binding = repo.load(&provider, &session).await.unwrap().unwrap();
    assert!(
        repo.token_rule_active(&provider, &token, &token_binding, "test-round")
            .await
            .unwrap()
    );
    let retry_claims = [
        ProviderSessionClaim {
            key: &token,
            expected: Some(&token_binding),
            account: &account,
            ttl,
        },
        ProviderSessionClaim {
            key: &session,
            expected: Some(&session_binding),
            account: &account,
            ttl,
        },
    ];
    assert!(
        repo.admit_token_request(
            &provider,
            ProviderTokenRequestAdmission {
                token_key: &token,
                request_id: "request-1",
                expected: state.clone(),
                next_count: Some(1),
                eligible: true,
                round: "test-round",
                latched: false,
                switched: false,
                preserve_token_directive: false,
                ttl,
                claims: &retry_claims,
                cursor: None,
            }
        )
        .await
        .unwrap()
    );
    assert_eq!(
        repo.load_token_request_state(&provider, &token, "request-2")
            .await
            .unwrap()
            .count,
        Some(1)
    );
    let next_state = repo
        .load_token_request_state(&provider, &token, "request-2")
        .await
        .unwrap();
    let other = ProviderAccountId::new("acct_b").unwrap();
    repo.compare_and_bind(&provider, &session, Some(&session_binding), &other, ttl)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !repo
            .admit_token_request(
                &provider,
                ProviderTokenRequestAdmission {
                    token_key: &token,
                    request_id: "request-2",
                    expected: next_state.clone(),
                    next_count: Some(2),
                    eligible: true,
                    round: "test-round",
                    latched: true,
                    switched: true,
                    preserve_token_directive: false,
                    ttl,
                    claims: &retry_claims,
                    cursor: Some((&client, 1)),
                }
            )
            .await
            .unwrap()
    );
    assert_eq!(
        repo.load_token_request_state(&provider, &token, "request-2")
            .await
            .unwrap(),
        next_state
    );
    assert_eq!(
        repo.round_robin_cursor(&provider, &client).await.unwrap(),
        1
    );
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert!(repo.load(&provider, &token).await.unwrap().is_none());
    let expired = repo
        .load_token_request_state(&provider, &token, "request-2")
        .await
        .unwrap();
    assert_eq!((expired.count, expired.switched), (None, None));
}

#[tokio::test]
async fn turn_alias_cannot_be_reassigned_and_follows_session_migration() {
    let Some((repo, _, _)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let turn = ProviderSessionAffinityKey::try_new("client-turn").unwrap();
    let session = ProviderSessionAffinityKey::try_new("client-session").unwrap();
    let other = ProviderSessionAffinityKey::try_new("other-session").unwrap();
    let a = ProviderAccountId::new("acct_a").unwrap();
    let b = ProviderAccountId::new("acct_b").unwrap();
    let ttl = Duration::from_secs(60);
    let alias = gateway_core::provider_ports::ProviderSessionAlias {
        root_session_key: None,
        session_key: session.clone(),
        follow_only: true,
    };
    let other_alias = gateway_core::provider_ports::ProviderSessionAlias {
        root_session_key: None,
        session_key: other,
        follow_only: true,
    };
    assert!(
        repo.bind_alias(&provider, &turn, &alias, ttl)
            .await
            .unwrap()
    );
    assert!(
        !repo
            .bind_alias(&provider, &turn, &other_alias, ttl)
            .await
            .unwrap()
    );
    let different_role = gateway_core::provider_ports::ProviderSessionAlias {
        root_session_key: None,
        session_key: session.clone(),
        follow_only: false,
    };
    assert!(
        !repo
            .bind_alias(&provider, &turn, &different_role, ttl)
            .await
            .unwrap()
    );
    let first = repo
        .compare_and_bind(&provider, &session, None, &a, ttl)
        .await
        .unwrap()
        .unwrap();
    repo.compare_and_bind(&provider, &session, Some(&first), &b, ttl)
        .await
        .unwrap()
        .unwrap();
    let target = repo.load_alias(&provider, &turn).await.unwrap().unwrap();
    assert!(target.follow_only);
    assert_eq!(
        repo.load(&provider, &target.session_key)
            .await
            .unwrap()
            .unwrap()
            .account_id(),
        &b
    );
}

#[tokio::test]
async fn child_turn_alias_preserves_root_identity_without_allowing_reassignment() {
    let Some((repo, _, _)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let turn = ProviderSessionAffinityKey::try_new("child-turn").unwrap();
    let alias = gateway_core::provider_ports::ProviderSessionAlias {
        session_key: ProviderSessionAffinityKey::try_new("child-session").unwrap(),
        root_session_key: Some(ProviderSessionAffinityKey::try_new("root-session").unwrap()),
        follow_only: false,
    };
    let ttl = Duration::from_secs(60);
    assert!(
        repo.bind_alias(&provider, &turn, &alias, ttl)
            .await
            .unwrap()
    );
    assert_eq!(
        repo.load_alias(&provider, &turn).await.unwrap(),
        Some(alias.clone())
    );
    let changed = gateway_core::provider_ports::ProviderSessionAlias {
        root_session_key: Some(ProviderSessionAffinityKey::try_new("other-root").unwrap()),
        ..alias
    };
    assert!(
        !repo
            .bind_alias(&provider, &turn, &changed, ttl)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn binding_and_turn_alias_can_renew_beyond_one_day_and_shorten_without_scanning() {
    let Some((repo, mut connection, namespace)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let session = ProviderSessionAffinityKey::try_new("long-session").unwrap();
    let turn = ProviderSessionAffinityKey::try_new("long-turn").unwrap();
    let account = ProviderAccountId::new("acct_long").unwrap();
    let alias = gateway_core::provider_ports::ProviderSessionAlias {
        session_key: session.clone(),
        root_session_key: None,
        follow_only: false,
    };
    let mut binding = None;
    for hours in [24, 168, 720, 1] {
        let ttl = Duration::from_secs(hours * 3600);
        binding = repo
            .compare_and_bind(&provider, &session, binding.as_ref(), &account, ttl)
            .await
            .unwrap();
        assert!(binding.is_some());
        assert!(
            repo.bind_alias(&provider, &turn, &alias, ttl)
                .await
                .unwrap()
        );
        let keys: Vec<String> = redis::cmd("KEYS")
            .arg(format!("{namespace}:*"))
            .query_async(&mut connection)
            .await
            .unwrap();
        assert_eq!(keys.len(), 2);
        for key in keys {
            let remaining: u64 = redis::cmd("PTTL")
                .arg(key)
                .query_async(&mut connection)
                .await
                .unwrap();
            let expected = hours * 3600 * 1000;
            assert!(
                (expected - 5000..=expected).contains(&remaining),
                "{remaining} vs {expected}"
            );
        }
    }
    for ttl in [Duration::ZERO, Duration::from_secs(721 * 3600)] {
        assert!(
            repo.compare_and_bind(&provider, &session, binding.as_ref(), &account, ttl)
                .await
                .is_err()
        );
        assert!(
            repo.bind_alias(&provider, &turn, &alias, ttl)
                .await
                .is_err()
        );
    }
    assert_eq!(repo.load(&provider, &session).await.unwrap(), binding);
}

#[tokio::test]
async fn resource_confirmation_preserves_admission_ttl_and_cannot_revive_old_state() {
    use gateway_core::provider_ports::ResourceUpdate::*;
    let Some((repo, mut connection, namespace)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let key = ProviderSessionAffinityKey::try_new("private-file-ref").unwrap();
    let peer = RedisProviderSessionAffinityRepository::new(connection.clone(), &namespace).unwrap();
    let before = b"unconfirmed";
    let after = b"confirmed";
    let ttl = Duration::from_hours(2);
    assert!(
        repo.resources()
            .update_resource(&provider, &key, Create { value: before, ttl })
            .await
            .unwrap()
    );
    let remote = peer.resources();
    assert_eq!(
        remote
            .load_resource(&provider, &key)
            .await
            .unwrap()
            .unwrap(),
        before
    );
    assert!(
        !remote
            .update_resource(
                &provider,
                &key,
                Create {
                    value: b"unrelated",
                    ttl
                }
            )
            .await
            .unwrap()
    );
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{namespace}:*"))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(keys.len(), 1);
    assert!(!keys[0].contains("private-file-ref"));
    let changed = Duration::from_hours(9);
    assert!(
        remote
            .update_resource(
                &provider,
                &key,
                Touch {
                    expected: before,
                    ttl: changed
                }
            )
            .await
            .unwrap()
    );
    assert!(
        remote
            .update_resource(
                &provider,
                &key,
                Replace {
                    expected: before,
                    value: after
                }
            )
            .await
            .unwrap()
    );
    assert!(
        !remote
            .update_resource(
                &provider,
                &key,
                Touch {
                    expected: before,
                    ttl
                }
            )
            .await
            .unwrap()
    );
    let ms: u64 = redis::cmd("PTTL")
        .arg(&keys[0])
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!((32_390_000..=32_400_000).contains(&ms));
    assert_eq!(
        repo.resources()
            .load_resource(&provider, &key)
            .await
            .unwrap()
            .unwrap(),
        after
    );
    redis::cmd("PEXPIRE")
        .arg(&keys[0])
        .arg(0)
        .query_async::<()>(&mut connection)
        .await
        .unwrap();
    assert!(
        !remote
            .update_resource(
                &provider,
                &key,
                Replace {
                    expected: after,
                    value: before
                }
            )
            .await
            .unwrap()
    );
    assert!(
        remote
            .load_resource(&provider, &key)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn resource_lease_is_exclusive_across_instances_and_fences_stale_releases() {
    use gateway_core::provider_ports::ResourceUpdate::*;
    let Some((repo, mut connection, namespace)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let key = ProviderSessionAffinityKey::try_new("live-call-ref").unwrap();
    let peer = RedisProviderSessionAffinityRepository::new(connection.clone(), &namespace).unwrap();
    let (a, b) = (repo.resources(), peer.resources());
    let expected = b"session-v1";
    let ttl = Duration::from_hours(6);
    let lease = Duration::from_secs(30);
    assert!(
        a.update_resource(
            &provider,
            &key,
            Create {
                value: expected,
                ttl
            }
        )
        .await
        .unwrap()
    );
    let (first, second) = tokio::join!(
        a.update_resource(
            &provider,
            &key,
            Claim {
                expected,
                token: "a",
                ttl,
                lease
            }
        ),
        b.update_resource(
            &provider,
            &key,
            Claim {
                expected,
                token: "b",
                ttl,
                lease
            }
        )
    );
    let won = first.unwrap();
    assert_ne!(won, second.unwrap());
    let token = if won { "a" } else { "b" };
    assert!(
        a.update_resource(
            &provider,
            &key,
            Renew {
                expected,
                token,
                ttl,
                lease
            }
        )
        .await
        .unwrap()
    );
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{namespace}:*:lease"))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(keys.len(), 1);
    redis::cmd("PEXPIRE")
        .arg(&keys[0])
        .arg(0)
        .query_async::<()>(&mut connection)
        .await
        .unwrap();
    assert!(
        b.update_resource(
            &provider,
            &key,
            Claim {
                expected,
                token: "reconnected",
                ttl,
                lease
            }
        )
        .await
        .unwrap()
    );
    assert!(
        !a.update_resource(
            &provider,
            &key,
            Release {
                expected,
                token,
                ttl
            }
        )
        .await
        .unwrap()
    );
    assert!(
        !a.update_resource(
            &provider,
            &key,
            Renew {
                expected,
                token,
                ttl,
                lease
            }
        )
        .await
        .unwrap()
    );
    assert!(
        b.update_resource(
            &provider,
            &key,
            Release {
                expected,
                token: "reconnected",
                ttl
            }
        )
        .await
        .unwrap()
    );
    assert!(
        a.update_resource(
            &provider,
            &key,
            Claim {
                expected,
                token: "active",
                ttl,
                lease
            }
        )
        .await
        .unwrap()
    );
    assert!(
        b.update_resource(&provider, &key, Remove { expected })
            .await
            .unwrap()
    );
    assert!(
        !a.update_resource(
            &provider,
            &key,
            Renew {
                expected,
                token: "active",
                ttl,
                lease
            }
        )
        .await
        .unwrap()
    );
    assert!(
        b.update_resource(
            &provider,
            &key,
            Create {
                value: b"session-v2",
                ttl
            }
        )
        .await
        .unwrap()
    );
    assert!(
        !a.update_resource(&provider, &key, Remove { expected })
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn resource_replacement_changes_lifetime_only_for_the_expected_snapshot() {
    use gateway_core::provider_ports::ResourceUpdate::{Create, ReplaceWithTtl};
    let Some((repo, mut connection, namespace)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let key = ProviderSessionAffinityKey::try_new("expiring-resource").unwrap();
    let store = repo.resources();
    let write = |update| store.update_resource(&provider, &key, update);
    assert!(
        write(Create {
            value: b"before",
            ttl: Duration::from_hours(1)
        })
        .await
        .unwrap()
    );
    assert!(
        write(ReplaceWithTtl {
            expected: b"before",
            value: b"current",
            ttl: Duration::from_secs(90)
        })
        .await
        .unwrap()
    );
    assert!(
        !write(ReplaceWithTtl {
            expected: b"before",
            value: b"late",
            ttl: Duration::from_hours(1)
        })
        .await
        .unwrap()
    );
    assert_eq!(
        store.load_resource(&provider, &key).await.unwrap().unwrap(),
        b"current"
    );
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{namespace}:*"))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(keys.len(), 1);
    let ttl: i64 = redis::cmd("PTTL")
        .arg(&keys[0])
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!((85_000..=90_000).contains(&ttl));
}

#[tokio::test]
async fn management_directives_are_versioned_idempotent_and_preserve_remaining_ttl() {
    use gateway_admin::{model::affinity::*, ports::affinity::AffinityBindingStore as _};
    use gateway_core::{
        policy::{CallerIdentity, ClientApiKeyId},
        provider_ports::{ProviderSessionObservation, SessionBindingDirective},
    };
    let Some((repo, _, _)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    for directive in [
        SessionBindingDirective::Clear,
        SessionBindingDirective::Reassign,
        SessionBindingDirective::Target {
            account_id: "acct_new".into(),
        },
    ] {
        let key = ProviderSessionAffinityKey::try_new(Uuid::new_v4().to_string()).unwrap();
        let account = ProviderAccountId::new("acct_old").unwrap();
        let old = repo
            .compare_and_bind(&provider, &key, None, &account, Duration::from_secs(60))
            .await
            .unwrap()
            .unwrap();
        repo.observe(
            &provider,
            &key,
            ProviderSessionObservation {
                token_name: None,
                binding_scope: Default::default(),
                caller: CallerIdentity::direct(&ClientApiKeyId::new("key_a").unwrap()),
                client_key_id: "key_a".into(),
                request_id: "req_observed".into(),
                actual_account_id: "acct_temporary".into(),
            },
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        let session = repo
            .session("openai", key.expose_to_store())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(session.account_id, "acct_old");
        assert_eq!(session.observation.actual_account_id, "acct_temporary");
        let item = AffinityPlanItem {
            session: session.clone(),
            next_revision: Uuid::new_v4().simple().to_string(),
            rejection: None,
        };
        let plan = AffinityPlan {
            operation_id: Uuid::new_v4().to_string(),
            directive: directive.clone(),
            items: vec![item.clone()],
            created_at: chrono::Utc::now(),
            expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
        };
        let applied = repo.apply(&plan, &item, None).await.unwrap();
        assert_eq!(applied.status, "applied");
        let pending = repo.load(&provider, &key).await.unwrap().unwrap();
        assert_eq!(pending.directive(), Some(&directive));
        assert_ne!(pending.revision(), old.revision());
        assert!(
            repo.compare_and_bind(
                &provider,
                &key,
                Some(&old),
                &account,
                Duration::from_secs(60)
            )
            .await
            .unwrap()
            .is_none(),
            "in-flight old admission cannot resurrect binding"
        );
        let after = repo
            .session("openai", key.expose_to_store())
            .await
            .unwrap()
            .unwrap();
        assert!(after.expires_at <= session.expires_at + chrono::Duration::milliseconds(20));
        let selected = ProviderAccountId::new("acct_new").unwrap();
        let consumed = repo
            .compare_and_bind(
                &provider,
                &key,
                Some(&pending),
                &selected,
                Duration::from_secs(60),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(consumed.directive().is_none());
        assert_ne!(consumed.revision(), pending.revision());
        assert_eq!(
            repo.apply(&plan, &item, Some("eligibility revoked after mutation"))
                .await
                .unwrap()
                .status,
            "applied"
        );
        assert_eq!(repo.load(&provider, &key).await.unwrap(), Some(consumed));
        assert_eq!(
            repo.receipt(&plan, &item).await.unwrap().unwrap().status,
            "applied"
        );
        let conflict_plan = AffinityPlan {
            operation_id: Uuid::new_v4().to_string(),
            ..plan.clone()
        };
        assert_eq!(
            repo.apply(&conflict_plan, &item, None)
                .await
                .unwrap()
                .status,
            "conflict"
        );
        let expired = AffinityPlan {
            operation_id: Uuid::new_v4().to_string(),
            expires_at: chrono::Utc::now() - chrono::Duration::seconds(1),
            ..plan
        };
        assert_eq!(
            repo.apply(&expired, &item, None).await.unwrap().status,
            "rejected"
        );
    }
    let page = repo
        .list(&AffinityQuery {
            request_id: Some("req_observed".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(page.items.len(), 3);
    assert_eq!(page.coverage, "observedOnly");
    assert!(
        repo.list(&AffinityQuery {
            user_id: Some("1".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .items
        .is_empty()
    );
}

#[tokio::test]
async fn missing_affinity_index_or_metadata_is_unavailable_and_unidentified_is_not_indexed() {
    use gateway_admin::{
        model::affinity::AffinityQuery, ports::affinity::AffinityBindingStore as _,
    };
    use gateway_core::{policy::CallerIdentity, provider_ports::ProviderSessionObservation};
    let Some((repo, mut connection, namespace)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let key = ProviderSessionAffinityKey::try_new("index-state").unwrap();
    repo.compare_and_bind(
        &provider,
        &key,
        None,
        &ProviderAccountId::new("acct_a").unwrap(),
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    let mut observation = ProviderSessionObservation {
        token_name: None,
        binding_scope: Default::default(),
        caller: CallerIdentity::Unidentified {
            request_id: "probe".into(),
        },
        client_key_id: "key_a".into(),
        request_id: "request".into(),
        actual_account_id: "acct_a".into(),
    };
    repo.observe(
        &provider,
        &key,
        observation.clone(),
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    assert!(
        repo.list(&AffinityQuery::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    observation.caller = CallerIdentity::NewApi {
        source_id: "source".into(),
        user_id: "1".into(),
        token_id: "2".into(),
    };
    repo.observe(&provider, &key, observation, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(
        repo.list(&AffinityQuery::default())
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    redis::cmd("DEL")
        .arg(format!("{namespace}:scheduler:affinity-index"))
        .query_async::<i64>(&mut connection)
        .await
        .unwrap();
    assert!(repo.list(&AffinityQuery::default()).await.is_err());
    let metadata: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{namespace}:scheduler:session-binding:*:metadata"))
        .query_async(&mut connection)
        .await
        .unwrap();
    redis::cmd("DEL")
        .arg(metadata)
        .query_async::<i64>(&mut connection)
        .await
        .unwrap();
    assert!(repo.session("openai", key.expose_to_store()).await.is_err());
}

#[tokio::test]
async fn token_primary_and_session_observations_are_independently_filterable() {
    use gateway_admin::{
        model::affinity::AffinityQuery, ports::affinity::AffinityBindingStore as _,
    };
    use gateway_core::{
        policy::CallerIdentity,
        provider_ports::{ProviderAffinityScope, ProviderSessionObservation},
    };
    let Some((repo, _, _)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    for (name, scope) in [
        ("token", ProviderAffinityScope::Token),
        ("session", ProviderAffinityScope::Session),
    ] {
        let key = ProviderSessionAffinityKey::try_new(name).unwrap();
        repo.compare_and_bind(
            &provider,
            &key,
            None,
            &ProviderAccountId::new("acct_primary").unwrap(),
            Duration::from_secs(60),
        )
        .await
        .unwrap()
        .unwrap();
        repo.observe(
            &provider,
            &key,
            ProviderSessionObservation {
                token_name: None,
                binding_scope: scope,
                caller: CallerIdentity::NewApi {
                    source_id: "source".into(),
                    user_id: "1".into(),
                    token_id: "2".into(),
                },
                client_key_id: "key_shared".into(),
                request_id: "req_spillover".into(),
                actual_account_id: "acct_spillover".into(),
            },
            Duration::from_secs(60),
        )
        .await
        .unwrap();
    }
    for scope in [ProviderAffinityScope::Token, ProviderAffinityScope::Session] {
        let page = repo
            .list(&AffinityQuery {
                binding_scope: Some(scope),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].observation.binding_scope, scope);
        assert_eq!(page.items[0].account_id, "acct_primary");
        assert_eq!(
            page.items[0].observation.actual_account_id,
            "acct_spillover"
        );
    }
}

#[tokio::test]
async fn token_name_sidecar_preserves_names_and_binding_contract_while_ignoring_corruption() {
    use gateway_admin::{
        model::affinity::{AffinityPlan, AffinityPlanItem, AffinitySession},
        ports::affinity::AffinityBindingStore as _,
    };
    use gateway_core::{
        policy::CallerIdentity,
        provider_ports::{
            ProviderAffinityScope, ProviderSessionObservation, SessionBindingDirective,
        },
    };
    let Some((repo, mut connection, namespace)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let key = ProviderSessionAffinityKey::try_new("named-token").unwrap();
    let binding = repo
        .compare_and_bind(
            &provider,
            &key,
            None,
            &ProviderAccountId::new("acct_primary").unwrap(),
            Duration::from_secs(60),
        )
        .await
        .unwrap()
        .unwrap();
    let mut observation = ProviderSessionObservation {
        token_name: Some(" 开发用 Key ".into()),
        binding_scope: ProviderAffinityScope::Token,
        caller: CallerIdentity::NewApi {
            source_id: "source".into(),
            user_id: "1".into(),
            token_id: "2".into(),
        },
        client_key_id: "key_shared".into(),
        request_id: "req_name".into(),
        actual_account_id: "acct_spillover".into(),
    };
    repo.observe(
        &provider,
        &key,
        observation.clone(),
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    let metadata: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{namespace}:scheduler:session-binding:*:metadata"))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(metadata.len(), 1);
    let binding_key = metadata[0].strip_suffix(":metadata").unwrap();
    let name_key = format!("{binding_key}:token-name");
    let session = repo
        .session("openai", key.expose_to_store())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        session.observation.token_name.as_deref(),
        Some("开发用 Key")
    );
    assert_eq!(session.account_id, "acct_primary");
    assert_eq!(session.observation.actual_account_id, "acct_spillover");
    let record: String = redis::cmd("GET")
        .arg(&metadata[0])
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(!record.contains("tokenName"));
    assert!(!record.contains("开发用 Key"));
    // 名称不进入持久化操作快照，旧版本的严格反序列化合同保持不变
    let plan = AffinityPlan {
        operation_id: Uuid::new_v4().to_string(),
        directive: SessionBindingDirective::Clear,
        items: vec![AffinityPlanItem {
            session: session.clone(),
            next_revision: "next".into(),
            rejection: None,
        }],
        created_at: chrono::Utc::now(),
        expires_at: chrono::Utc::now() + chrono::Duration::seconds(60),
    };
    let encoded = serde_json::to_string(&plan).unwrap();
    assert!(!encoded.contains("tokenName"));
    let restored: AffinityPlan = serde_json::from_str(&encoded).unwrap();
    assert_eq!(restored.items[0].session.revision, session.revision);
    assert!(restored.items[0].session.observation.token_name.is_none());
    let restored_session: AffinitySession =
        serde_json::from_value(serde_json::to_value(&session).unwrap()).unwrap();
    assert!(restored_session.observation.token_name.is_none());

    for name in [
        None,
        Some("   ".into()),
        Some("bad\tname".into()),
        Some("x".repeat(257)),
    ] {
        redis::cmd("PEXPIRE")
            .arg(&name_key)
            .arg(1_000)
            .query_async::<i64>(&mut connection)
            .await
            .unwrap();
        observation.token_name = name;
        repo.observe(
            &provider,
            &key,
            observation.clone(),
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        let observed = repo
            .session("openai", key.expose_to_store())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            observed.observation.token_name.as_deref(),
            Some("开发用 Key")
        );
        assert_eq!(
            repo.load(&provider, &key).await.unwrap(),
            Some(binding.clone())
        );
        let name_ttl: i64 = redis::cmd("PTTL")
            .arg(&name_key)
            .query_async(&mut connection)
            .await
            .unwrap();
        let binding_ttl: i64 = redis::cmd("PTTL")
            .arg(binding_key)
            .query_async(&mut connection)
            .await
            .unwrap();
        assert!(name_ttl > 1_000 && name_ttl <= binding_ttl + 20);
    }
    observation.token_name = Some("重命名".into());
    repo.observe(
        &provider,
        &key,
        observation.clone(),
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    assert_eq!(
        repo.session("openai", key.expose_to_store())
            .await
            .unwrap()
            .unwrap()
            .observation
            .token_name
            .as_deref(),
        Some("重命名")
    );
    redis::cmd("SET")
        .arg(&name_key)
        .arg(vec![0xff_u8])
        .query_async::<()>(&mut connection)
        .await
        .unwrap();
    assert!(
        repo.session("openai", key.expose_to_store())
            .await
            .unwrap()
            .unwrap()
            .observation
            .token_name
            .is_none()
    );
    redis::cmd("DEL")
        .arg(&name_key)
        .query_async::<i64>(&mut connection)
        .await
        .unwrap();
    redis::cmd("LPUSH")
        .arg(&name_key)
        .arg("wrong-type")
        .query_async::<i64>(&mut connection)
        .await
        .unwrap();
    observation.token_name = None;
    repo.observe(
        &provider,
        &key,
        observation.clone(),
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    assert!(
        repo.session("openai", key.expose_to_store())
            .await
            .unwrap()
            .unwrap()
            .observation
            .token_name
            .is_none()
    );
    observation.token_name = Some("恢复名称".into());
    repo.observe(
        &provider,
        &key,
        observation.clone(),
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    assert_eq!(
        repo.session("openai", key.expose_to_store())
            .await
            .unwrap()
            .unwrap()
            .observation
            .token_name
            .as_deref(),
        Some("恢复名称")
    );

    observation.caller = CallerIdentity::Direct {
        key_id: "key_shared".into(),
    };
    observation.token_name = Some("伪造名称".into());
    repo.observe(&provider, &key, observation, Duration::from_secs(60))
        .await
        .unwrap();
    assert!(
        repo.session("openai", key.expose_to_store())
            .await
            .unwrap()
            .unwrap()
            .observation
            .token_name
            .is_none()
    );
    assert_eq!(repo.load(&provider, &key).await.unwrap(), Some(binding));
}

#[tokio::test]
async fn round_robin_cursor_and_both_primary_claims_commit_atomically() {
    use gateway_core::policy::ClientApiKeyId;
    use gateway_core::provider_ports::{ProviderRoundRobinAdmission, ProviderSessionClaim};
    let Some((repo, _, _)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let client = ClientApiKeyId::new("round-robin-key").unwrap();
    let other = ClientApiKeyId::new("other-round-robin-key").unwrap();
    let account = ProviderAccountId::new("acct_first").unwrap();
    let session = ProviderSessionAffinityKey::try_new("new-session").unwrap();
    let token = ProviderSessionAffinityKey::try_new("trusted-token").unwrap();
    let ttl = Duration::from_secs(60);
    assert_eq!(
        repo.round_robin_cursor(&provider, &client).await.unwrap(),
        0
    );
    let claims = [
        ProviderSessionClaim {
            key: &session,
            expected: None,
            account: &account,
            ttl,
        },
        ProviderSessionClaim {
            key: &token,
            expected: None,
            account: &account,
            ttl,
        },
    ];
    assert!(
        repo.admit_round_robin(
            &provider,
            ProviderRoundRobinAdmission {
                client_key: &client,
                cursor: 0,
                claims: &claims,
                token_key: None,
            }
        )
        .await
        .unwrap()
    );
    let bound = repo.load(&provider, &session).await.unwrap().unwrap();
    assert_eq!(
        repo.load(&provider, &token)
            .await
            .unwrap()
            .unwrap()
            .account_id(),
        &account
    );
    assert_eq!(
        repo.round_robin_cursor(&provider, &client).await.unwrap(),
        1
    );
    assert_eq!(repo.round_robin_cursor(&provider, &other).await.unwrap(), 0);
    let lost = ProviderSessionAffinityKey::try_new("losing-session").unwrap();
    let lost_claims = [ProviderSessionClaim {
        key: &lost,
        expected: None,
        account: &account,
        ttl,
    }];
    assert!(
        !repo
            .admit_round_robin(
                &provider,
                ProviderRoundRobinAdmission {
                    client_key: &client,
                    cursor: 0,
                    claims: &lost_claims,
                    token_key: None,
                }
            )
            .await
            .unwrap()
    );
    assert!(repo.load(&provider, &lost).await.unwrap().is_none());
    assert!(
        !repo
            .admit_round_robin(
                &provider,
                ProviderRoundRobinAdmission {
                    client_key: &client,
                    cursor: 1,
                    claims: &claims,
                    token_key: None,
                }
            )
            .await
            .unwrap()
    );
    assert_eq!(
        repo.round_robin_cursor(&provider, &client).await.unwrap(),
        1
    );
    assert_eq!(
        repo.load(&provider, &session).await.unwrap().unwrap(),
        bound
    );
    // 普通亲和续期不能推进独立的新会话分配位置
    repo.compare_and_bind(&provider, &session, Some(&bound), &account, ttl)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        repo.round_robin_cursor(&provider, &client).await.unwrap(),
        1
    );
}

#[tokio::test]
async fn concurrent_round_robin_claims_do_not_leave_losing_session_bindings() {
    use gateway_core::policy::ClientApiKeyId;
    use gateway_core::provider_ports::{ProviderRoundRobinAdmission, ProviderSessionClaim};
    let Some((repo, _, _)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let client = ClientApiKeyId::new("shared-round-robin-key").unwrap();
    let account = ProviderAccountId::new("acct_first").unwrap();
    let keys = (0..8)
        .map(|index| ProviderSessionAffinityKey::try_new(format!("session-{index}")).unwrap())
        .collect::<Vec<_>>();
    let outcomes = futures::future::join_all(keys.iter().map(|key| {
        let repo = &repo;
        let provider = &provider;
        let client = &client;
        let account = &account;
        async move {
            let claims = [ProviderSessionClaim {
                key,
                expected: None,
                account,
                ttl: Duration::from_secs(60),
            }];
            repo.admit_round_robin(
                provider,
                ProviderRoundRobinAdmission {
                    client_key: client,
                    cursor: 0,
                    claims: &claims,
                    token_key: None,
                },
            )
            .await
            .unwrap()
        }
    }))
    .await;
    assert_eq!(outcomes.iter().filter(|&&won| won).count(), 1);
    for (key, won) in keys.iter().zip(outcomes) {
        assert_eq!(repo.load(&provider, key).await.unwrap().is_some(), won);
    }
    assert_eq!(
        repo.round_robin_cursor(&provider, &client).await.unwrap(),
        1
    );
}

#[tokio::test]
async fn token_first_claim_records_winner_and_round_robin_preserves_it() {
    use gateway_core::{
        policy::ClientApiKeyId,
        provider_ports::{ProviderRoundRobinAdmission, ProviderSessionClaim},
    };
    let Some((repo, _, _)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let token = ProviderSessionAffinityKey::try_new("token-first-claim").unwrap();
    let a = ProviderAccountId::new("acct_a").unwrap();
    let b = ProviderAccountId::new("acct_b").unwrap();
    let ttl = Duration::from_secs(60);
    let (first, second) = tokio::join!(
        repo.compare_and_bind_token(&provider, &token, None, &a, ttl),
        repo.compare_and_bind_token(&provider, &token, None, &b, ttl),
    );
    let winner = [first.unwrap(), second.unwrap()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(winner.len(), 1);
    let state = repo
        .load_token_request_state(&provider, &token, "first")
        .await
        .unwrap();
    assert_eq!(state.initial_account.as_ref(), Some(winner[0].account_id()));
    assert_eq!(state.round.as_deref(), Some(winner[0].revision()));
    let claims = [ProviderSessionClaim {
        key: &token,
        expected: Some(&winner[0]),
        account: &b,
        ttl,
    }];
    let client = ClientApiKeyId::new("round-token").unwrap();
    assert!(
        repo.admit_round_robin(
            &provider,
            ProviderRoundRobinAdmission {
                client_key: &client,
                cursor: 0,
                claims: &claims,
                token_key: Some(&token),
            }
        )
        .await
        .unwrap()
    );
    let after = repo
        .load_token_request_state(&provider, &token, "after")
        .await
        .unwrap();
    assert_eq!(after.initial_account, state.initial_account);
    assert_eq!(after.round, state.round);
    let fresh = ProviderSessionAffinityKey::try_new("token-round-robin-first").unwrap();
    let fresh_claims = [ProviderSessionClaim {
        key: &fresh,
        expected: None,
        account: &a,
        ttl,
    }];
    assert!(
        repo.admit_round_robin(
            &provider,
            ProviderRoundRobinAdmission {
                client_key: &client,
                cursor: 1,
                claims: &fresh_claims,
                token_key: Some(&fresh),
            }
        )
        .await
        .unwrap()
    );
    let state = repo
        .load_token_request_state(&provider, &fresh, "fresh")
        .await
        .unwrap();
    assert_eq!(state.initial_account, Some(a));
}

#[tokio::test]
async fn token_manual_apply_pauses_only_successful_round_and_fences_stale_admission() {
    use gateway_admin::{model::affinity::*, ports::affinity::AffinityBindingStore as _};
    use gateway_core::{
        policy::CallerIdentity,
        provider_ports::{
            ProviderAffinityScope, ProviderSessionClaim, ProviderSessionObservation,
            ProviderTokenRequestAdmission, SessionBindingDirective,
        },
    };
    let Some((repo, mut connection, namespace)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let token = ProviderSessionAffinityKey::try_new("manual-count-token").unwrap();
    let a = ProviderAccountId::new("acct_a").unwrap();
    let b = ProviderAccountId::new("acct_b").unwrap();
    let ttl = Duration::from_secs(60);
    let old = repo
        .compare_and_bind_token(&provider, &token, None, &a, ttl)
        .await
        .unwrap()
        .unwrap();
    repo.observe(
        &provider,
        &token,
        ProviderSessionObservation {
            token_name: None,
            binding_scope: ProviderAffinityScope::Token,
            caller: CallerIdentity::NewApi {
                source_id: "source".into(),
                user_id: "user".into(),
                token_id: "token".into(),
            },
            client_key_id: "key_a".into(),
            request_id: "req_a".into(),
            actual_account_id: a.as_str().into(),
        },
        ttl,
    )
    .await
    .unwrap();
    let session = repo
        .session("openai", token.expose_to_store())
        .await
        .unwrap()
        .unwrap();
    let item = AffinityPlanItem {
        session,
        next_revision: Uuid::new_v4().simple().to_string(),
        rejection: None,
    };
    let plan = AffinityPlan {
        operation_id: Uuid::new_v4().to_string(),
        directive: SessionBindingDirective::Target {
            account_id: b.as_str().into(),
        },
        items: vec![item.clone()],
        created_at: chrono::Utc::now(),
        expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
    };
    let rejected = AffinityPlan {
        operation_id: Uuid::new_v4().to_string(),
        ..plan.clone()
    };
    assert_eq!(
        repo.apply(&rejected, &item, Some("no"))
            .await
            .unwrap()
            .status,
        "rejected"
    );
    assert!(
        !repo
            .load_token_request_state(&provider, &token, "new")
            .await
            .unwrap()
            .paused
    );
    let before = repo
        .load_token_request_state(&provider, &token, "new")
        .await
        .unwrap();
    assert_eq!(
        repo.apply(&plan, &item, None).await.unwrap().status,
        "applied"
    );
    let paused = repo
        .load_token_request_state(&provider, &token, "new")
        .await
        .unwrap();
    assert!(paused.paused);
    let claims = [ProviderSessionClaim {
        key: &token,
        expected: Some(&old),
        account: &b,
        ttl,
    }];
    assert!(
        !repo
            .admit_token_request(
                &provider,
                ProviderTokenRequestAdmission {
                    token_key: &token,
                    request_id: "new",
                    expected: before,
                    next_count: Some(1),
                    eligible: true,
                    round: "stale-round",
                    latched: true,
                    switched: true,
                    preserve_token_directive: false,
                    ttl,
                    claims: &claims,
                    cursor: None,
                }
            )
            .await
            .unwrap()
    );
    // 指定在管理提交时立即生效，过期的规则准入不能覆盖指定或推进版本
    let assigned = repo.load(&provider, &token).await.unwrap().unwrap();
    assert!(assigned.manual_target());
    assert_eq!(assigned.account_id(), &b);
    assert_eq!(assigned.revision(), item.next_revision);
    assert!(assigned.directive().is_none());
    let renewed = repo
        .compare_and_bind_token(&provider, &token, Some(&assigned), &b, ttl)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(renewed, assigned);
    assert_eq!(
        repo.apply(&plan, &item, None).await.unwrap().status,
        "applied"
    );
    assert!(
        repo.load_token_request_state(&provider, &token, "later")
            .await
            .unwrap()
            .paused
    );
    assert!(
        !repo
            .token_rule_active(
                &provider,
                &token,
                &renewed,
                paused.round.as_deref().unwrap()
            )
            .await
            .unwrap()
    );
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{namespace}:*initial-account"))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(keys.len(), 1);
    // 模拟绑定到期而旧附属键尚未被 Redis 回收
    let initial_key = &keys[0];
    let binding_key = initial_key.strip_suffix(":initial-account").unwrap();
    let _: usize = redis::cmd("DEL")
        .arg(binding_key)
        .query_async(&mut connection)
        .await
        .unwrap();
    let recreated = repo
        .compare_and_bind_token(&provider, &token, None, &a, ttl)
        .await
        .unwrap()
        .unwrap();
    assert!(!recreated.manual_target());
    let fresh = repo
        .load_token_request_state(&provider, &token, "later")
        .await
        .unwrap();
    assert!(!fresh.paused);
    assert_eq!(fresh.initial_account, Some(a));
    assert!(fresh.count.is_none());
    let conflict = AffinityPlan {
        operation_id: Uuid::new_v4().to_string(),
        ..plan.clone()
    };
    assert_eq!(
        repo.apply(&conflict, &item, None).await.unwrap().status,
        "conflict"
    );
    assert_eq!(
        repo.apply(&plan, &item, None).await.unwrap().status,
        "applied"
    );
    assert!(
        !repo
            .load_token_request_state(&provider, &token, "later")
            .await
            .unwrap()
            .paused
    );
}

#[tokio::test]
async fn newapi_token_manual_apply_clear_and_session_guard_work_with_real_redis() {
    use gateway_admin::{model::affinity::*, ports::affinity::AffinityBindingStore as _};
    use gateway_core::{
        policy::CallerIdentity,
        provider_ports::{
            ProviderAffinityScope, ProviderSessionObservation, SessionBindingDirective,
        },
    };
    let Some((repo, _, _)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let caller = CallerIdentity::NewApi {
        source_id: "source".into(),
        user_id: "user".into(),
        token_id: "token".into(),
    };
    let token_key = ProviderSessionAffinityKey::newapi_token_primary(&caller).unwrap();
    let session_key = ProviderSessionAffinityKey::try_new("manual-target-session").unwrap();
    let a = ProviderAccountId::new("acct_a").unwrap();
    let b = ProviderAccountId::new("acct_b").unwrap();
    let ttl = Duration::from_secs(60);
    let initial = repo
        .compare_and_bind_token(&provider, &token_key, None, &a, ttl)
        .await
        .unwrap()
        .unwrap();
    assert!(!initial.manual_target());
    repo.observe(
        &provider,
        &token_key,
        ProviderSessionObservation {
            token_name: None,
            binding_scope: ProviderAffinityScope::Token,
            caller: caller.clone(),
            client_key_id: "key_a".into(),
            request_id: "req_token".into(),
            actual_account_id: a.as_str().into(),
        },
        ttl,
    )
    .await
    .unwrap();
    let session_binding = repo
        .compare_and_bind(&provider, &session_key, None, &a, ttl)
        .await
        .unwrap()
        .unwrap();
    repo.observe(
        &provider,
        &session_key,
        ProviderSessionObservation {
            token_name: None,
            binding_scope: ProviderAffinityScope::Session,
            caller,
            client_key_id: "key_a".into(),
            request_id: "req_session".into(),
            actual_account_id: a.as_str().into(),
        },
        ttl,
    )
    .await
    .unwrap();
    let token_session = repo
        .session("openai", token_key.expose_to_store())
        .await
        .unwrap()
        .unwrap();
    let session = repo
        .session("openai", session_key.expose_to_store())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(session_binding.account_id(), &a);
    let token_item = AffinityPlanItem {
        session: token_session,
        next_revision: Uuid::new_v4().simple().to_string(),
        rejection: None,
    };
    let session_item = AffinityPlanItem {
        session,
        next_revision: Uuid::new_v4().simple().to_string(),
        rejection: None,
    };
    let target_plan = AffinityPlan {
        operation_id: Uuid::new_v4().to_string(),
        directive: SessionBindingDirective::Target {
            account_id: b.as_str().into(),
        },
        items: vec![token_item.clone()],
        created_at: chrono::Utc::now(),
        expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
    };
    assert_eq!(
        repo.apply(&target_plan, &token_item, None)
            .await
            .unwrap()
            .status,
        "applied"
    );
    let manual = repo.load(&provider, &token_key).await.unwrap().unwrap();
    assert!(manual.manual_target());
    assert_eq!(manual.account_id(), &b);
    assert!(manual.directive().is_none());
    assert_ne!(manual.revision(), initial.revision());
    let paused = repo
        .load_token_request_state(&provider, &token_key, "manual")
        .await
        .unwrap();
    assert!(paused.paused);
    let manual_session = repo
        .session("openai", token_key.expose_to_store())
        .await
        .unwrap()
        .unwrap();
    assert!(manual_session.manual_target);
    assert_eq!(manual_session.account_id, "acct_b");
    // 未变动会话保留原绑定，不被 Token 目标批量改写
    assert_eq!(
        repo.load(&provider, &session_key).await.unwrap(),
        Some(session_binding.clone())
    );
    // 手动指定存在时，单会话调整在执行阶段被拒绝且不消耗版本
    let session_plan = AffinityPlan {
        operation_id: Uuid::new_v4().to_string(),
        directive: SessionBindingDirective::Target {
            account_id: b.as_str().into(),
        },
        items: vec![session_item.clone()],
        created_at: chrono::Utc::now(),
        expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
    };
    assert_eq!(
        repo.apply(&session_plan, &session_item, None)
            .await
            .unwrap()
            .status,
        "rejected"
    );
    assert_eq!(
        repo.load(&provider, &session_key).await.unwrap(),
        Some(session_binding.clone())
    );
    // 清除立即撤销手动标志并保留锚点，不改写已有会话
    let cleared_item = AffinityPlanItem {
        session: manual_session,
        next_revision: Uuid::new_v4().simple().to_string(),
        rejection: None,
    };
    assert_eq!(
        repo.apply(
            &AffinityPlan {
                operation_id: Uuid::new_v4().to_string(),
                directive: SessionBindingDirective::Clear,
                items: vec![cleared_item.clone()],
                ..target_plan
            },
            &cleared_item,
            None,
        )
        .await
        .unwrap()
        .status,
        "applied"
    );
    let cleared = repo.load(&provider, &token_key).await.unwrap().unwrap();
    assert!(!cleared.manual_target());
    assert_eq!(cleared.account_id(), &b);
    assert!(cleared.directive().is_none());
    assert_ne!(cleared.revision(), manual.revision());
    assert_eq!(
        repo.load(&provider, &session_key).await.unwrap(),
        Some(session_binding)
    );
    // 已拒绝的操作重试仍返回原回执，取消指定后须重新预览
    assert_eq!(
        repo.apply(&session_plan, &session_item, None)
            .await
            .unwrap()
            .status,
        "rejected"
    );
    let session_plan = AffinityPlan {
        operation_id: Uuid::new_v4().to_string(),
        ..session_plan
    };
    assert_eq!(
        repo.apply(&session_plan, &session_item, None)
            .await
            .unwrap()
            .status,
        "applied"
    );
    let pending = repo.load(&provider, &session_key).await.unwrap().unwrap();
    assert_eq!(
        pending.directive(),
        Some(&SessionBindingDirective::Target {
            account_id: b.as_str().into()
        })
    );
    let consumed = repo
        .compare_and_bind(&provider, &session_key, Some(&pending), &b, ttl)
        .await
        .unwrap()
        .unwrap();
    assert!(consumed.directive().is_none());
    assert!(!consumed.manual_target());
    assert_eq!(consumed.account_id(), &b);

    // 解除永久绑定只能清理同一版本的 Token 轮次，保留各会话的续接归属
    assert!(repo.reset_token_round(&token_item.session).await.is_err());
    let current = repo
        .session("openai", token_key.expose_to_store())
        .await
        .unwrap()
        .unwrap();
    repo.reset_token_round(&current).await.unwrap();
    assert!(repo.load(&provider, &token_key).await.unwrap().is_none());
    assert_eq!(
        repo.load(&provider, &session_key).await.unwrap(),
        Some(consumed)
    );
    let fresh = repo
        .load_token_request_state(&provider, &token_key, "fresh")
        .await
        .unwrap();
    assert!(!fresh.paused);
    assert!(fresh.count.is_none() && fresh.round.is_none() && fresh.initial_account.is_none());
}

#[tokio::test]
async fn legacy_token_target_sets_manual_only_when_target_matches_and_preserves_on_renewal() {
    use gateway_core::provider_ports::{ProviderSessionClaim, SessionBindingDirective};
    let Some((repo, mut connection, namespace)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let token = ProviderSessionAffinityKey::try_new("legacy-target-token").unwrap();
    let a = ProviderAccountId::new("acct_a").unwrap();
    let b = ProviderAccountId::new("acct_b").unwrap();
    let c = ProviderAccountId::new("acct_c").unwrap();
    let ttl = Duration::from_secs(60);
    let initial = repo
        .compare_and_bind_token(&provider, &token, None, &a, ttl)
        .await
        .unwrap()
        .unwrap();
    // 新记录 manualTarget=false 时省略字段，保持旧记录字节 CAS 合同
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{namespace}:*initial-account"))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(keys.len(), 1);
    let binding_key = keys[0].strip_suffix(":initial-account").unwrap();
    let raw: String = redis::cmd("GET")
        .arg(binding_key)
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(!raw.contains("manualTarget"));
    // Redis 逐字节比较版本，按旧版字段顺序构造挂起的目标指令
    let legacy = format!(
        r#"{{"accountId":"acct_a","revision":"{}","directive":{{"action":"target","accountId":"acct_b"}}}}"#,
        initial.revision()
    );
    let _: () = redis::cmd("SET")
        .arg(binding_key)
        .arg(&legacy)
        .query_async(&mut connection)
        .await
        .unwrap();
    let loaded = repo.load(&provider, &token).await.unwrap().unwrap();
    assert!(!loaded.manual_target());
    assert_eq!(
        loaded.directive(),
        Some(&SessionBindingDirective::Target {
            account_id: b.as_str().into(),
        })
    );
    // 未命中目标的消耗不升级为手动指定
    let mismatched = repo
        .compare_and_bind_token(&provider, &token, Some(&loaded), &c, ttl)
        .await
        .unwrap()
        .unwrap();
    assert!(!mismatched.manual_target());
    assert_eq!(mismatched.account_id(), &c);
    assert!(mismatched.directive().is_none());
    // 命中目标的消耗保留手动指定
    let _: () = redis::cmd("SET")
        .arg(binding_key)
        .arg(&legacy)
        .query_async(&mut connection)
        .await
        .unwrap();
    let loaded = repo.load(&provider, &token).await.unwrap().unwrap();
    let consumed = repo
        .compare_and_bind_token(&provider, &token, Some(&loaded), &b, ttl)
        .await
        .unwrap()
        .unwrap();
    assert!(consumed.manual_target());
    assert!(consumed.directive().is_none());
    assert_eq!(consumed.account_id(), &b);
    // 续期保留手动标志与版本
    let renewed = repo
        .compare_and_bind_token(&provider, &token, Some(&consumed), &b, ttl)
        .await
        .unwrap()
        .unwrap();
    assert!(renewed.manual_target());
    assert_eq!(renewed.revision(), consumed.revision());
    // Token 轮询原子提交也保留手动标志
    let claims = [ProviderSessionClaim {
        key: &token,
        expected: Some(&renewed),
        account: &b,
        ttl,
    }];
    assert!(
        repo.admit_round_robin(
            &provider,
            gateway_core::provider_ports::ProviderRoundRobinAdmission {
                client_key: &gateway_core::policy::ClientApiKeyId::new("manual-token").unwrap(),
                cursor: 0,
                claims: &claims,
                token_key: Some(&token),
            },
        )
        .await
        .unwrap()
    );
    let r: String = redis::cmd("GET")
        .arg(binding_key)
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(r.contains("\"manualTarget\":true"));
}

#[tokio::test]
async fn old_token_reassign_stays_one_shot() {
    use gateway_admin::{model::affinity::*, ports::affinity::AffinityBindingStore as _};
    use gateway_core::{
        policy::CallerIdentity,
        provider_ports::{
            ProviderAffinityScope, ProviderSessionObservation, SessionBindingDirective,
        },
    };
    let Some((repo, _, _)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let caller = CallerIdentity::NewApi {
        source_id: "source".into(),
        user_id: "user".into(),
        token_id: "token".into(),
    };
    let token_key = ProviderSessionAffinityKey::newapi_token_primary(&caller).unwrap();
    let a = ProviderAccountId::new("acct_a").unwrap();
    let b = ProviderAccountId::new("acct_b").unwrap();
    let ttl = Duration::from_secs(60);
    let old = repo
        .compare_and_bind_token(&provider, &token_key, None, &a, ttl)
        .await
        .unwrap()
        .unwrap();
    repo.observe(
        &provider,
        &token_key,
        ProviderSessionObservation {
            token_name: None,
            binding_scope: ProviderAffinityScope::Token,
            caller,
            client_key_id: "key_a".into(),
            request_id: "req_reassign".into(),
            actual_account_id: a.as_str().into(),
        },
        ttl,
    )
    .await
    .unwrap();
    let token_session = repo
        .session("openai", token_key.expose_to_store())
        .await
        .unwrap()
        .unwrap();
    let item = AffinityPlanItem {
        session: token_session,
        next_revision: Uuid::new_v4().simple().to_string(),
        rejection: None,
    };
    let reassign = AffinityPlan {
        operation_id: Uuid::new_v4().to_string(),
        directive: SessionBindingDirective::Reassign,
        items: vec![item.clone()],
        created_at: chrono::Utc::now(),
        expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
    };
    assert_eq!(
        repo.apply(&reassign, &item, None).await.unwrap().status,
        "applied"
    );
    let pending = repo.load(&provider, &token_key).await.unwrap().unwrap();
    assert_eq!(
        pending.directive(),
        Some(&SessionBindingDirective::Reassign)
    );
    assert!(!pending.manual_target());
    assert_ne!(pending.revision(), old.revision());
    let consumed = repo
        .compare_and_bind_token(&provider, &token_key, Some(&pending), &b, ttl)
        .await
        .unwrap()
        .unwrap();
    assert!(consumed.directive().is_none());
    assert!(!consumed.manual_target());
}

#[tokio::test]
async fn competing_rule_first_claims_decide_initial_account_and_eligibility_together() {
    use gateway_core::provider_ports::{ProviderSessionClaim, ProviderTokenRequestAdmission};
    let Some((repo, _, _)) = affinity_repository().await else {
        return;
    };
    let provider = ProviderKind::new("openai").unwrap();
    let token = ProviderSessionAffinityKey::try_new("competing-rule-first").unwrap();
    let a = ProviderAccountId::new("acct_a").unwrap();
    let b = ProviderAccountId::new("acct_b").unwrap();
    let ttl = Duration::from_secs(60);
    let expected = repo
        .load_token_request_state(&provider, &token, "same")
        .await
        .unwrap();
    let claims_a = [ProviderSessionClaim {
        key: &token,
        expected: None,
        account: &a,
        ttl,
    }];
    let claims_b = [ProviderSessionClaim {
        key: &token,
        expected: None,
        account: &b,
        ttl,
    }];
    let (won_a, won_b) = tokio::join!(
        repo.admit_token_request(
            &provider,
            ProviderTokenRequestAdmission {
                token_key: &token,
                request_id: "same",
                expected: expected.clone(),
                next_count: Some(1),
                eligible: true,
                round: "round-a",
                latched: false,
                switched: false,
                preserve_token_directive: false,
                ttl,
                claims: &claims_a,
                cursor: None,
            }
        ),
        repo.admit_token_request(
            &provider,
            ProviderTokenRequestAdmission {
                token_key: &token,
                request_id: "same",
                expected,
                next_count: None,
                eligible: false,
                round: "round-b",
                latched: false,
                switched: false,
                preserve_token_directive: false,
                ttl,
                claims: &claims_b,
                cursor: None,
            }
        ),
    );
    let won_a = won_a.unwrap();
    assert_ne!(won_a, won_b.unwrap());
    let binding = repo.load(&provider, &token).await.unwrap().unwrap();
    let state = repo
        .load_token_request_state(&provider, &token, "same")
        .await
        .unwrap();
    assert_eq!(binding.account_id(), if won_a { &a } else { &b });
    assert_eq!(state.initial_account.as_ref(), Some(binding.account_id()));
    assert_eq!(state.eligible, Some(won_a));
    assert_eq!(state.count, won_a.then_some(1));
}
