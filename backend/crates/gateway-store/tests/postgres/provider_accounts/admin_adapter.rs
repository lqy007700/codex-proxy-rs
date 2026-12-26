//! 验证管理账号查询的容量投影、分页筛选与授权提交

use super::*;

#[tokio::test]
async fn account_existence_does_not_require_capacity_settings() {
    let Some(database) = TestDatabase::create("account_existence").await else {
        return;
    };
    let repository = PgProviderAccountRepository::new(database.pool.clone());
    repository
        .insert_provider_account(account("acct_exists", "user-exists"))
        .await
        .unwrap();
    sqlx::query("delete from runtime_settings")
        .execute(&database.pool)
        .await
        .unwrap();
    let store = admin_account_store(&database.pool);
    assert!(store.account_exists("acct_exists").await.unwrap());
    assert!(!store.account_exists("acct_missing").await.unwrap());
    database.close().await;
}

#[tokio::test]
async fn account_capacity_should_resolve_limits_for_list_and_detail() {
    let Some(database) = TestDatabase::create("account_capacity").await else {
        return;
    };
    let repository = PgProviderAccountRepository::new(database.pool.clone());
    let store = admin_account_store(&database.pool);
    let mut limited = account("acct_override", "user-override");
    limited.concurrency_limit = gateway_core::account::AccountConcurrencyLimit::new(3);
    for record in [account("acct_inherited", "user-inherited"), limited] {
        repository.insert_provider_account(record).await.unwrap();
    }
    for default_limit in [10_i64, 0] {
        sqlx::query("update runtime_settings set max_concurrent_per_account = $1 where id = 1")
            .bind(default_limit)
            .execute(&database.pool)
            .await
            .unwrap();
        for counts in [
            None,
            Some(BTreeMap::from([("acct_override".to_owned(), 2)])),
        ] {
            let runtime = AccountRuntimeSnapshot {
                protection_rules: std::collections::BTreeMap::new(),
                in_flight: counts,
                ..Default::default()
            };
            let page = store
                .list_accounts(
                    AccountListQuery {
                        page: 1,
                        page_size: PageSize::new(20).unwrap(),
                        provider_kind: None,
                        group_filter: None,
                        search: None,
                        status: None,
                        sort: None,
                    },
                    runtime.clone(),
                )
                .await
                .unwrap();
            assert_eq!(page.items.len(), 2);
            for item in page.items {
                let inherited = item.account.id == "acct_inherited";
                let expected_limit = if inherited {
                    (default_limit > 0).then_some(10)
                } else {
                    Some(3)
                };
                assert_eq!(item.capacity.total_slots, expected_limit);
                assert_eq!(
                    item.capacity.used_slots,
                    runtime
                        .in_flight
                        .as_ref()
                        .map(|_| if inherited { 0 } else { 2 })
                );
                let detail = store
                    .load_account(&item.account.id, runtime.clone())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(detail.capacity, item.capacity);
            }
        }
    }
    database.close().await;
}

