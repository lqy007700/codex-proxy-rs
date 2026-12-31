//! 验证账号同步用量在汇总、待投影修改和删除之间保持源事实一致

use super::super::drain_analytics;
use super::*;

#[tokio::test]
async fn quota_windows_reconcile_moved_requests_and_pending_deletions_without_waiting_for_worker() {
    let Some(database) = TestDatabase::create("account_window_source_reconciliation").await else {
        return;
    };
    let repository = PgProviderAccountRepository::new(database.pool.clone());
    for id in ["acct_usage_before", "acct_usage_after"] {
        repository
            .insert_provider_account(account(id, id))
            .await
            .unwrap();
    }
    let start = chrono::DateTime::from_timestamp(Utc::now().timestamp().div_euclid(3600) * 3600, 0)
        .unwrap()
        - TimeDelta::hours(2);
    for (id, offset, tokens, cost) in [("usage_stays", 5, 11, "0"), ("usage_moves", 40, 23, "2.5")]
    {
        seed_model_request(
            &database.pool,
            ModelRequestSeed {
                request_id: id,
                account_id: "acct_usage_before",
                provider_kind: "openai",
                model: "old-model",
                total_tokens: tokens,
                cost_amount: cost,
                started_at: start + TimeDelta::minutes(offset),
            },
        )
        .await
        .unwrap();
    }
    sqlx::query("update model_requests set cached_input_tokens=null,reasoning_output_tokens=null where id in ('usage_stays','usage_moves')")
        .execute(&database.pool).await.unwrap();
    drain_analytics(&database.pool).await;
    let windows = [
        AccountUsageWindowQuery {
            models: None,
            account_id: "acct_usage_before".to_owned(),
            key: "old".to_owned(),
            range: TimeRange {
                start,
                end: start + TimeDelta::hours(1),
            },
        },
        AccountUsageWindowQuery {
            models: None,
            account_id: "acct_usage_after".to_owned(),
            key: "new".to_owned(),
            range: TimeRange {
                start: start + TimeDelta::hours(1),
                end: start + TimeDelta::hours(2),
            },
        },
    ];
    let store = admin_account_store(&database.pool);
    let before = store
        .load_account_usage_by_windows(&windows, AccountUsageWindowBasis::CompletedAt)
        .await
        .unwrap();
    let initial = before.iter().find(|usage| usage.key == "old").unwrap();
    assert_eq!(initial.usage.total_tokens, Some(34));
    assert_eq!(initial.usage.cached_input_tokens, None);
    assert_eq!(initial.usage.costs[0].amount.as_str(), "2.5");
    let ranked = store
        .list_accounts(
            AccountListQuery {
                page: 1,
                page_size: PageSize::new(1).unwrap(),
                provider_kind: None,
                group_filter: None,
                search: None,
                status: None,
                sort: Some(AccountSort {
                    field: AccountSortField::Usage,
                    direction: SortDirection::Desc,
                }),
            },
            Default::default(),
        )
        .await
        .unwrap();
    assert_eq!(ranked.items[0].account.id, "acct_usage_before");

    sqlx::query("update model_requests set provider_account_ref='acct_usage_after',upstream_model_id='new-model',total_tokens=null,input_tokens=7,output_tokens=8,cached_input_tokens=0,cost_amount=4.75,started_at=$1,completed_at=$1+interval '1 minute',downstream_committed_at=$1+interval '1 minute',recovery_lease_expires_at=$1+interval '2 minutes' where id='usage_moves'")
        .bind(start+TimeDelta::minutes(70)).execute(&database.pool).await.unwrap();
    let changed = store
        .load_account_usage_by_windows(&windows, AccountUsageWindowBasis::CompletedAt)
        .await
        .unwrap();
    let old = changed.iter().find(|usage| usage.key == "old").unwrap();
    let new = changed.iter().find(|usage| usage.key == "new").unwrap();
    assert_eq!(old.usage.request_count, 1);
    assert_eq!(old.usage.total_tokens, Some(11));
    assert_eq!(old.usage.last_used_at, Some(start + TimeDelta::minutes(5)));
    assert_eq!(
        old.usage.costs[0].amount.as_str(),
        "0",
        "a real zero-cost request retains its currency"
    );
    assert_eq!(new.usage.request_count, 1);
    assert_eq!(
        new.usage.total_tokens,
        Some(15),
        "quota windows retain component fallback for missing provider total"
    );
    assert_eq!(new.usage.cached_input_tokens, Some(0));
    assert_eq!(new.usage.reasoning_output_tokens, None);
    assert_eq!(new.usage.models[0].model, "new-model");
    assert_eq!(new.usage.costs[0].amount.as_str(), "4.75");
    sqlx::query("update runtime_settings set usage_retention_days=$1")
        .bind(i64::from(u32::MAX))
        .execute(&database.pool)
        .await
        .unwrap();
    for field in [AccountSortField::Usage, AccountSortField::LastUsedAt] {
        let ranked = store
            .list_accounts(
                AccountListQuery {
                    page: 1,
                    page_size: PageSize::new(1).unwrap(),
                    provider_kind: None,
                    group_filter: None,
                    search: None,
                    status: None,
                    sort: Some(AccountSort {
                        field,
                        direction: SortDirection::Desc,
                    }),
                },
                Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(ranked.items[0].account.id, "acct_usage_after");
    }

    // 独立源表真值不经过同一汇总代码，防止仅比较两个相同错误的读取分支
    let truth:(i64,i64,String)=sqlx::query_as("select count(*)::bigint,sum(coalesce(total_tokens,input_tokens+output_tokens))::bigint,sum(cost_amount)::text from model_requests where provider_account_ref='acct_usage_after' and completed_at >= $1 and completed_at < $2")
        .bind(windows[1].range.start).bind(windows[1].range.end).fetch_one(&database.pool).await.unwrap();
    assert_eq!(truth.0, new.usage.request_count as i64);
    assert_eq!(truth.1, new.usage.total_tokens.unwrap() as i64);
    assert_eq!(
        truth.2.parse::<gateway_store::DecimalAmount>().unwrap(),
        new.usage.costs[0].amount
    );
    sqlx::query("delete from model_requests where id='usage_stays'")
        .execute(&database.pool)
        .await
        .unwrap();
    let deleted = store
        .load_account_usage_by_windows(&windows, AccountUsageWindowBasis::CompletedAt)
        .await
        .unwrap();
    let old = deleted.iter().find(|usage| usage.key == "old").unwrap();
    assert_eq!(old.usage.request_count, 0);
    assert_eq!(old.usage.last_used_at, None);
    assert!(old.usage.models.is_empty());
    assert!(old.usage.costs.is_empty());
    database.close().await;
}

#[tokio::test]
async fn model_success_rates_preserve_usage_across_source_summary_and_pending_reads() {
    let Some(database) = TestDatabase::create("account_model_health").await else {
        return;
    };
    PgProviderAccountRepository::new(database.pool.clone())
        .insert_provider_account(account("acct_health", "user-health"))
        .await
        .unwrap();
    let start = chrono::DateTime::from_timestamp(Utc::now().timestamp().div_euclid(3600) * 3600, 0)
        .unwrap()
        - TimeDelta::hours(3);
    for (index, (id, model, outcome, status)) in [
        ("health_success", "mixed", "succeeded", 200),
        ("health_retry", "mixed", "succeeded", 200),
        ("health_failed", "mixed", "failed", 502),
        ("health_incomplete", "mixed", "incomplete", 200),
        ("health_cancelled", "mixed", "cancelled", 499),
        ("health_caller", "mixed", "failed", 400),
        ("health_recovered", "mixed", "failed", 502),
        ("health_only_failed", "failed-only", "failed", 502),
        ("health_only_cancelled", "no-sample", "cancelled", 499),
        ("health_only_caller", "no-sample", "failed", 400),
        ("health_timeout", "mixed", "cancelled", 408),
        ("health_aborted", "cancelled-only", "cancelled", 499),
    ]
    .into_iter()
    .enumerate()
    {
        seed_model_request(
            &database.pool,
            ModelRequestSeed {
                request_id: id,
                account_id: "acct_health",
                provider_kind: "openai",
                model,
                total_tokens: 11,
                cost_amount: "2.5",
                // 取消请求同时覆盖整桶和非整刻窗口的边界事实查询
                started_at: start
                    + TimeDelta::minutes(if id == "health_cancelled" {
                        6
                    } else {
                        5 + index as i64 * 5
                    }),
            },
        )
        .await
        .unwrap();
        sqlx::query("update model_requests set outcome=$2,client_status_code=$3,attempt_count=case when id='health_retry' then 3 else 1 end where id=$1")
            .bind(id).bind(outcome).bind(status).execute(&database.pool).await.unwrap();
    }
    sqlx::query("update model_requests set recovery_request_id='health_retry',recovered_at=completed_at,recovery_attempt_count=1,request_observation_json=jsonb_set(request_observation_json,'{recovery}',jsonb_build_object('retryDelayMs',0,'totalLatencyMs',1)) where id='health_recovered'")
        .execute(&database.pool).await.unwrap();
    let windows = [
        AccountUsageWindowQuery {
            models: None,
            account_id: "acct_health".to_owned(),
            key: "whole".to_owned(),
            range: TimeRange {
                start,
                end: start + TimeDelta::hours(2),
            },
        },
        AccountUsageWindowQuery {
            models: None,
            account_id: "acct_health".to_owned(),
            key: "boundary".to_owned(),
            range: TimeRange {
                start: start + TimeDelta::minutes(3),
                end: start + TimeDelta::minutes(117),
            },
        },
    ];
    let store = admin_account_store(&database.pool);
    let source = store
        .load_account_usage_by_windows(&windows, AccountUsageWindowBasis::CompletedAt)
        .await
        .unwrap();
    for result in &source {
        let usage = &result.usage;
        assert_eq!((usage.request_count, usage.total_tokens), (2, Some(22)));
        assert_eq!(usage.costs[0].amount.as_str(), "5");
        assert_eq!(usage.cost_coverage.provider_reported_count, 2);
        let mixed = usage
            .models
            .iter()
            .find(|model| model.model == "mixed")
            .unwrap();
        assert_eq!(mixed.health.success_rate(), Some(50.0));
        assert_eq!(mixed.health.success_requests, 2);
        assert_eq!(mixed.health.failed_requests, 1);
        assert_eq!(mixed.health.cancelled_requests, 2);
        assert_eq!(mixed.health.caller_error_requests, 1);
        assert_eq!(mixed.health.incomplete_requests, 1);
        let failed = usage
            .models
            .iter()
            .find(|model| model.model == "failed-only")
            .unwrap();
        assert_eq!(failed.health.success_rate(), Some(0.0));
        assert_eq!(failed.last_used_at, None);
        assert!(failed.costs.is_empty());
        let excluded = usage
            .models
            .iter()
            .find(|model| model.model == "no-sample")
            .unwrap();
        assert_eq!(excluded.health.success_rate(), None);
        let cancelled = usage
            .models
            .iter()
            .find(|model| model.model == "cancelled-only")
            .unwrap();
        assert_eq!(cancelled.health.cancelled_requests, 1);
        assert_eq!(cancelled.health.caller_error_requests, 0);
        assert_eq!(cancelled.health.success_rate(), None);
    }
    drain_analytics(&database.pool).await;
    // 旧桶可能将取消的 4xx 计入调用方错误，查询必须按终态忽略，不能要求重建历史桶
    for table in ["request_analytics_15m", "request_analytics_1h"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "update {table} set counts=jsonb_set(counts,'{{caller_error_count}}',counts->'cancelled_count') where collection='account_model' and dimensions[1]='acct_health' and outcome='cancelled'"
        )))
        .execute(&database.pool)
        .await
        .unwrap();
    }

    assert_eq!(
        store
            .load_account_usage_by_windows(&windows, AccountUsageWindowBasis::CompletedAt)
            .await
            .unwrap(),
        source
    );
    let rolling = store
        .load_account_usage(windows[0].range, &["acct_health".to_owned()])
        .await
        .unwrap();
    for model in &rolling[0].models {
        assert_eq!(
            model.health,
            source[0]
                .usage
                .models
                .iter()
                .find(|expected| expected.model == model.model)
                .unwrap()
                .health
        );
    }

    // 清理取消请求不能扣掉真正的调用方错误，也不能在全取消模型上扣出负数
    sqlx::query("delete from model_requests where id in ('health_timeout','health_aborted')")
        .execute(&database.pool)
        .await
        .unwrap();
    let cleaned = store
        .load_account_usage_by_windows(&windows, AccountUsageWindowBasis::CompletedAt)
        .await
        .unwrap();
    let rolling = store
        .load_account_usage(windows[0].range, &["acct_health".to_owned()])
        .await
        .unwrap();
    assert_eq!(rolling.len(), 1);
    assert_eq!(cleaned.len(), windows.len());
    for usage in cleaned.iter().map(|result| &result.usage).chain(&rolling) {
        let models = &usage.models;
        assert!(!models.iter().any(|model| model.model == "cancelled-only"));
        let mixed = models.iter().find(|model| model.model == "mixed").unwrap();
        assert_eq!(mixed.health.cancelled_requests, 1);
        assert_eq!(mixed.health.caller_error_requests, 1);
        assert_eq!(mixed.health.success_rate(), Some(50.0));
    }

    // 待投影的成功变失败必须撤销费用与最近使用时间，失败变成功则补入当前源版本
    sqlx::query("update model_requests set outcome='failed',client_status_code=502 where id in ('health_success','health_retry')")
        .execute(&database.pool).await.unwrap();
    sqlx::query("update model_requests set outcome='succeeded',client_status_code=200 where id='health_only_failed'")
        .execute(&database.pool).await.unwrap();
    sqlx::query("delete from model_requests where id='health_failed'")
        .execute(&database.pool)
        .await
        .unwrap();
    // 旧事实仍为取消 499，新源版本改为 200；撤销必须与已过滤桶及新 MetricState 相同口径
    sqlx::query("update model_requests set client_status_code=200 where id in ('health_cancelled','health_only_cancelled')")
        .execute(&database.pool).await.unwrap();
    let pending = store
        .load_account_usage_by_windows(&windows, AccountUsageWindowBasis::CompletedAt)
        .await
        .unwrap();
    for result in &pending {
        assert_eq!(
            (result.usage.request_count, result.usage.total_tokens),
            (1, Some(11))
        );
        assert_eq!(result.usage.costs[0].amount.as_str(), "2.5");
        let mixed = result
            .usage
            .models
            .iter()
            .find(|model| model.model == "mixed")
            .unwrap();
        assert_eq!(mixed.health.success_rate(), Some(0.0));
        assert_eq!(mixed.health.failed_requests, 2);
        assert_eq!(mixed.last_used_at, None);
        assert!(mixed.costs.is_empty());
        let recovered = result
            .usage
            .models
            .iter()
            .find(|model| model.model == "failed-only")
            .unwrap();
        assert_eq!(recovered.health.success_rate(), Some(100.0));
    }
    drain_analytics(&database.pool).await;
    assert_eq!(
        store
            .load_account_usage_by_windows(&windows, AccountUsageWindowBasis::CompletedAt)
            .await
            .unwrap(),
        pending
    );
    database.close().await;
}

