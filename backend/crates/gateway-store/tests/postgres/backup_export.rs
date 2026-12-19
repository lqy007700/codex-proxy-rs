//! 用实际 PostgreSQL 工具验收业务备份、恢复与恢复后的统计续算

use chrono::{TimeDelta, Utc};
use gateway_admin::ports::backup::{DatabaseDumpPort as _, DumpRequest};
use gateway_core::lifecycle::CancellationToken;
use gateway_store::backup::{pg_dump::PgDumpAdapter, staging::StagingArea};
use gateway_store::postgres::ObservabilityRange;
use std::{process::Stdio, sync::Arc};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::{TestDatabase, analytics::seed, drain_analytics, observability_repository};

#[tokio::test]
async fn business_backup_restores_core_state_and_usage_without_request_history() {
    let Some(database) = TestDatabase::create("business_backup").await else {
        return;
    };
    let hour = "2026-10-15T12:00:00Z"
        .parse::<chrono::DateTime<Utc>>()
        .unwrap();
    for id in ["native_a", "native_b"] {
        seed(&database.pool, id, hour + TimeDelta::minutes(5), &[]).await;
    }
    sqlx::raw_sql("insert into client_api_keys(id,name,key,created_at,updated_at) values('restore_key','restore key','sk_backup_test',now(),now());
        insert into client_api_key_budget_windows values('restore_key',now(),now()+interval '1 day',now(),now()+interval '7 days',2.5,9.5);
        insert into client_api_key_charge_events(request_id,client_api_key_id,amount_usd,completed_at) values('native_a','restore_key',2.5,now());
        insert into plugin_update_sources(plugin_id,source_json) values('backup.test','{}');
        insert into caller_identity_sources(id,name,enabled) values('b7bb7de9-7b06-4caa-8070-352af86a8a4a','backup source',true);
        update newapi_token_affinity_default set enabled=true,request_limit=50,initial_account='acct_initial',target_account='acct_backup';
        insert into newapi_token_affinity_overrides(source_id,user_id,token_id,enabled,request_limit,initial_account,target_account) values('b7bb7de9-7b06-4caa-8070-352af86a8a4a','1','2',false,7,'acct_override',null);
        insert into newapi_token_account_bindings(source_id,user_id,token_id,account_id,client_key_id,created_at,updated_at) values('b7bb7de9-7b06-4caa-8070-352af86a8a4a','1','2','deleted_account','deleted_key','2026-01-01T00:00:00Z','2026-02-01T00:00:00Z');
        insert into plugin_artifacts(sha256,plugin_id,version,metadata_json,source_json,archive,accepted_at) values(repeat('a',64),'backup.test','1.0.0','{}','{}',decode('010203','hex'),now());
        update runtime_settings set usage_retention_days=3, overload_wait_action='retry_same_account', overload_retry_delays_seconds=ARRAY[0, 5, 12]::BIGINT[];
        update model_requests set cost_source='provider_reported',cost_amount=0.5,cost_currency='USD';
        insert into request_analytics_1h(bucket_start,collection,dimensions,outcome,schema_version,histogram_version,counts,costs,distributions)
        values('2026-10-15T12:00:00Z','usage_contribution',array['plugin','model','','','','','maintained'],'',0,0,'{\"request_count\":7,\"total_tokens\":900}','{\"USD\":\"1.25\"}','{}')")
        .execute(&database.pool).await.unwrap();
    let rewrite_rules = serde_json::json!([{
        "name": "backup rewrite rule",
        "providers": ["openai"],
        "matchMode": "prefix",
        "pattern": "Old prefix",
        "replacement": "New prefix"
    }]);
    sqlx::query("update runtime_settings set prompt_rewrite_rules_json = $1")
        .bind(sqlx::types::Json(&rewrite_rules))
        .execute(&database.pool)
        .await
        .unwrap();
    drain_analytics(&database.pool).await;
    sqlx::query("insert into provider_accounts
        (id,provider_kind,name,authentication_kind,provider_credentials_json,has_refresh_token,
         enabled,concurrency_limit,weight,allow_credits,quota_limits,quota_paused,fast_mode,platform_icon,credential_observed_at,created_at,updated_at)
        values ('backup_credits','openai','credits backup','oauth','{}',false,true,2,1,true,'{\"codex:18000s\":95}',true,'disabled','xai',now(),now(),now())")
        .execute(&database.pool).await.unwrap();
    sqlx::query("update alert_settings set values_json=jsonb_set(values_json,'{quotaWarning}','{\"enabled\":true,\"shortTermThresholdPercent\":85,\"weeklyThresholdPercent\":90}'::jsonb),quota_runtime_json='{\"accounts\":1}'::jsonb").execute(&database.pool).await.unwrap();
    sqlx::query("insert into quota_alert_windows values('backup_credits','codex:18000s',now()+interval '5 hours',true)").execute(&database.pool).await.unwrap();
    let migrations: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("select version,checksum from _sqlx_migrations order by version")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    let range = ObservabilityRange::new(hour, hour + TimeDelta::hours(1)).unwrap();
    let before = observability_repository(&database.pool)
        .usage_summary(range, Default::default())
        .await
        .unwrap();
    assert_eq!(before.requests.request_count, 9);
    assert_eq!(before.requests.total_tokens, 1140);
    assert_eq!(before.attempts.costs[0].currency, "USD");
    assert_eq!(before.attempts.costs[0].amount.as_str(), "2.25");
    let directory = tempfile::tempdir().unwrap();
    let staging =
        Arc::new(StagingArea::open(directory.path().to_owned(), 8 * 1024 * 1024).unwrap());
    let mut url = url::Url::parse(&std::env::var("CPR_TEST_DATABASE_URL").unwrap()).unwrap();
    let password = percent_encoding::percent_decode_str(url.password().unwrap_or_default())
        .decode_utf8()
        .unwrap()
        .into_owned();
    url.set_password(None).unwrap();
    let adapter = PgDumpAdapter::new(
        staging.clone(),
        url.to_string(),
        password.clone(),
        database.pool.clone(),
    );
    sqlx::query("update request_analytics_build_state set backfill_complete=false")
        .execute(&database.pool)
        .await
        .unwrap();
    let error = adapter
        .dump(DumpRequest {
            backup_id: "rebuilding".to_owned(),
            cancellation: CancellationToken::new(),
        })
        .await
        .unwrap_err();
    assert_eq!(
        error.code(),
        gateway_admin::model::backup::code::ANALYTICS_NOT_READY
    );
    assert!(!staging.partial_path("rebuilding").exists());
    sqlx::query("update request_analytics_build_state set backfill_complete=true")
        .execute(&database.pool)
        .await
        .unwrap();
    for (backup_id, expected_requests, expected_tokens) in
        [("first", 9, 1140), ("second", 10, 1260)]
    {
        if backup_id == "first" {
            // 模拟 0055 生成的备份，恢复后由正常迁移入口补齐新列
            sqlx::query("update runtime_settings set smart_scheduling_json = $1")
                .bind(sqlx::types::Json(serde_json::json!({"loadWeight":1,"quotaWeight":0.8,"healthWeight":1,"latencyWeight":0.5,"resetWeight":1,"queueWeight":0})))
                .execute(&database.pool).await.unwrap();
            sqlx::raw_sql("alter table runtime_settings drop column quota_reset_window_weights_json; delete from _sqlx_migrations where version = 56")
                .execute(&database.pool).await.unwrap();
        } else {
            sqlx::query("update runtime_settings set quota_reset_window_weights_json = $1")
                .bind(sqlx::types::Json(
                    serde_json::json!({"fiveHour":0.5,"weekly":2.0,"monthly":0}),
                ))
                .execute(&database.pool)
                .await
                .unwrap();
        }
        let artifact = adapter
            .dump(DumpRequest {
                backup_id: backup_id.to_owned(),
                cancellation: CancellationToken::new(),
            })
            .await
            .unwrap();
        let file = tokio::io::BufReader::new(tokio::fs::File::open(&artifact.path).await.unwrap());
        let mut sql = Vec::new();
        async_compression::tokio::bufread::GzipDecoder::new(file)
            .read_to_end(&mut sql)
            .await
            .unwrap();
        let schema: String = sqlx::query_scalar("select current_schema()")
            .fetch_one(&database.pool)
            .await
            .unwrap();
        // 仅清空本测试随机 schema，模拟新库预先存在 public 的状态
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "drop schema \"{schema}\" cascade; create schema \"{schema}\""
        )))
        .execute(&database.pool)
        .await
        .unwrap();
        let mut process = tokio::process::Command::new("psql")
            .args([
                "-X",
                "--single-transaction",
                "--set=ON_ERROR_STOP=1",
                "--dbname",
                url.as_str(),
            ])
            .env("PGPASSWORD", &password)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("PostgreSQL 18 psql must be in PATH");
        process.stdin.take().unwrap().write_all(&sql).await.unwrap();
        let output = process.wait_with_output().await.unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if backup_id == "first" {
            super::TEST_MIGRATOR.run(&database.pool).await.unwrap();
        }
        let weights: serde_json::Value =
            sqlx::query_scalar("select quota_reset_window_weights_json from runtime_settings")
                .fetch_one(&database.pool)
                .await
                .unwrap();
        assert_eq!(
            weights,
            if backup_id == "first" {
                serde_json::json!({"fiveHour":0,"weekly":0,"monthly":0})
            } else {
                serde_json::json!({"fiveHour":0.5,"weekly":2.0,"monthly":0})
            }
        );
        let smart: serde_json::Value =
            sqlx::query_scalar("select smart_scheduling_json from runtime_settings")
                .fetch_one(&database.pool)
                .await
                .unwrap();
        assert_eq!(smart["resetWeight"], serde_json::json!(1));
        assert!(smart.get("resetWindowWeights").is_none());
        let retained: (i64,i64,i64) = sqlx::query_as("select (select count(*) from model_requests),(select count(*) from request_analytics_facts),(select count(*) from client_api_key_charge_events)")
            .fetch_one(&database.pool).await.unwrap();
        assert_eq!(retained, (0, 0, 0));
        let budget: (String,String) = sqlx::query_as("select daily_used_usd::text,weekly_used_usd::text from client_api_key_budget_windows where client_api_key_id='restore_key'")
            .fetch_one(&database.pool).await.unwrap();
        assert_eq!(
            budget,
            ("2.5000000000".to_owned(), "9.5000000000".to_owned())
        );
        let archive: Vec<u8> = sqlx::query_scalar(
            "select archive from plugin_artifacts where plugin_id='backup.test'",
        )
        .fetch_one(&database.pool)
        .await
        .unwrap();
        assert_eq!(archive, [1, 2, 3]);
        let retention_days: i64 =
            sqlx::query_scalar("select usage_retention_days from runtime_settings")
                .fetch_one(&database.pool)
                .await
                .unwrap();
        assert_eq!(retention_days, 3);
        let overload: (String, Vec<i64>) = sqlx::query_as(
            "select overload_wait_action, overload_retry_delays_seconds from runtime_settings",
        )
        .fetch_one(&database.pool)
        .await
        .unwrap();
        assert_eq!(overload, ("retry_same_account".into(), vec![0, 5, 12]));
        let restored_rules: serde_json::Value =
            sqlx::query_scalar("select prompt_rewrite_rules_json from runtime_settings")
                .fetch_one(&database.pool)
                .await
                .unwrap();
        assert_eq!(restored_rules, rewrite_rules);
        let default_rule: (bool, i64, Option<String>, Option<String>) = sqlx::query_as("select enabled, request_limit, initial_account, target_account from newapi_token_affinity_default where singleton")
            .fetch_one(&database.pool).await.unwrap();
        assert_eq!(
            default_rule,
            (
                true,
                50,
                Some("acct_initial".into()),
                Some("acct_backup".into())
            )
        );
        let override_rule: (bool, i64, Option<String>, Option<String>) = sqlx::query_as("select enabled, request_limit, initial_account, target_account from newapi_token_affinity_overrides where source_id='b7bb7de9-7b06-4caa-8070-352af86a8a4a' and user_id='1' and token_id='2'")
            .fetch_one(&database.pool).await.unwrap();
        assert_eq!(
            override_rule,
            (false, 7, Some("acct_override".into()), None)
        );
        let binding: (String, String, chrono::DateTime<Utc>, chrono::DateTime<Utc>) = sqlx::query_as(
            "select account_id, client_key_id, created_at, updated_at from newapi_token_account_bindings where source_id='b7bb7de9-7b06-4caa-8070-352af86a8a4a' and user_id='1' and token_id='2'",
        )
        .fetch_one(&database.pool)
        .await
        .unwrap();
        assert_eq!(binding.0, "deleted_account");
        assert_eq!(binding.1, "deleted_key");
        assert_eq!(
            binding.2,
            "2026-01-01T00:00:00Z"
                .parse::<chrono::DateTime<Utc>>()
                .unwrap()
        );
        assert_eq!(
            binding.3,
            "2026-02-01T00:00:00Z"
                .parse::<chrono::DateTime<Utc>>()
                .unwrap()
        );
        let allow_credits: bool = sqlx::query_scalar(
            "select allow_credits from provider_accounts where id='backup_credits'",
        )
        .fetch_one(&database.pool)
        .await
        .unwrap();
        assert!(allow_credits);
        let (quota_limits, quota_paused, fast_mode, platform_icon): (serde_json::Value, bool, String, Option<String>) = sqlx::query_as(
            "select quota_limits, quota_paused, fast_mode, platform_icon from provider_accounts where id='backup_credits'",
        )
        .fetch_one(&database.pool)
        .await
        .unwrap();
        assert_eq!(quota_limits, serde_json::json!({"codex:18000s": 95}));
        assert_eq!(fast_mode, "disabled");
        assert_eq!(platform_icon.as_deref(), Some("xai"));
        assert!(quota_paused);
        let quota_settings: serde_json::Value =
            sqlx::query_scalar("select values_json->'quotaWarning' from alert_settings")
                .fetch_one(&database.pool)
                .await
                .unwrap();
        assert_eq!(quota_settings["enabled"], false);
        assert_eq!(quota_settings["shortTermThresholdPercent"], 85);
        let cycle_count: i64 = sqlx::query_scalar("select count(*) from quota_alert_windows")
            .fetch_one(&database.pool)
            .await
            .unwrap();
        assert_eq!(cycle_count, 0);
        let runtime: serde_json::Value =
            sqlx::query_scalar("select quota_runtime_json from alert_settings")
                .fetch_one(&database.pool)
                .await
                .unwrap();
        assert_eq!(runtime, serde_json::json!({}));
        let restored_migrations: Vec<(i64, Vec<u8>)> =
            sqlx::query_as("select version,checksum from _sqlx_migrations order by version")
                .fetch_all(&database.pool)
                .await
                .unwrap();
        assert_eq!(restored_migrations, migrations);
        drain_analytics(&database.pool).await;
        let restored = observability_repository(&database.pool)
            .usage_summary(range, Default::default())
            .await
            .unwrap();
        assert_eq!(restored.requests.request_count, expected_requests);
        assert_eq!(restored.requests.total_tokens, expected_tokens);
        assert_eq!(restored.attempts.costs, before.attempts.costs);
        if backup_id == "first" {
            seed(
                &database.pool,
                "after_restore",
                hour + TimeDelta::minutes(10),
                &[],
            )
            .await;
            drain_analytics(&database.pool).await;
        }
    }
    database.close().await;
}
