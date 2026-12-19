//! 验证真实 PostgreSQL 亲和日志的幂等、并发终态、事务回滚及保留期

use chrono::{Duration, Utc};
use gateway_admin::{
    model::{MutationActor, MutationContext, affinity::*},
    ports::affinity::AffinityJournalStore as _,
};
use gateway_core::{
    policy::CallerIdentity,
    provider_ports::{ProviderSessionObservation, SessionBindingDirective},
};
use gateway_store::postgres::PgAffinityJournal;

#[tokio::test]
async fn token_configuration_survives_without_redis_and_obeys_scope_revision_and_audit() {
    use gateway_core::policy::{NewApiTokenAffinityConfig, NewApiTokenIdentity};
    use gateway_store::postgres::{PgRuntimeSnapshotRepository, RuntimeSnapshotRepository};
    let Some(database) = super::TestDatabase::create("newapi_affinity_config").await else {
        return;
    };
    let journal = PgAffinityJournal::new(database.pool.clone());
    assert_eq!(
        journal.newapi_affinity(None).await.unwrap().default,
        NewApiTokenAffinityConfig::default()
    );
    let identity = NewApiTokenIdentity {
        source_id: uuid::Uuid::new_v4().to_string(),
        user_id: "11".into(),
        token_id: "22".into(),
    };
    journal
        .save_source(
            &context(),
            IdentitySource {
                id: identity.source_id.clone(),
                name: "source".into(),
                enabled: true,
            },
        )
        .await
        .unwrap();
    sqlx::query("insert into client_api_keys(id,name,key,created_at,updated_at,identity_policy_json) values('key_fixture','fixture','synthetic-affinity-key',now(),now(),$1)")
        .bind(serde_json::json!({"mode":"newApi","sourceId":identity.source_id,"allowUnidentified":false})).execute(&database.pool).await.unwrap();
    for id in ["acct_a", "acct_b"] {
        sqlx::query("insert into provider_accounts(id,provider_kind,name,authentication_kind,provider_credentials_json,has_refresh_token,credential_observed_at,created_at,updated_at) values($1,'openai',$1,'oauth','{}',false,now(),now(),now())").bind(id).execute(&database.pool).await.unwrap();
    }
    let default_update = NewApiAffinityUpdate {
        identity: None,
        client_key_id: None,
        config: Some(NewApiTokenAffinityConfig {
            enabled: true,
            request_limit: 50,
            initial_account: Some("acct_a".into()),
            target_account: Some("acct_b".into()),
            allow_failure_fallback: true,
        }),
    };
    journal
        .save_newapi_affinity(&context(), &default_update)
        .await
        .unwrap();
    sqlx::query("insert into account_groups(id,name,enabled,created_at,updated_at,color) values('grp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','scope',true,now(),now(),'#123456FF')").execute(&database.pool).await.unwrap();
    sqlx::query("insert into account_group_accounts(account_group_id,provider_account_id,created_at) values('grp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','acct_a',now())").execute(&database.pool).await.unwrap();
    sqlx::query("insert into client_api_key_groups(client_api_key_id,account_group_id,created_at) values('key_fixture','grp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',now())").execute(&database.pool).await.unwrap();
    let mut update = NewApiAffinityUpdate {
        identity: Some(identity.clone()),
        client_key_id: Some("key_fixture".into()),
        config: Some(NewApiTokenAffinityConfig {
            enabled: true,
            request_limit: 3,
            initial_account: Some("acct_b".into()),
            target_account: Some("acct_b".into()),
            allow_failure_fallback: true,
        }),
    };
    let mut missing_key = update.clone();
    missing_key.client_key_id = None;
    missing_key.config.as_mut().unwrap().target_account = None;
    missing_key.config.as_mut().unwrap().enabled = false;
    assert!(
        journal
            .save_newapi_affinity(&context(), &missing_key)
            .await
            .is_err()
    );
    assert!(
        journal
            .save_newapi_affinity(&context(), &update)
            .await
            .is_err()
    );
    update.config.as_mut().unwrap().target_account = Some("acct_a".into());
    assert!(
        journal
            .save_newapi_affinity(&context(), &update)
            .await
            .is_err()
    );
    update.config.as_mut().unwrap().initial_account = Some("acct_a".into());
    let before = PgRuntimeSnapshotRepository::new(database.pool.clone())
        .load_runtime_snapshot()
        .await
        .unwrap();
    let revision = journal
        .save_newapi_affinity(&context(), &update)
        .await
        .unwrap();
    let view = journal.newapi_affinity(Some(&identity)).await.unwrap();
    assert_eq!(view.default, default_update.config.unwrap());
    assert_eq!(view.override_config, update.config);
    let snapshot = PgRuntimeSnapshotRepository::new(database.pool.clone())
        .load_runtime_snapshot()
        .await
        .unwrap();
    assert!(snapshot.config_revision.get() > before.config_revision.get());
    assert_eq!(snapshot.config_revision.get(), revision.get());
    assert_eq!(snapshot.newapi_default, view.default);
    assert_eq!(
        snapshot.newapi_overrides.get(&identity),
        update.config.as_ref()
    );
    assert!(!before.newapi_overrides.contains_key(&identity));

    update.config.as_mut().unwrap().allow_failure_fallback = false;
    journal
        .save_newapi_affinity(&context(), &update)
        .await
        .unwrap();
    let view = journal.newapi_affinity(Some(&identity)).await.unwrap();
    assert_eq!(view.override_config, update.config);
    let snapshot = PgRuntimeSnapshotRepository::new(database.pool.clone())
        .load_runtime_snapshot()
        .await
        .unwrap();
    assert!(snapshot.newapi_default.allow_failure_fallback);
    assert_eq!(
        snapshot.newapi_overrides.get(&identity),
        update.config.as_ref()
    );

    let bad_actor = MutationContext {
        actor: MutationActor::AdminSession {
            admin_user_id: "missing-admin".into(),
        },
        request_id: "bad-audit".into(),
    };
    update.config = None;
    assert!(
        journal
            .save_newapi_affinity(&bad_actor, &update)
            .await
            .is_err()
    );
    assert!(
        journal
            .newapi_affinity(Some(&identity))
            .await
            .unwrap()
            .override_config
            .is_some()
    );
    journal
        .save_newapi_affinity(&context(), &update)
        .await
        .unwrap();
    assert!(
        journal
            .newapi_affinity(Some(&identity))
            .await
            .unwrap()
            .override_config
            .is_none()
    );
    database.close().await;
}