#[tokio::test]
async fn quota_window_filters_usage_by_upstream_model() {
    let Some(database) = TestDatabase::create("quota_window_models").await else {
        return;
    };
    let repository = PgProviderAccountRepository::new(database.pool.clone());
    repository
        .insert_provider_account(account("acct_models", "models"))
        .await
        .unwrap();
    let start = Utc::now() - TimeDelta::minutes(10);
    for (id, model, tokens) in [("model_one", "one", 11), ("model_two", "two", 23)] {
        seed_model_request(
            &database.pool,
            ModelRequestSeed {
                request_id: id,
                account_id: "acct_models",
                provider_kind: "antigravity",
                model,
                total_tokens: tokens,
                cost_amount: "0",
                started_at: start + TimeDelta::minutes(1),
            },
        )
        .await
        .unwrap();
    }
    let window = AccountUsageWindowQuery {
        models: Some(["one".to_owned()].into()),
        account_id: "acct_models".to_owned(),
        key: "group".to_owned(),
        range: TimeRange {
            start,
            end: start + TimeDelta::minutes(5),
        },
    };
    let usage = admin_account_store(&database.pool)
        .load_account_usage_by_windows(&[window], AccountUsageWindowBasis::CompletedAt)
        .await
        .unwrap();
    assert_eq!(usage[0].usage.request_count, 1);
    assert_eq!(usage[0].usage.total_tokens, Some(11));
    assert_eq!(usage[0].usage.models[0].model, "one");
}