#[tokio::test]
async fn account_search_preserves_identity_fields_with_literal_substrings() {
    let Some(database) = TestDatabase::create("account_contains_search").await else {
        return;
    };
    let repository = PgProviderAccountRepository::new(database.pool.clone());
    let mut record = account("acct_searchable", "upstream-user-needle");
    record.name = r"Team\Ops_100%".to_owned();
    record.email = Some("maker@example.invalid".to_owned());
    record.upstream_account_id = Some("upstream-account-marker".to_owned());
    repository.insert_provider_account(record).await.unwrap();
    let mut other = account("acct_other", "user-other");
    other.email = None;
    repository.insert_provider_account(other).await.unwrap();
    let store = admin_account_store(&database.pool);
    for (search, expected) in [
        ("ma", 1),
        ("ak", 1),
        ("EXAMPLE", 1),
        ("invalid", 1),
        (r"\OPS_", 1),
        ("_100%", 1),
        ("%", 1),
        (r"\", 1),
        ("searchable", 1),
        ("user-needle", 1),
        ("account-marker", 1),
        ("Ops_100_", 0),
        ("missing", 0),
    ] {
        let page = store
            .list_accounts(
                AccountListQuery {
                    page: 1,
                    page_size: PageSize::new(10).unwrap(),
                    provider_kind: None,
                    group_filter: None,
                    search: Some(search.to_owned()),
                    status: None,
                    sort: None,
                },
                Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(page.total, expected, "search: {search}");
        assert_eq!(page.items.len() as u64, expected, "search: {search}");
        if expected == 1 {
            assert_eq!(page.items[0].account.id, "acct_searchable");
        }
    }
    database.close().await;
}

#[tokio::test]
async fn provider_filter_applies_before_pagination_even_on_an_empty_page() {
    let Some(database) = TestDatabase::create("account_provider_filters").await else {
        return;
    };
    let repository = PgProviderAccountRepository::new(database.pool.clone());
    for (index, provider) in ["openai", "xai", "xai"].into_iter().enumerate() {
        let mut record = account(
            &format!("acct_filter_{index}"),
            &format!("user-filter-{index}"),
        );
        record.provider_kind = provider.into();
        repository.insert_provider_account(record).await.unwrap();
    }
    let query = AccountListQuery {
        page: 2,
        page_size: PageSize::new(1).unwrap(),
        provider_kind: Some(ProviderKind::new("openai").unwrap()),
        group_filter: None,
        search: None,
        status: None,
        sort: None,
    };
    let store = admin_account_store(&database.pool);
    let page = store
        .list_accounts(query.clone(), Default::default())
        .await
        .unwrap();
    assert!(page.items.is_empty());
    let literal = store
        .list_accounts(
            AccountListQuery {
                page: 1,
                provider_kind: Some(ProviderKind::new("all").unwrap()),
                ..query.clone()
            },
            Default::default(),
        )
        .await
        .unwrap();
    assert!(literal.items.is_empty());
    assert_eq!(literal.total, 0);
    sqlx::query("delete from provider_accounts")
        .execute(&database.pool)
        .await
        .unwrap();
    let empty = store
        .list_accounts(query, Default::default())
        .await
        .unwrap();
    assert!(empty.items.is_empty());
    assert_eq!(empty.total, 0);
    database.close().await;
}

pub(super) fn credential(id: &str, user: &str) -> PreparedCredentialCreate {
    PreparedCredentialCreate {
        account_id: ProviderAccountId::new(id).unwrap(),
        provider_kind: ProviderKind::new("openai").unwrap(),
        name: "login account".into(),
        email: None,
        upstream_user_id: Some(user.into()),
        upstream_account_id: None,
        plan_type: None,
        authentication_kind: "oauth".into(),
        provider_material: ProviderDocument::new(OpaqueProviderData::new(
            json!({"access_token":"test-only"})
                .as_object()
                .unwrap()
                .clone(),
        )),
        has_refresh_token: false,
        access_token_expires_at: None,
        next_refresh_at: None,
        enabled: true,
        credential_state: CredentialState::Ready,
        credential_observed_at: Utc::now(),
        outbound_proxy: None,
        model_access: None,
    }
}

pub(super) fn command(
    credential: PreparedCredentialCreate,
) -> (AuthorizationCommit, MutationContext) {
    let context = MutationContext {
        actor: MutationActor::System,
        request_id: "authorization-account".into(),
    };
    (
        AuthorizationCommit {
            key: gateway_admin::model::provider_credentials::AuthorizationReceiptKey::new(
                ProviderKind::new("openai").unwrap(),
                &uuid::Uuid::new_v4().to_string(),
                &context,
            )
            .unwrap(),
            settings: None,
            pending: PendingAuthorizationMutation::new(
                ProviderKind::new("openai").unwrap(),
                AuthorizationMutationTarget::Create {
                    name: "login".into(),
                },
                AuthorizationOwnerBinding::from_context(&context),
            ),
            credential: AuthorizationCredentialCommit::Create(Box::new(credential)),
        },
        context,
    )
}

#[tokio::test]
async fn authorization_returns_authoritative_account_id_and_revision() {
    let Some(database) = TestDatabase::create("authorization_account").await else {
        return;
    };
    let store = admin_account_store(&database.pool);
    let (first, context) = command(credential("acct_existing", "user-one"));
    store.commit_authorization(first, &context).await.unwrap();
    let (authorization, context) = command(credential("acct_candidate", "user-one"));
    let result = store
        .commit_authorization(authorization, &context)
        .await
        .unwrap()
        .result;
    assert_eq!(result.account_id.as_str(), "acct_existing");
    assert_eq!(result.credential_revision.unwrap().get(), 2);
    assert_eq!(
        result.config_revision.get(),
        current_revision(&database.pool).await as u64
    );
    let accounts: i64 = sqlx::query_scalar("select count(*) from provider_accounts")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(accounts, 1);
    let audit: i64 =
        sqlx::query_scalar("select count(*) from admin_audit_events where action = 'authorize'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(audit, 2, "两次授权各写入一次审计");
    database.close().await;
}

#[tokio::test]
async fn authorization_conflict_preserves_accounts_revision_and_audit() {
    let Some(database) = TestDatabase::create("authorization_conflict").await else {
        return;
    };
    let store = admin_account_store(&database.pool);
    let (seed, context) = command(credential("acct_existing", "user-one"));
    store.commit_authorization(seed, &context).await.unwrap();
    let before = current_revision(&database.pool).await;
    let (authorization, context) = command(credential("acct_existing", "different-user"));
    assert!(
        store
            .commit_authorization(authorization, &context)
            .await
            .is_err()
    );
    let accounts: Vec<String> = sqlx::query_scalar("select id from provider_accounts order by id")
        .fetch_all(&database.pool)
        .await
        .unwrap();
    assert_eq!(accounts, ["acct_existing"]);
    assert_eq!(current_revision(&database.pool).await, before);
    let audit: i64 =
        sqlx::query_scalar("select count(*) from admin_audit_events where action = 'authorize'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(audit, 1);
    database.close().await;
}

#[tokio::test]
async fn reset_credit_automation_persists_pending_checks_cas_and_follows_account_lifecycle() {
    use gateway_admin::{
        model::reset_credit_automation::*,
        ports::reset_credit_automation::ResetCreditAutomationStore as _,
    };
    let Some(database) = TestDatabase::create("reset_credit_automation").await else {
        return;
    };
    let repository = PgProviderAccountRepository::new(database.pool.clone());
    repository
        .insert_provider_account(account("acct_automation", "user-automation"))
        .await
        .unwrap();
    let store = admin_account_store(&database.pool);
    let now = Utc::now();
    let mut record = ResetCreditAutomation {
        account_id: "acct_automation".into(),
        enabled: true,
        revision: 0,
        next_run_at: now + TimeDelta::hours(2),
        state: ResetCreditAutomationState {
            next_discovery_at: now + TimeDelta::days(1),
            credits: vec![],
            pending: Some(PendingResetCredit {
                credit: PlannedResetCredit {
                    id: "card_1".into(),
                    expires_at: now + TimeDelta::minutes(5),
                },
                redeem_request_id: uuid::Uuid::new_v4().to_string(),
            }),
            retry_at: Some(now + TimeDelta::seconds(30)),
            failures: 1,
            last_result: Some("pending".into()),
            weekly_recovery: None,
        },
    };
    let context = MutationContext {
        actor: MutationActor::System,
        request_id: "automation-test".into(),
    };
    record.revision = store
        .save_reset_credit_automation(&record, Some(&context))
        .await
        .unwrap();
    let loaded = store
        .reset_credit_automation(&record.account_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.state, record.state);
    use gateway_store::postgres::{PgRuntimeSettingsRepository, RuntimeSettingsRepository as _};
    let settings = PgRuntimeSettingsRepository::new(database.pool.clone());
    assert_eq!(
        settings
            .load_runtime_settings()
            .await
            .unwrap()
            .values
            .reset_credit_lead_minutes,
        10
    );
    let mut update = super::super::runtime_settings::settings_with_margin(3600);
    settings
        .update_runtime_settings(update.clone())
        .await
        .unwrap();
    assert_eq!(
        store
            .reset_credit_automation(&record.account_id)
            .await
            .unwrap()
            .unwrap(),
        loaded,
        "unrelated settings must not replan"
    );
    update.values.reset_credit_lead_minutes = 20;
    settings.update_runtime_settings(update).await.unwrap();
    let replanned = store
        .reset_credit_automation(&record.account_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        replanned.state, record.state,
        "replan preserves pending idempotency key"
    );
    assert!(replanned.revision > record.revision);
    assert!(replanned.next_run_at <= Utc::now());
    record = replanned;

    assert_eq!(
        store
            .due_reset_credit_automations(now + TimeDelta::seconds(1), 1)
            .await
            .unwrap(),
        [record.account_id.clone()]
    );
    repository
        .update_provider_account(profile(&record.account_id, "updated profile"))
        .await
        .unwrap();
    repository
        .set_provider_account_enabled(&record.account_id, false)
        .await
        .unwrap();
    assert_eq!(
        store
            .reset_credit_automation(&record.account_id)
            .await
            .unwrap()
            .unwrap(),
        record,
        "account edits preserve the automation plan"
    );
    assert!(
        store
            .due_reset_credit_automations(now + TimeDelta::seconds(1), 10)
            .await
            .unwrap()
            .is_empty()
    );
    repository
        .set_provider_account_enabled(&record.account_id, true)
        .await
        .unwrap();
    let stale = record.clone();
    record.enabled = false;
    record.revision = store
        .save_reset_credit_automation(&record, None)
        .await
        .unwrap();
    assert_eq!(
        store
            .save_reset_credit_automation(&stale, None)
            .await
            .unwrap_err()
            .kind(),
        gateway_admin::ports::store::AdminStoreErrorKind::Conflict
    );
    assert!(
        store
            .due_reset_credit_automations(now + TimeDelta::seconds(1), 10)
            .await
            .unwrap()
            .is_empty()
    );
    sqlx::query("delete from provider_accounts where id = $1")
        .bind(&record.account_id)
        .execute(&database.pool)
        .await
        .unwrap();
    assert!(
        store
            .reset_credit_automation(&record.account_id)
            .await
            .unwrap()
            .is_none()
    );
    database.close().await;
}

#[tokio::test]
async fn model_test_history_keeps_ten_completed_runs_per_account() {
    use gateway_admin::model::accounts::{
        AccountModelTest, AccountModelTestDetail, AccountModelTestImage, AccountModelTestKind,
        AccountModelTestOutcome,
    };
    let Some(database) = TestDatabase::create("account_model_test_history").await else {
        return;
    };
    let repository = PgProviderAccountRepository::new(database.pool.clone());
    for id in ["acct_test_a", "acct_test_b"] {
        repository
            .insert_provider_account(account(id, id))
            .await
            .unwrap();
    }
    let store = admin_account_store(&database.pool);
    let make = |account_id: &str, index: i64| AccountModelTestDetail {
        summary: AccountModelTest {
            id: uuid::Uuid::now_v7(),
            account_id: account_id.to_owned(),
            account_name: account_id.to_owned(),
            model_id: "upstream-model".to_owned(),
            kind: AccountModelTestKind::Image,
            started_at: Utc::now() + TimeDelta::seconds(index),
            finished_at: None,
            failed: false,
        },
        prompt: format!("prompt {index}"),
        error: None,
        text: None,
        has_image: false,
    };
    let oldest = make("acct_test_a", 0);
    let other = make("acct_test_b", 0);
    for detail in [&oldest, &other] {
        store.begin_model_test(detail).await.unwrap();
        store
            .finish_model_test(
                detail.summary.id,
                &detail.summary.account_id,
                AccountModelTestOutcome::Image(AccountModelTestImage {
                    content_type: "image/png",
                    bytes: vec![1, 2, 3],
                }),
                10,
            )
            .await
            .unwrap();
    }
    for index in 1..10 {
        let record = make("acct_test_a", index);
        store.begin_model_test(&record).await.unwrap();
        store
            .finish_model_test(
                record.summary.id,
                "acct_test_a",
                AccountModelTestOutcome::Text("answer\0with a zero byte".to_owned()),
                10,
            )
            .await
            .unwrap();
    }
    let running = make("acct_test_a", 10);
    store.begin_model_test(&running).await.unwrap();
    let duplicate = store.begin_model_test(&make("acct_test_a", 11)).await;
    assert!(duplicate.is_err());
    assert_eq!(
        store
            .list_model_tests(Some("acct_test_a"), 0, 20)
            .await
            .unwrap()
            .1,
        11
    );
    assert!(
        store
            .model_test_detail(running.summary.id)
            .await
            .unwrap()
            .unwrap()
            .summary
            .finished_at
            .is_none()
    );

    store
        .finish_model_test(
            running.summary.id,
            "acct_test_a",
            AccountModelTestOutcome::Failed("rate limited".to_owned()),
            10,
        )
        .await
        .unwrap();

    let (entries, total) = store
        .list_model_tests(Some("acct_test_a"), 0, 20)
        .await
        .unwrap();
    assert_eq!(total, 10);
    assert_eq!(entries[0].id, running.summary.id);
    assert!(entries[0].failed);
    assert_eq!(
        store
            .model_test_detail(entries[1].id)
            .await
            .unwrap()
            .unwrap()
            .text
            .as_deref(),
        Some("answer\0with a zero byte")
    );
    assert!(
        store
            .model_test_image(oldest.summary.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .model_test_image(other.summary.id)
            .await
            .unwrap()
            .unwrap()
            .1,
        vec![1, 2, 3]
    );
    database.close().await;
}

#[tokio::test]
async fn accounts_sort_by_group_names_case_insensitively_across_pages() {
    let Some(database) = TestDatabase::create("account_group_name_sort").await else {
        return;
    };
    let repository = PgProviderAccountRepository::new(database.pool.clone());
    for id in ["z", "y", "x", "a", "b"] {
        repository
            .insert_provider_account(account(id, id))
            .await
            .unwrap();
    }
    // 分组 ID 与名称顺序相反，z 同时属于两个分组，b 未分组
    let alpha = format!("grp_{}", "2".repeat(32));
    let beta = format!("grp_{}", "1".repeat(32));
    sqlx::query(
        "insert into account_groups (id, name, color, enabled, created_at, updated_at)
         values ($1, 'alpha', '#2563EBFF', true, now(), now()),
                ($2, 'Beta', '#16A34AFF', false, now(), now())",
    )
    .bind(&alpha)
    .bind(&beta)
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into account_group_accounts (account_group_id, provider_account_id, created_at)
         values ($1, 'z', now()), ($2, 'z', now()), ($1, 'y', now()),
                ($1, 'x', now()), ($2, 'a', now())",
    )
    .bind(&alpha)
    .bind(&beta)
    .execute(&database.pool)
    .await
    .unwrap();

    let store = admin_account_store(&database.pool);
    for (direction, expected) in [
        (SortDirection::Asc, ["b", "x", "y", "z", "a"]),
        (SortDirection::Desc, ["a", "z", "y", "x", "b"]),
    ] {
        let mut actual = Vec::new();
        for page in 1..=3 {
            let result = store
                .list_accounts(
                    AccountListQuery {
                        page,
                        page_size: PageSize::new(2).unwrap(),
                        provider_kind: None,
                        group_filter: None,
                        search: None,
                        status: None,
                        sort: Some(AccountSort {
                            field: AccountSortField::Groups,
                            direction,
                        }),
                    },
                    Default::default(),
                )
                .await
                .unwrap();
            assert_eq!(result.total, 5);
            actual.extend(result.items.into_iter().map(|item| item.account.id));
        }
        assert_eq!(actual, expected, "{direction:?}");
    }
    database.close().await;
}