#[tokio::test]
async fn permanent_binding_checks_scope_compare_and_swap_and_preserves_deleted_account() {
    use gateway_core::policy::NewApiTokenIdentity;
    let Some(database) = super::TestDatabase::create("permanent_affinity").await else {
        return;
    };
    let journal = PgAffinityJournal::new(database.pool.clone());
    let identity = NewApiTokenIdentity {
        source_id: uuid::Uuid::new_v4().to_string(),
        user_id: "11".into(),
        token_id: "22".into(),
    };
    journal
        .save_source(
            &context(),
            IdentitySource {
                id: identity.source_id.clone(),
                name: "source".into(),
                enabled: true,
            },
        )
        .await
        .unwrap();
    sqlx::query("insert into client_api_keys(id,name,key,created_at,updated_at,identity_policy_json) values('key_fixture','fixture','synthetic-permanent-key',now(),now(),$1)")
        .bind(serde_json::json!({"mode":"newApi","sourceId":identity.source_id,"allowUnidentified":false})).execute(&database.pool).await.unwrap();
    sqlx::query("insert into provider_accounts(id,provider_kind,name,authentication_kind,provider_credentials_json,has_refresh_token,credential_observed_at,created_at,updated_at) values('acct_a','openai','account','oauth','{}',false,now(),now(),now())").execute(&database.pool).await.unwrap();
    let mut update = PermanentAffinityUpdate {
        identity: identity.clone(),
        client_key_id: Some("wrong".into()),
        account_id: Some("acct_a".into()),
        expected_account_id: None,
    };
    assert!(
        journal
            .save_permanent_binding(&context(), &update)
            .await
            .is_err()
    );
    update.client_key_id = Some("key_fixture".into());
    journal
        .save_permanent_binding(&context(), &update)
        .await
        .unwrap();
    assert!(
        journal
            .save_permanent_binding(&context(), &update)
            .await
            .is_err()
    );
    assert!(
        journal
            .save_newapi_affinity(
                &context(),
                &NewApiAffinityUpdate {
                    identity: Some(identity.clone()),
                    client_key_id: None,
                    config: None
                }
            )
            .await
            .is_err()
    );
    sqlx::query("delete from provider_accounts where id='acct_a'")
        .execute(&database.pool)
        .await
        .unwrap();
    use gateway_store::postgres::{PgRuntimeSnapshotRepository, RuntimeSnapshotRepository};
    let snapshots = PgRuntimeSnapshotRepository::new(database.pool.clone());
    let previous = snapshots.load_runtime_snapshot().await.unwrap();
    assert_eq!(previous.newapi_permanent[&identity].as_str(), "acct_a");
    let items = journal.permanent_bindings().await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].account_name, None);
    assert!(!items[0].account_enabled);
    update.account_id = None;
    update.expected_account_id = Some("acct_a".into());
    journal
        .save_permanent_binding(&context(), &update)
        .await
        .unwrap();
    assert!(
        journal
            .permanent_account(&identity)
            .await
            .unwrap()
            .is_none()
    );
    let next = snapshots.load_runtime_snapshot().await.unwrap();
    assert!(next.config_revision.get() > previous.config_revision.get());
    assert!(!next.newapi_permanent.contains_key(&identity));
    database.close().await;
}