#[tokio::test]
async fn quota_windows_isolate_overlapping_ranges_and_shared_model_names_across_accounts() {
    let Some(database) = TestDatabase::create("account_window_ranges").await else {
        return;
    };
    let start = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let repository = PgProviderAccountRepository::new(database.pool.clone());
    for (id, factor) in [("acct_first", 1), ("acct_second", 10)] {
        repository
            .insert_provider_account(account(id, id))
            .await
            .unwrap();
        // 同时开始的两条请求只有一条跨过短窗口右边界
        for (seconds, tokens) in [(899, 1), (3599, 2), (3900, 4), (3599, 8)] {
            seed_model_request(
                &database.pool,
                ModelRequestSeed {
                    request_id: &format!("req_{id}_{tokens}"),
                    account_id: id,
                    provider_kind: "openai",
                    model: "shared",
                    total_tokens: tokens * factor,
                    cost_amount: "0.5",
                    started_at: start + TimeDelta::seconds(seconds),
                },
            )
            .await
            .unwrap();
        }
    }
    sqlx::query(
        "update model_requests set completed_at=started_at+interval '500 milliseconds',
          downstream_committed_at=started_at+interval '500 milliseconds'
         where id in ('req_acct_first_8','req_acct_second_8')",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let window = |id: &str, key: &str, from, to| AccountUsageWindowQuery {
        account_id: id.to_owned(),
        key: key.to_owned(),
        models: None,
        range: TimeRange {
            start: start + TimeDelta::seconds(from),
            end: start + TimeDelta::seconds(to),
        },
    };
    let windows = [
        window("acct_second", "long", 901, 7200),
        window("acct_first", "short", 900, 3600),
        window("acct_second", "short", 900, 3600),
        window("acct_first", "long", 900, 7200),
    ];
    let store = admin_account_store(&database.pool);
    let source = store
        .load_account_usage_by_windows(&windows, AccountUsageWindowBasis::CompletedAt)
        .await
        .unwrap();
    assert_eq!(
        source
            .iter()
            .map(|row| (
                row.account_id.as_str(),
                row.key.as_str(),
                row.usage.total_tokens
            ))
            .collect::<Vec<_>>(),
        [
            ("acct_first", "long", Some(15)),
            ("acct_first", "short", Some(9)),
            ("acct_second", "long", Some(140)),
            ("acct_second", "short", Some(90)),
        ]
    );
    drain_analytics(&database.pool).await;
    assert_eq!(
        store
            .load_account_usage_by_windows(&windows, AccountUsageWindowBasis::CompletedAt)
            .await
            .unwrap(),
        source
    );
    // 共享的待重建桶只影响覆盖它的长窗口，导入贡献按来源时间单独归属
    sqlx::query("insert into request_analytics_pending_buckets(bucket_start,oldest_pending_at) values($1,now())")
        .bind(start + TimeDelta::hours(1))
        .execute(&database.pool)
        .await
        .unwrap();
    sqlx::query(
        r#"insert into request_analytics_1h
         (bucket_start,collection,dimensions,outcome,schema_version,histogram_version,counts,costs,distributions)
         values ($1,'usage_contribution',array['openai','shared','acct_second','','','','import'],
                 '',0,0,'{"total_tokens":3}','{}','{}')"#,
    )
    .bind(start + TimeDelta::hours(1))
    .execute(&database.pool)
    .await
    .unwrap();
    let adjusted = store
        .load_account_usage_by_windows(&windows, AccountUsageWindowBasis::CompletedAt)
        .await
        .unwrap();
    assert_eq!(adjusted[2].usage.total_tokens, Some(143));
    assert_eq!(adjusted[2].usage.models[0].total_tokens, Some(143));
    for index in [0, 1, 3] {
        assert_eq!(adjusted[index], source[index]);
    }
    database.close().await;
}