fn context() -> MutationContext {
    MutationContext {
        actor: MutationActor::System,
        request_id: "affinity-fixture".into(),
    }
}
fn plan() -> AffinityPlan {
    let now = Utc::now();
    AffinityPlan {
        operation_id: uuid::Uuid::new_v4().to_string(),
        directive: SessionBindingDirective::Clear,
        created_at: now,
        expires_at: now + Duration::minutes(15),
        items: vec![AffinityPlanItem {
            session: AffinitySession {
                reference: "synthetic-session".into(),
                provider: "openai".into(),
                observation: ProviderSessionObservation {
                    token_name: None,
                    binding_scope: Default::default(),
                    caller: CallerIdentity::Direct {
                        key_id: "key_fixture".into(),
                    },
                    client_key_id: "key_fixture".into(),
                    request_id: "req_fixture".into(),
                    actual_account_id: "acct_a".into(),
                },
                account_id: "acct_a".into(),
                revision: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                directive: None,
                first_observed_at: now,
                last_admission_at: now,
                expires_at: now + Duration::hours(1),
                active: false,
                manual_target: false,
            },
            next_revision: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            rejection: None,
        }],
    }
}
fn result(status: &str) -> AffinityItemResult {
    AffinityItemResult {
        provider: "openai".into(),
        reference: "synthetic-session".into(),
        status: status.into(),
        message: status.into(),
        audit_recorded: false,
    }
}

#[tokio::test]
async fn journal_replays_plan_rejects_id_collision_and_commits_terminal_result_with_one_audit() {
    let Some(database) = super::TestDatabase::create("affinity_journal").await else {
        return;
    };
    let journal = PgAffinityJournal::new(database.pool.clone());
    let plan = plan();
    journal.create_plan(&context(), plan.clone()).await.unwrap();
    journal.create_plan(&context(), plan.clone()).await.unwrap();
    let mut collision = plan.clone();
    collision.directive = SessionBindingDirective::Reassign;
    assert!(journal.create_plan(&context(), collision).await.is_err());
    let count: i64 = sqlx::query_scalar("select count(*) from admin_audit_events")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let applied = result("applied");
    let failed = result("failed");
    let actor = context();
    let (one, two) = tokio::join!(
        journal.record_result(&actor, &plan.operation_id, &applied),
        journal.record_result(&actor, &plan.operation_id, &failed)
    );
    assert!(one.unwrap().audit_recorded);
    two.unwrap();
    assert_eq!(
        journal
            .operation(&plan.operation_id)
            .await
            .unwrap()
            .unwrap()
            .results["openai:synthetic-session"]
            .status,
        "applied"
    );
    let before: i64 = sqlx::query_scalar("select count(*) from admin_audit_events")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    let replay = journal
        .record_result(&context(), &plan.operation_id, &result("rejected"))
        .await
        .unwrap();
    assert_eq!(replay.status, "applied");
    let after: i64 = sqlx::query_scalar("select count(*) from admin_audit_events")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(before, after);
    database.close().await;
}

#[tokio::test]
async fn journal_rolls_back_result_on_audit_failure_and_reaps_only_expired_operation_plans() {
    let Some(database) = super::TestDatabase::create("affinity_audit_rollback").await else {
        return;
    };
    let journal = PgAffinityJournal::new(database.pool.clone());
    let active = plan();
    journal
        .create_plan(&context(), active.clone())
        .await
        .unwrap();
    // 真实外键失败证明日志与结果在同一事务内提交
    let invalid_actor = MutationContext {
        actor: MutationActor::AdminSession {
            admin_user_id: "missing-admin".into(),
        },
        request_id: "invalid-audit".into(),
    };
    assert!(
        journal
            .record_result(&invalid_actor, &active.operation_id, &result("applied"))
            .await
            .is_err()
    );
    assert!(
        journal
            .operation(&active.operation_id)
            .await
            .unwrap()
            .unwrap()
            .results
            .is_empty()
    );
    let mut stale = plan();
    stale.expires_at = Utc::now() - Duration::days(31);
    journal
        .create_plan(&context(), stale.clone())
        .await
        .unwrap();
    journal.create_plan(&context(), plan()).await.unwrap();
    assert!(
        journal
            .operation(&stale.operation_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        journal
            .operation(&active.operation_id)
            .await
            .unwrap()
            .is_some()
    );
    database.close().await;
}

#[tokio::test]
async fn target_validation_obeys_key_group_source_and_account_state() {
    let Some(database) = super::TestDatabase::create("affinity_eligibility").await else {
        return;
    };
    let journal = PgAffinityJournal::new(database.pool.clone());
    sqlx::query("insert into client_api_keys(id,name,key,created_at,updated_at) values('key_fixture','fixture','synthetic-affinity-key',now(),now())").execute(&database.pool).await.unwrap();
    for id in ["acct_a", "acct_b"] {
        sqlx::query("insert into provider_accounts(id,provider_kind,name,authentication_kind,provider_credentials_json,has_refresh_token,credential_observed_at,created_at,updated_at) values($1,'openai',$1,'oauth','{}',false,now(),now(),now())").bind(id).execute(&database.pool).await.unwrap();
    }
    let session = plan().items.remove(0).session;
    assert!(
        journal
            .eligible_target(&session, Some("acct_b"))
            .await
            .unwrap()
    );
    assert!(journal.eligible_target(&session, None).await.unwrap());
    for sql in [
        "update provider_accounts set enabled=false where id='acct_b'",
        "update provider_accounts set enabled=true,credential_state='invalid' where id='acct_b'",
        "update provider_accounts set credential_state='ready',scheduling_role='fallback' where id='acct_b'",
    ] {
        sqlx::query(sql).execute(&database.pool).await.unwrap();
        assert!(
            !journal
                .eligible_target(&session, Some("acct_b"))
                .await
                .unwrap()
        );
    }
    sqlx::query("update provider_accounts set scheduling_role='regular' where id='acct_b'")
        .execute(&database.pool)
        .await
        .unwrap();
    sqlx::query("insert into account_groups(id,name,enabled,created_at,updated_at,color) values('grp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','scope',true,now(),now(),'#123456FF')").execute(&database.pool).await.unwrap();
    sqlx::query("insert into account_group_accounts(account_group_id,provider_account_id,created_at) values('grp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','acct_a',now())").execute(&database.pool).await.unwrap();
    sqlx::query("insert into client_api_key_groups(client_api_key_id,account_group_id,created_at) values('key_fixture','grp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',now())").execute(&database.pool).await.unwrap();
    assert!(
        !journal
            .eligible_target(&session, Some("acct_b"))
            .await
            .unwrap()
    );
    assert!(
        journal
            .eligible_target(&session, Some("acct_a"))
            .await
            .unwrap()
    );
    let source = IdentitySource {
        id: uuid::Uuid::new_v4().to_string(),
        name: "fixture".into(),
        enabled: true,
    };
    journal
        .save_source(&context(), source.clone())
        .await
        .unwrap();
    let mut proxy_session = session;
    proxy_session.observation.caller = CallerIdentity::NewApi {
        source_id: source.id.clone(),
        user_id: "1".into(),
        token_id: "11".into(),
    };
    sqlx::query("update client_api_keys set identity_policy_json=$1 where id='key_fixture'")
        .bind(serde_json::json!({"mode":"newApi","sourceId":source.id,"allowUnidentified":false}))
        .execute(&database.pool)
        .await
        .unwrap();
    assert!(
        journal
            .eligible_target(&proxy_session, Some("acct_a"))
            .await
            .unwrap()
    );
    journal
        .save_source(
            &context(),
            IdentitySource {
                enabled: false,
                ..source
            },
        )
        .await
        .unwrap();
    assert!(
        !journal
            .eligible_target(&proxy_session, Some("acct_a"))
            .await
            .unwrap()
    );
    database.close().await;
}
