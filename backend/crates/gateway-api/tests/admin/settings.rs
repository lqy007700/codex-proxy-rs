//! 验证运行设置接口的输入校验、完整投影与持久化结果

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use gateway_api::admin::settings::{self, UpdateRuntimeSettingsRequest};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{AdminTestFixture, AdminTestState};

fn app(state: AdminTestState) -> Router {
    settings::router::<AdminTestState>().with_state(state)
}

fn request(method: Method, path: &str, body: Option<Value>) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, "cpr_session=valid-session")
        .header("x-request-id", "req_admin_settings");
    let body = if let Some(value) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(value.to_string())
    } else {
        Body::empty()
    };
    builder.body(body).expect("build settings request")
}

async fn response_json(response: axum::response::Response) -> Value {
    let bytes = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("read response body");
    serde_json::from_slice(&bytes).expect("parse response JSON")
}

fn update_body() -> Value {
    json!({
        "configRevision": 7,
        "codexPrivacyPolicy": {"enabled":false,"onError":"skip_rule","rules":[]},
        "requestLocationEnabled": false,
        "requestLocation": {"country":"US", "region":"Ohio", "city":"Piketon", "timezone":"America/New_York"},
        "modelMappings": {
            "gpt-5.4": "gpt-5.5",
            "grok-latest": "grok-4.5"
        },
        "refreshMarginSeconds": 1800,
        "refreshConcurrency": 4,
        "maxConcurrentPerAccount": 5,
        "maxWaitingPerKey": 0,
        "maxWaitingPerAccount": 0,
        "openaiGuardianReservedConcurrency": 0,
        "openaiAccountAffinity": "relaxed",
        "maxAccountRotations": 3,
        "recoveryAttempts": 4,
        "openaiSessionAffinityTtlHours": 24,
        "concurrencyWaitTimeoutSeconds": 30,
        "maxRetryAfterSeconds": 240,
        "overloadWaitAction": "switch_account",
        "overloadRetryDelaysSeconds": [30, 60, 120],
        "responsesMaxDecompressedBodyBytes": 67108864,
        "rotationStrategy": "round_robin",
        "smartScheduling": gateway_core::account::SmartSchedulingConfig::default(),
        "minCodexDesktopVersion": "26.825.6671",
        "minCodexCliVersion": "0.40.0",
        "usageRetentionDays": 31,
        "opsEventRetentionDays": 31,
        "auditRetentionDays": 91,
        "accountErrorProtection": gateway_core::account::AccountErrorProtection::default(),
        "accountWarmupEnabled": false,
        "accountWarmupCron": "",
        "accountWarmupModel": null,
        "resetCreditLeadMinutes": 10,
        "resetCreditMaxWeeklyRemainingPercent": null
    })
}

#[tokio::test]
async fn prompt_rewrite_preview_requires_auth_and_does_not_save() {
    let fixture = AdminTestFixture::new().await;
    let path = "/api/admin/settings/prompt-rewrite/preview";
    let mut preview = json!({
        "rule": {"name":"test","providers":[],"matchMode":"regex","pattern":"(old) ","replacement":"[$1] "},
        "text":"old instruction"
    });
    let router = app(fixture.state());
    let response = router
        .clone()
        .oneshot(request(Method::POST, path, Some(preview.clone())))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    fixture.auth.insert_session("valid-session");
    let response = router
        .clone()
        .oneshot(request(Method::POST, path, Some(preview.clone())))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_json(response).await["data"],
        json!({"matched":true,"output":"[old] instruction"})
    );
    preview["rule"]["pattern"] = json!("(");
    let response = router
        .clone()
        .oneshot(request(Method::POST, path, Some(preview)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = router
        .oneshot(request(Method::GET, "/api/admin/settings", None))
        .await
        .unwrap();
    assert_eq!(
        response_json(response).await["data"]["promptRewriteRules"],
        json!([])
    );
}

#[tokio::test]
async fn location_detection_requires_auth_and_leaves_saved_settings_unchanged() {
    let fixture = AdminTestFixture::new().await;
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/location/detect",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    fixture.auth.insert_session("valid-session");
    let before = response_json(
        app(fixture.state())
            .oneshot(request(Method::GET, "/api/admin/settings", None))
            .await
            .unwrap(),
    )
    .await;
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/location/detect",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_json(response).await["data"],
        json!({
            "status": "detected",
            "location": {"country": "JP", "region": "Tokyo", "city": "Tokyo", "timezone": "Asia/Tokyo"}
        })
    );
    let after = response_json(
        app(fixture.state())
            .oneshot(request(Method::GET, "/api/admin/settings", None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(before, after);
}

#[tokio::test]
async fn privacy_save_requires_provider_validation_and_preview_requires_admin_auth() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let mut body = update_body();
    let policy = json!({"enabled":true,"onError":"reject_request","rules":[{
        "id":"auth","name":"自定义认证头","enabled":true,"steps":[{
            "scope":"request_header","selector":"authorization","action":"remove_field","pattern":null,
            "replacement":"","value":null,"replaceAll":true,"caseInsensitive":false,"multiLine":false
        }]
    }]});
    body["codexPrivacyPolicy"] = policy.clone();
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(body),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = app(fixture.state())
        .oneshot(request(Method::GET, "/api/admin/settings", None))
        .await
        .unwrap();
    assert_eq!(
        response_json(response).await["data"]["codexPrivacyPolicy"],
        json!({"enabled":false,"onError":"skip_rule","rules":[]})
    );
    let response = app(fixture.state())
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/admin/settings/privacy/preview")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"policy":policy,"body":{},"headers":{},"turnMetadata":null}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn privacy_policy_is_required_and_rejects_unknown_contract_fields() {
    let mut missing = update_body();
    missing
        .as_object_mut()
        .unwrap()
        .remove("codexPrivacyPolicy");
    assert!(serde_json::from_value::<UpdateRuntimeSettingsRequest>(missing).is_err());
    let mut unknown = update_body();
    unknown["codexPrivacyPolicy"]["unknownField"] = json!(true);
    assert!(serde_json::from_value::<UpdateRuntimeSettingsRequest>(unknown).is_err());
}

#[tokio::test]
async fn error_protection_rules_round_trip_and_invalid_policy_does_not_replace_them() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let mut body = update_body();
    let policy = json!({
        "enabled": true,
        "groups": [{
            "id": "group-default",
            "name": "默认策略组",
            "enabled": true,
            "rules": [{
                "id": "custom-rejection",
                "name": "自定义上游拒绝",
                "conditions": [
                    {"field": "provider", "operator": "equals", "values": ["openai", "xai"], "ignoreCase": false},
                    {"field": "code", "operator": "equals", "values": ["custom_vendor_rejection", null], "ignoreCase": true},
                    {"field": "message", "operator": "contains", "values": ["please pause"], "ignoreCase": false}
                ]
            }],
            "threshold": 3,
            "windowSeconds": 120,
            "durationSeconds": 300,
            "probeEnabled": false,
            "probeModel": null
        }]
    });
    body["accountErrorProtection"] = policy.clone();
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(body.clone()),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let saved = response_json(response).await;
    assert_eq!(saved["data"]["accountErrorProtection"], policy);
    body["configRevision"] = saved["data"]["configRevision"].clone();

    let mut invalid_policies = Vec::new();
    let mut empty = policy.clone();
    empty["groups"][0]["rules"] = json!([]);
    invalid_policies.push(empty);
    let mut provider_only = policy.clone();
    provider_only["groups"][0]["rules"][0]["conditions"] = json!([
        {"field": "provider", "operator": "equals", "values": ["openai"], "ignoreCase": false}
    ]);
    invalid_policies.push(provider_only);
    let mut empty_contains = policy.clone();
    empty_contains["groups"][0]["rules"][0]["conditions"][2]["values"] = json!(["  "]);
    invalid_policies.push(empty_contains);
    let mut no_enabled_group = policy.clone();
    no_enabled_group["groups"][0]["enabled"] = json!(false);
    invalid_policies.push(no_enabled_group);
    for invalid in invalid_policies {
        body["accountErrorProtection"] = invalid;
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body.clone()),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let response = app(fixture.state())
        .oneshot(request(Method::GET, "/api/admin/settings", None))
        .await
        .unwrap();
    let loaded = response_json(response).await;
    assert_eq!(loaded["data"]["accountErrorProtection"], policy);
    assert_eq!(
        loaded["data"]["configRevision"],
        saved["data"]["configRevision"]
    );
}

#[test]
fn error_protection_requires_an_explicit_policy_in_settings_replacement() {
    let mut missing = update_body();
    missing
        .as_object_mut()
        .unwrap()
        .remove("accountErrorProtection");
    assert!(serde_json::from_value::<UpdateRuntimeSettingsRequest>(missing).is_err());
    let mut unknown = update_body();
    unknown["accountErrorProtection"]["unknownField"] = json!(true);
    assert!(serde_json::from_value::<UpdateRuntimeSettingsRequest>(unknown).is_err());
}

#[tokio::test]
async fn smart_settings_round_trip_and_invalid_updates_leave_the_saved_value_intact() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let mut body = update_body();
    let custom = json!({"loadWeight": 2.0, "quotaWeight": 0.0, "healthWeight": 1.0, "latencyWeight": 0.5, "resetWeight": 1.2, "queueWeight": 2.3});
    body["smartScheduling"] = custom.clone();
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(body.clone()),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response = response_json(response).await;
    assert_eq!(response["data"]["smartScheduling"], custom);
    assert_eq!(
        response["data"]["smartSchedulingDefaults"],
        json!(gateway_core::account::SmartSchedulingConfig::default())
    );
    let mut invalid_values = vec![
        json!(null),
        json!({}),
        json!({"loadWeight":0,"quotaWeight":0,"healthWeight":0,"latencyWeight":0,"resetWeight":0,"queueWeight":0}),
        json!({"loadWeight":0.01,"quotaWeight":1,"healthWeight":1,"latencyWeight":1,"resetWeight":0,"queueWeight":0}),
    ];
    for field in ["resetWeight", "queueWeight"] {
        for value in [json!(-0.1), json!(10.1), json!(0.01), json!(null)] {
            let mut invalid = custom.clone();
            invalid[field] = value;
            invalid_values.push(invalid);
        }
        let mut missing = custom.clone();
        missing.as_object_mut().unwrap().remove(field);
        invalid_values.push(missing);
    }
    for invalid in invalid_values {
        body["smartScheduling"] = invalid;
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body.clone()),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    body.as_object_mut().unwrap().remove("smartScheduling");
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(body),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let response = app(fixture.state())
        .oneshot(request(Method::GET, "/api/admin/settings", None))
        .await
        .unwrap();
    assert_eq!(
        response_json(response).await["data"]["smartScheduling"],
        custom
    );
}

#[test]
fn settings_request_should_reject_unknown_rotation_strategy() {
    let mut body = update_body();
    body["rotationStrategy"] = json!("random");
    let request: UpdateRuntimeSettingsRequest =
        serde_json::from_value(body).expect("decode settings");

    assert_eq!(request.validate().unwrap_err().field(), "rotationStrategy");
}

#[tokio::test]
async fn request_retention_round_trips_and_invalid_days_do_not_replace_it() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let mut body = update_body();
    for days in [1, 31, 32, 365, 3650, u32::MAX] {
        body["usageRetentionDays"] = json!(days);
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body.clone()),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let saved = response_json(response).await;
        assert_eq!(saved["data"]["usageRetentionDays"], days);
        body["configRevision"] = saved["data"]["configRevision"].clone();
    }
    for (days, expected_status) in [
        (json!(0), StatusCode::BAD_REQUEST),
        (json!(u64::from(u32::MAX) + 1), StatusCode::BAD_REQUEST),
        (json!(-1), StatusCode::UNPROCESSABLE_ENTITY),
        (json!(1.5), StatusCode::UNPROCESSABLE_ENTITY),
        (json!(null), StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        body["usageRetentionDays"] = days;
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body.clone()),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), expected_status);
    }
    let response = app(fixture.state())
        .oneshot(request(Method::GET, "/api/admin/settings", None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_json(response).await["data"]["usageRetentionDays"],
        u32::MAX
    );
}

#[test]
fn settings_request_accepts_unlimited_default_account_concurrency() {
    let mut body = update_body();
    body["maxConcurrentPerAccount"] = json!(0);
    let request: UpdateRuntimeSettingsRequest =
        serde_json::from_value(body).expect("decode settings");
    request.validate().expect("zero means unlimited");
}

#[test]
fn settings_request_validates_cron_and_allows_disabled_empty_schedule() {
    for (enabled, cron, valid) in [
        (false, "", true),
        (true, "", false),
        (false, "08:00", false),
        (false, "0 8 * * MON-FRI", true),
        (true, "0 8 * * MON-FRI", true),
        (true, "60 8 * * *", false),
        (true, "0 8 * * *;30 13 * * *", true),
        (true, "0 8 * * *;60 13 * * *", false),
        (false, "0 8 * * *;", false),
        (true, "0 8 * * *;;30 13 * * *", false),
        (true, "0 8 * * *\r\n30 13 * * *", false),
        (true, "0 8 * * *\n30 13 * * *", false),
    ] {
        let mut body = update_body();
        body["accountWarmupEnabled"] = json!(enabled);
        body["accountWarmupCron"] = json!(cron);
        body["accountWarmupModel"] = json!("test-model");
        let request: UpdateRuntimeSettingsRequest = serde_json::from_value(body).unwrap();
        let result = request.validate();
        assert_eq!(result.is_ok(), valid, "{enabled}: {cron:?}");
        if let Err(error) = result {
            assert_eq!(error.field(), "accountWarmupCron");
        }
    }
}

#[test]
fn settings_request_requires_model_when_warmup_is_enabled() {
    let mut body = update_body();
    body["accountWarmupEnabled"] = json!(true);
    body["accountWarmupCron"] = json!("0 8 * * *");
    let request: UpdateRuntimeSettingsRequest =
        serde_json::from_value(body).expect("decode settings");

    assert_eq!(
        request.validate().unwrap_err().field(),
        "accountWarmupModel"
    );
}

#[test]
fn settings_request_should_reject_non_semver_client_min() {
    let mut body = update_body();
    body["minCodexCliVersion"] = json!("v0.40.0");
    let request: UpdateRuntimeSettingsRequest =
        serde_json::from_value(body).expect("decode settings");

    assert_eq!(
        request.validate().unwrap_err().field(),
        "minCodexCliVersion"
    );
}

#[test]
fn settings_response_should_cover_the_full_runtime_settings_contract() {
    use std::collections::BTreeMap;

    use chrono::{TimeZone, Utc};
    use gateway_admin::model::Revision;
    use gateway_admin::model::settings::RuntimeSettings;
    use gateway_api::admin::settings::RuntimeSettingsView;
    use gateway_core::account::RotationStrategy;
    use gateway_core::routing::{PublicModelId, UpstreamModelId};

    let settings = RuntimeSettings {
        request_profiles: Default::default(),
        config_revision: Revision::new(7).expect("revision"),
        model_mappings: BTreeMap::from_iter([
            (
                PublicModelId::new("gpt-5.4").expect("public model"),
                UpstreamModelId::new("gpt-5.5").expect("upstream model"),
            ),
            (
                PublicModelId::new("grok-latest").expect("public model"),
                UpstreamModelId::new("grok-4.5").expect("upstream model"),
            ),
        ]),
        rotation_strategy: RotationStrategy::RoundRobin,
        updated_at: Utc
            .with_ymd_and_hms(2026, 8, 2, 10, 30, 0)
            .single()
            .expect("timestamp"),
        values: gateway_admin::model::settings::RuntimeSettingsValues {
            openai_request_settings: None,
            openai_websocket_pool: None,
            codex_privacy_policy: Default::default(),
            request_location_enabled: false,
            request_location: Default::default(),
            openai_request_country: Default::default(),
            openai_oauth_guardian_review_model: true,
            refresh_margin_seconds: 1800,
            refresh_concurrency: 4,
            max_concurrent_per_account: 5,
            max_waiting_per_key: 0,
            max_waiting_per_account: 0,
            concurrency_wait_timeout_seconds: 30,
            max_retry_after_seconds: 240,
            overload_wait_action: Some(gateway_core::settings::OverloadWaitAction::SwitchAccount),
            overload_retry_delays_seconds: Some(vec![30, 60, 120]),
            openai_guardian_reserved_concurrency: 0,
            openai_account_affinity: gateway_core::account::AccountAffinity::Relaxed,
            max_account_rotations: 3,
            recovery_attempts: gateway_core::account::default_recovery_attempts(),
            prompt_rewrite_rules: Some(Vec::new()),
            recovery_rotation_attempts: Some(
                gateway_core::account::default_recovery_rotation_attempts(),
            ),
            api_key_session_reset_recovery: Some(false),
            openai_session_affinity_ttl_hours: 24,
            responses_max_decompressed_body_bytes: 64 * 1024 * 1024,
            smart_scheduling: gateway_core::account::SmartSchedulingConfig::default(),
            quota_reset_window_weights: Some(gateway_core::account::ResetWindowWeights::default()),
            min_codex_desktop_version: Some("26.825.6671".to_owned()),
            min_codex_cli_version: Some("0.40.0".to_owned()),
            usage_retention_days: 31,
            ops_event_retention_days: 31,
            audit_retention_days: 91,
            account_error_protection: Default::default(),
            account_warmup_enabled: false,
            account_warmup_cron: String::new(),
            account_warmup_model: None,
            reset_credit_lead_minutes: 10,
            reset_credit_max_weekly_remaining_percent: None,
        },
    };

    let value = serde_json::to_value(RuntimeSettingsView::from((
        settings,
        gateway_api::TimePresenter::new(Default::default()),
    )))
    .expect("serialize view");
    let mut expected = json!({
            "configRevision": 7,
            "providerRequestProfiles": {},
            "openaiClientProfile": null,
            "xaiClientProfile": null,
        "codexPrivacyPolicy": {"enabled":false,"onError":"skip_rule","rules":[]},
        "requestLocationEnabled": false,
        "requestLocation": {"country":"US", "region":"Ohio", "city":"Piketon", "timezone":"America/New_York"},
            "modelMappings": {
                "gpt-5.4": "gpt-5.5",
                "grok-latest": "grok-4.5"
            },
            "refreshMarginSeconds": 1800,
            "refreshConcurrency": 4,
            "maxConcurrentPerAccount": 5,
            "maxWaitingPerKey": 0,
            "maxWaitingPerAccount": 0,
            "openaiGuardianReservedConcurrency": 0,
            "openaiAccountAffinity": "relaxed",
            "maxAccountRotations": 3,
            "openaiSessionAffinityTtlHours": 24,
            "concurrencyWaitTimeoutSeconds": 30,
            "responsesMaxDecompressedBodyBytes": 67108864,
            "rotationStrategy": "round_robin",
            "smartScheduling": gateway_core::account::SmartSchedulingConfig::default(),
            "smartSchedulingDefaults": gateway_core::account::SmartSchedulingConfig::default(),
            "quotaResetWindowWeights": gateway_core::account::ResetWindowWeights::default(),
            "quotaResetWindowWeightsDefaults": gateway_core::account::ResetWindowWeights::default(),
            "minCodexDesktopVersion": "26.825.6671",
            "minCodexCliVersion": "0.40.0",
            "usageRetentionDays": 31,
            "opsEventRetentionDays": 31,
            "auditRetentionDays": 91,
            "accountErrorProtection": gateway_core::account::AccountErrorProtection::default(),
                "accountWarmupEnabled": false,
                "accountWarmupCron": "",
                "accountWarmupModel": null,
                "resetCreditLeadMinutes": 10,
                "resetCreditMaxWeeklyRemainingPercent": null,
                "updatedAt": "2026-08-02T10:30:00Z",
                "updatedAtDisplay": "2026-08-02 18:30:00"
    });
    expected["promptRewriteRules"] = json!([]);
    expected["recoveryAttempts"] = json!(4);
    expected["recoveryRotationAttempts"] = json!(1);
    expected["apiKeySessionResetRecovery"] = json!(false);
    expected["overloadWaitAction"] = json!("switch_account");
    expected["overloadRetryDelaysSeconds"] = json!([30, 60, 120]);
    expected["maxRetryAfterSeconds"] = json!(240);
    expected["openaiOauthGuardianReviewModel"] = json!(true);
    expected["openaiRequestCountry"] = json!({"mode": "follow_location"});
    assert_eq!(value, expected);
}

#[test]
fn settings_service_contract_stays_flat_and_rejects_unknown_fields() {
    use gateway_admin::model::settings::{ReplaceRuntimeSettings, RuntimeSettings};

    let mut current = super::test_runtime_settings();
    let host_wire = serde_json::to_value(&current).unwrap();
    assert!(host_wire.get("recovery_rotation_attempts").is_none());
    assert!(host_wire.get("api_key_session_reset_recovery").is_none());
    // 旧插件继续读取原合同，省略的新值在回写时由服务保留
    current.values.recovery_rotation_attempts = None;
    current.values.api_key_session_reset_recovery = None;
    assert_eq!(
        serde_json::from_slice::<RuntimeSettings>(&serde_json::to_vec(&current).unwrap()).unwrap(),
        current
    );
    let mut record = serde_json::to_value(&current).unwrap();
    assert!(record.get("values").is_none());
    assert_eq!(
        serde_json::from_value::<RuntimeSettings>(record.clone()).unwrap(),
        current
    );
    record["unexpected_setting"] = json!(true);
    assert!(serde_json::from_value::<RuntimeSettings>(record).is_err());

    let command = ReplaceRuntimeSettings::from(current);
    assert_eq!(
        serde_json::from_slice::<ReplaceRuntimeSettings>(&serde_json::to_vec(&command).unwrap())
            .unwrap(),
        command
    );
    let mut wire = serde_json::to_value(&command).unwrap();
    assert!(wire.get("values").is_none());
    assert_eq!(
        serde_json::from_value::<ReplaceRuntimeSettings>(wire.clone()).unwrap(),
        command
    );
    wire["unexpected_setting"] = json!(true);
    assert!(serde_json::from_value::<ReplaceRuntimeSettings>(wire).is_err());
}

#[test]
fn settings_request_should_reject_unknown_fields() {
    let mut body = update_body();
    body["unknownSetting"] = json!(true);

    assert!(serde_json::from_value::<UpdateRuntimeSettingsRequest>(body).is_err());
}

#[tokio::test]
async fn settings_get_should_preserve_global_model_mappings() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let response = app(fixture.state())
        .oneshot(request(Method::GET, "/api/admin/settings", None))
        .await
        .expect("settings response");
    let data = response_json(response).await["data"].clone();

    assert_eq!(
        (
            data["modelMappings"]["coding-default"].as_str(),
            data["modelMappings"]["grok-latest"].as_str(),
            data["rotationStrategy"].as_str()
        ),
        (Some("gpt-5.4"), Some("grok-4.5"), Some("smart"))
    );
}

#[tokio::test]
async fn settings_post_should_replace_global_model_mappings() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(update_body()),
        ))
        .await
        .expect("settings update response");
    let data = response_json(response).await["data"].clone();

    assert_eq!(data["configRevision"], 8);
    assert_eq!(data["modelMappings"]["gpt-5.4"], "gpt-5.5");
    assert_eq!(data["modelMappings"]["grok-latest"], "grok-4.5");
}

#[tokio::test]
async fn client_downloads_should_return_validated_direct_links() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let response = app(fixture.state())
        .oneshot(request(
            Method::GET,
            "/api/admin/settings/client-downloads/codex-desktop/windows?refresh=true",
            None,
        ))
        .await
        .expect("client downloads response");

    assert_eq!(response.status(), StatusCode::OK);
    let data = response_json(response).await["data"].clone();
    assert_eq!(data["packages"][0]["architecture"], "x64");
    assert_eq!(data["packages"][0]["source"], "microsoft_store");
    assert_eq!(data["packages"][0]["version"], "26.825.6671.0");
    assert!(
        data["packages"][0]["downloadUrl"]
            .as_str()
            .is_some_and(|url| url.starts_with("https://dl.delivery.mp.microsoft.com/"))
    );
}

#[test]
fn settings_request_should_reject_invalid_model_mapping_name() {
    let mut body = update_body();
    body["modelMappings"] = json!({ "\0": "gpt-5.5" });
    let request: UpdateRuntimeSettingsRequest =
        serde_json::from_value(body).expect("decode settings");

    assert_eq!(request.validate().unwrap_err().field(), "modelMappings");
}

#[tokio::test]
async fn settings_should_require_admin_auth() {
    let fixture = AdminTestFixture::new().await;
    let response = app(fixture.state())
        .oneshot(
            Request::builder()
                .uri("/api/admin/settings")
                .header("x-request-id", "req_unauthorized")
                .body(Body::empty())
                .expect("unauthorized request"),
        )
        .await
        .expect("unauthorized response");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn admin_key_should_return_secret_only_on_regenerate() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/admin-api-key/regenerate",
            None,
        ))
        .await
        .expect("regenerate response");
    let data = response_json(response).await["data"].clone();

    assert!(
        data["key"]
            .as_str()
            .is_some_and(|key| key.starts_with("admin-") && key.len() == 70)
    );
}

#[tokio::test]
async fn admin_key_delete_should_use_fixed_post_path() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    fixture.settings.set_api_key("admin-valid-test-key");
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/admin-api-key/delete",
            None,
        ))
        .await
        .expect("delete response");

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn settings_should_accept_admin_api_key_header() {
    let fixture = AdminTestFixture::new().await;
    let key = format!("admin-{}", "a".repeat(64));
    fixture.auth.set_api_key(&key);
    let response = app(fixture.state())
        .oneshot(
            Request::builder()
                .uri("/api/admin/settings")
                .header("x-api-key", key)
                .header("x-request-id", "req_api_key")
                .body(Body::empty())
                .expect("api key request"),
        )
        .await
        .expect("api key response");

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn admin_auth_should_accept_a_configured_request_id_header_name() {
    use axum::http::HeaderName;
    use tower_http::request_id::{MakeRequestUuid, SetRequestIdLayer};

    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    // 部署把 api.request_id_header 改名后，注入的 header 不再叫 x-request-id；
    // 管理请求仍须拿到请求上下文，而不是退化为 500
    let custom = HeaderName::from_static("x-trace-id");
    let app = app(fixture.state()).layer(SetRequestIdLayer::new(custom, MakeRequestUuid));
    let unlabelled = Request::builder()
        .method(Method::GET)
        .uri("/api/admin/settings")
        .header(header::COOKIE, "cpr_session=valid-session")
        .body(Body::empty())
        .expect("build settings request");

    let response = app.oneshot(unlabelled).await.expect("settings response");

    assert_eq!(response.status(), StatusCode::OK);
}

#[test]
fn concurrency_queue_fields_validate_bounds_and_accept_disabled_queues() {
    for (field, invalid) in [
        ("maxWaitingPerKey", 1001),
        ("maxWaitingPerAccount", 1001),
        ("concurrencyWaitTimeoutSeconds", 0),
        ("concurrencyWaitTimeoutSeconds", 121),
    ] {
        let mut body = update_body();
        body[field] = json!(invalid);
        let request: UpdateRuntimeSettingsRequest = serde_json::from_value(body).unwrap();
        assert_eq!(request.validate().unwrap_err().field(), field);
    }
    let mut body = update_body();
    body["maxWaitingPerKey"] = json!(0);
    body["maxWaitingPerAccount"] = json!(1000);
    body["concurrencyWaitTimeoutSeconds"] = json!(120);
    serde_json::from_value::<UpdateRuntimeSettingsRequest>(body)
        .unwrap()
        .validate()
        .unwrap();
}

#[tokio::test]
async fn request_location_should_normalize_toggle_and_round_trip() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let mut body = update_body();
    body["requestLocationEnabled"] = json!(true);
    body["requestLocation"] =
        json!({"country":"JP", "region":" Tokyo ", "city":" Tokyo ", "timezone":"Asia/Tokyo"});
    let expected =
        json!({"country":"JP", "region":"Tokyo", "city":"Tokyo", "timezone":"Asia/Tokyo"});
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(body),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_json(response).await["data"]["requestLocation"],
        expected
    );
    let response = app(fixture.state())
        .oneshot(request(Method::GET, "/api/admin/settings", None))
        .await
        .unwrap();
    let data = response_json(response).await["data"].clone();
    assert_eq!(data["requestLocation"], expected);
    let mut revision = data["configRevision"].clone();
    for enabled in [false, true] {
        let mut body = update_body();
        body["configRevision"] = revision.clone();
        body["requestLocationEnabled"] = json!(enabled);
        body["requestLocation"] = expected.clone();
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let response = app(fixture.state())
            .oneshot(request(Method::GET, "/api/admin/settings", None))
            .await
            .unwrap();
        let data = response_json(response).await["data"].clone();
        revision = data["configRevision"].clone();
        assert_eq!(data["requestLocationEnabled"], json!(enabled));
        assert_eq!(data["requestLocation"], expected);
    }
}

#[tokio::test]
async fn request_location_should_reject_invalid_or_missing_fields_without_replacing_settings() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let original = update_body()["requestLocation"].clone();
    // JSON 结构或时区解析失败由 Axum 返回 422，业务校验失败返回 400
    let mut invalid = vec![
        (Value::Null, StatusCode::UNPROCESSABLE_ENTITY),
        (json!({}), StatusCode::UNPROCESSABLE_ENTITY),
        (
            json!({"timezone":"Asia/Tokyo"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ];
    for (field, value, status) in [
        ("country", "USA", StatusCode::BAD_REQUEST),
        ("country", "us", StatusCode::BAD_REQUEST),
        ("city", "", StatusCode::BAD_REQUEST),
        ("region", "\nTokyo", StatusCode::BAD_REQUEST),
        (
            "timezone",
            "Not/A_Timezone",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let mut location = original.clone();
        location[field] = json!(value);
        invalid.push((location, status));
    }
    for (location, expected_status) in invalid {
        let mut body = update_body();
        body["requestLocation"] = location;
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), expected_status);
    }
    let mut body = update_body();
    body.as_object_mut().unwrap().remove("requestLocation");
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(body),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let response = app(fixture.state())
        .oneshot(request(Method::GET, "/api/admin/settings", None))
        .await
        .unwrap();
    assert_eq!(
        response_json(response).await["data"]["requestLocation"],
        original
    );
}

#[test]
fn decompression_setting_should_reject_invalid_values() {
    let field = "responsesMaxDecompressedBodyBytes";
    for invalid in [
        json!(0),
        json!(-1),
        json!(1.5),
        json!(u64::MAX),
        Value::Null,
    ] {
        let mut body = update_body();
        body[field] = invalid;
        if let Ok(request) = serde_json::from_value::<UpdateRuntimeSettingsRequest>(body) {
            assert_eq!(request.validate().unwrap_err().field(), field);
        }
    }
    let mut body = update_body();
    body.as_object_mut().unwrap().remove(field);
    assert!(serde_json::from_value::<UpdateRuntimeSettingsRequest>(body).is_err());
}

#[tokio::test]
async fn settings_update_rejects_unknown_fields_without_writing() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let app = app(fixture.state());
    let initial = fixture.settings.settings.lock().unwrap().clone();
    let mut body = update_body();
    body["unknownSetting"] = json!(true);
    let response = app
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(body),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(*fixture.settings.settings.lock().unwrap(), initial);
}

#[test]
fn global_profile_can_be_omitted_but_cannot_be_cleared() {
    for field in ["openaiClientProfile", "xaiClientProfile"] {
        let mut body = update_body();
        body.as_object_mut().unwrap().remove(field);
        assert!(serde_json::from_value::<UpdateRuntimeSettingsRequest>(body.clone()).is_ok());
        body[field] = json!(null);
        assert!(serde_json::from_value::<UpdateRuntimeSettingsRequest>(body.clone()).is_err());
        body[field] = json!({"versionMode":"latest"});
        assert!(serde_json::from_value::<UpdateRuntimeSettingsRequest>(body).is_ok());
    }
}

#[tokio::test]
async fn generic_global_profiles_decode_native_providers_and_reject_legacy_conflicts() {
    let mut body = update_body();
    body["providerRequestProfiles"] = json!({
        "openai":{"preset":"desktop"},
        "xai":{"preset":"managed"},
    });
    body["openaiClientProfile"] = json!({"preset":"desktop"});
    let decoded = serde_json::from_value::<UpdateRuntimeSettingsRequest>(body.clone()).unwrap();
    assert!(decoded.provider_request_profiles.contains_key("xai"));

    body["openaiClientProfile"] = json!({"preset":"cli"});
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(body),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn settings_update_rejects_a_new_unknown_profile() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let mut body = update_body();
    body["providerRequestProfiles"] = json!({
        "plugin.unknown":{"preset":"new"}
    });

    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(body.clone()),
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    body["providerRequestProfiles"] = json!({"plugin.unknown":null});
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(body),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

fn custom_pricing() -> Value {
    json!({"multiplierBps":12500,"bands":{"standard":{"input":"3","output":"12","cacheRead":"0","cacheWrite":"0"}}})
}

#[tokio::test]
async fn pricing_routes_keep_manual_overrides_during_sync_and_reset_to_source() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let app = app(fixture.state());
    let response = app.clone().oneshot(request(Method::POST, "/api/admin/settings/pricing/update", Some(json!({
        "provider":"openai", "models":["gpt-5.4"], "change":{"action":"replace", "pricing":custom_pricing()}
    })))).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let preview = response_json(
        app.clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/pricing/sync/preview",
                None,
            ))
            .await
            .unwrap(),
    )
    .await;
    let approved = preview["data"].clone();
    let response = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/pricing/sync",
            Some(json!({"preview": approved, "models": {"openai": ["gpt-5.4"]}})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let result = response_json(
        app.clone()
            .oneshot(request(Method::GET, "/api/admin/settings/pricing", None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        result["data"]["overrides"]["openai"]["gpt-5.4"],
        custom_pricing()
    );
    assert_eq!(
        result["data"]["synced"]["openai"]["gpt-5.4"]["bands"]["standard"]["input"],
        "2.5"
    );
    assert!(result["data"]["syncedAt"].is_string());
    for _ in 0..2 {
        let response = app.clone().oneshot(request(Method::POST, "/api/admin/settings/pricing/update", Some(json!({
            "provider":"openai", "models":["gpt-5.4"], "change":{"action":"multiplier", "multiplierBps":20000}
        })))).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
    let result = response_json(
        app.clone()
            .oneshot(request(Method::GET, "/api/admin/settings/pricing", None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        result["data"]["overrides"]["openai"]["gpt-5.4"]["multiplierBps"],
        20000
    );
    let response = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/pricing/update",
            Some(json!({
                "provider":"openai", "models":["gpt-5.4"], "change":{"action":"reset"}
            })),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let result = response_json(
        app.oneshot(request(Method::GET, "/api/admin/settings/pricing", None))
            .await
            .unwrap(),
    )
    .await;
    assert!(result["data"]["overrides"]["openai"]["gpt-5.4"].is_null());
    assert!(result["data"]["synced"]["openai"]["gpt-5.4"].is_object());
}

#[tokio::test]
async fn pricing_delete_rejects_builtin_models_even_with_overrides_without_partial_writes() {
    for overridden in [false, true] {
        let fixture = AdminTestFixture::new().await;
        fixture.auth.insert_session("valid-session");
        let app = app(fixture.state());
        {
            let mut stored = fixture.settings.pricing.lock().unwrap();
            stored.synced = serde_json::from_value(json!({
                "openai": {"builtin-model": custom_pricing(), "custom-model": custom_pricing()}
            }))
            .unwrap();
            if overridden {
                stored.overrides = stored.synced.clone();
            }
        }
        let before = fixture.settings.pricing.lock().unwrap().clone();
        let revision = fixture.settings.settings.lock().unwrap().config_revision;
        for models in [
            json!(["builtin-model"]),
            json!(["custom-model", "builtin-model"]),
        ] {
            let response = app
                .clone()
                .oneshot(request(
                    Method::POST,
                    "/api/admin/settings/pricing/update",
                    Some(
                        json!({"provider":"openai", "models":models, "change":{"action":"delete"}}),
                    ),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(*fixture.settings.pricing.lock().unwrap(), before);
            assert_eq!(
                fixture.settings.settings.lock().unwrap().config_revision,
                revision
            );
        }
    }
}

#[tokio::test]
async fn pricing_delete_removes_selected_nonbuiltin_models_from_both_layers() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let app = app(fixture.state());
    {
        let mut stored = fixture.settings.pricing.lock().unwrap();
        stored.synced = serde_json::from_value(json!({
            "openai": {"shared":custom_pricing(), "synced-only":custom_pricing(), "untouched":custom_pricing()},
            "xai": {"shared":custom_pricing()}
        })).unwrap();
        stored.overrides = serde_json::from_value(json!({
            "openai": {"shared":custom_pricing(), "custom-only":custom_pricing(), "untouched":custom_pricing()},
            "xai": {"shared":custom_pricing()}
        })).unwrap();
    }
    for _ in 0..2 {
        let response = app.clone().oneshot(request(
            Method::POST,
            "/api/admin/settings/pricing/update",
            Some(json!({
                "provider":"openai", "models":["shared", "synced-only", "custom-only"], "change":{"action":"delete"}
            })),
        )).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
    let result = response_json(
        app.oneshot(request(Method::GET, "/api/admin/settings/pricing", None))
            .await
            .unwrap(),
    )
    .await;
    let expected =
        json!({"openai":{"untouched":custom_pricing()},"xai":{"shared":custom_pricing()}});
    assert_eq!(result["data"]["overrides"], expected);
    assert_eq!(result["data"]["synced"], expected);
    assert!(result["data"]["defaults"]["openai"]["builtin-model"].is_object());
}

#[tokio::test]
async fn pricing_rejects_invalid_edits_and_tampered_sync_without_writes() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let app = app(fixture.state());
    for body in [
        json!({"provider":"unknown","models":["model"],"change":{"action":"reset"}}),
        json!({"provider":"openai","models":[],"change":{"action":"reset"}}),
        json!({"provider":"openai","models":["bad model"],"change":{"action":"reset"}}),
        json!({"provider":"openai","models":["model"],"change":{"action":"multiplier","multiplierBps":1_000_001}}),
        json!({"provider":"openai","models":["model"],"change":{"action":"replace","pricing":{"multiplierBps":10000,"bands":{}}}}),
    ] {
        let scenario = body.to_string();
        let response = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/pricing/update",
                Some(body),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{scenario}");
    }
    // JSON 合同错误沿用 AdminJson 的 422，业务校验错误为 400
    let response = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/pricing/update",
            Some(json!({
                "provider":"openai","models":["model"],"change":{"action":"reset","extra":true}
            })),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let response = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/pricing/sync",
            Some(json!({"preview":{"prices":{},"skipped":[]},"models":{"openai":["gpt-5.4"]}})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let result = response_json(
        app.oneshot(request(Method::GET, "/api/admin/settings/pricing", None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(result["data"]["overrides"], json!({}));
    assert_eq!(result["data"]["synced"], json!({}));
}

#[tokio::test]
async fn pricing_sync_only_updates_selected_provider_models() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let old = custom_pricing();
    {
        let mut pricing = fixture.settings.pricing.lock().unwrap();
        pricing.synced = serde_json::from_value(json!({
            "openai": {"gpt-5.4": old, "untouched": old},
            "xai": {"gpt-5.4": old}
        }))
        .unwrap();
        pricing.overrides = serde_json::from_value(json!({"openai": {"gpt-5.4": old}})).unwrap();
    }
    let app = app(fixture.state());
    let preview = response_json(
        app.clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/pricing/sync/preview",
                None,
            ))
            .await
            .unwrap(),
    )
    .await;
    let response = app
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/pricing/sync",
            Some(json!({"preview": preview["data"], "models": {"openai": ["gpt-5.4"]}})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let pricing = fixture.settings.pricing.lock().unwrap();
    assert_eq!(
        serde_json::to_value(&pricing.synced).unwrap(),
        json!({
            "openai": {"gpt-5.4": preview["data"]["prices"]["openai"]["gpt-5.4"], "untouched": old},
            "xai": {"gpt-5.4": old}
        })
    );
    assert_eq!(
        serde_json::to_value(&pricing.overrides).unwrap(),
        json!({"openai": {"gpt-5.4": old}})
    );
}

#[tokio::test]
async fn pricing_sync_removes_only_selected_retired_source_prices() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    {
        let mut pricing = fixture.settings.pricing.lock().unwrap();
        pricing.synced = serde_json::from_value(json!({
            "openai": {"retired": custom_pricing(), "untouched": custom_pricing()}
        }))
        .unwrap();
    }
    let app = app(fixture.state());
    let preview = response_json(
        app.clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/pricing/sync/preview",
                None,
            ))
            .await
            .unwrap(),
    )
    .await;
    let response = app
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/pricing/sync",
            Some(json!({"preview": preview["data"], "models": {"openai": ["retired"]}})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let pricing = fixture.settings.pricing.lock().unwrap();
    assert_eq!(
        serde_json::to_value(&pricing.synced).unwrap(),
        json!({
            "openai": {"untouched": custom_pricing()}
        })
    );
}

#[tokio::test]
async fn pricing_sync_rejects_empty_unknown_or_oversized_selections_without_writes() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let app = app(fixture.state());
    let preview = response_json(
        app.clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/pricing/sync/preview",
                None,
            ))
            .await
            .unwrap(),
    )
    .await;
    for models in [
        json!({}),
        json!({"openai": []}),
        json!({"unknown": ["gpt-5.4"]}),
        json!({"openai": ["gpt-5.4", "missing"]}),
        json!({"openai": ["gpt-5.4"], "xai": []}),
        json!({"openai": (0..10_001).map(|index| format!("model-{index}")).collect::<Vec<_>>()}),
    ] {
        let response = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/pricing/sync",
                Some(json!({"preview": preview["data"], "models": models})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let pricing = fixture.settings.pricing.lock().unwrap();
    assert_eq!(
        *pricing,
        gateway_admin::model::pricing::StoredPricing::default()
    );
}

#[tokio::test]
async fn pricing_endpoints_require_administrator_authentication() {
    let fixture = AdminTestFixture::new().await;
    let app = app(fixture.state());
    for (method, path, body) in [
        (Method::GET, "/api/admin/settings/pricing", None),
        (
            Method::POST,
            "/api/admin/settings/pricing/update",
            Some(json!({"provider":"openai","models":["model"],"change":{"action":"reset"}})),
        ),
        (
            Method::POST,
            "/api/admin/settings/pricing/sync/preview",
            None,
        ),
        (
            Method::POST,
            "/api/admin/settings/pricing/sync",
            Some(json!({"preview":{"prices":{},"skipped":[]},"models":{"openai":["gpt-5.4"]}})),
        ),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(request(method, path, body))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
}

#[tokio::test]
async fn quota_reset_weights_omission_preserves_value_and_stale_updates_conflict() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let router = app(fixture.state());
    let weights = json!({"fiveHour": 0.5, "weekly": 2.0, "monthly": 0.0});
    let mut body = update_body();
    body["quotaResetWindowWeights"] = weights.clone();
    let response = router
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(body.clone()),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let saved = response_json(response).await["data"].clone();
    assert_eq!(saved["quotaResetWindowWeights"], weights);
    let stale = {
        let mut value = body.clone();
        value
            .as_object_mut()
            .unwrap()
            .remove("quotaResetWindowWeights");
        value
    };
    let response = router
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(stale.clone()),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let mut current = stale;
    current["configRevision"] = saved["configRevision"].clone();
    let response = router
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(current.clone()),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let saved = response_json(response).await["data"].clone();
    assert_eq!(saved["quotaResetWindowWeights"], weights);
    current["configRevision"] = saved["configRevision"].clone();
    for invalid in [
        json!(null),
        json!({}),
        json!({"fiveHour":0,"weekly":10.1,"monthly":0}),
        json!({"fiveHour":0,"weekly":1,"monthly":0,"daily":1}),
    ] {
        current["quotaResetWindowWeights"] = invalid;
        let response = router
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(current.clone()),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    let response = router
        .oneshot(request(Method::GET, "/api/admin/settings", None))
        .await
        .unwrap();
    assert_eq!(
        response_json(response).await["data"]["quotaResetWindowWeights"],
        weights
    );
}

#[tokio::test]
async fn settings_update_rejects_a_stale_version_without_replacing_the_saved_value() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let router = app(fixture.state());
    let first = router
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(update_body()),
        ))
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let first = response_json(first).await["data"].clone();
    let mut stale = update_body();
    stale["refreshMarginSeconds"] = json!(9999);
    let conflict = router
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(stale.clone()),
        ))
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let current = router
        .clone()
        .oneshot(request(Method::GET, "/api/admin/settings", None))
        .await
        .unwrap();
    assert_eq!(response_json(current).await["data"], first);
    stale["configRevision"] = first["configRevision"].clone();
    let retry = router
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(stale),
        ))
        .await
        .unwrap();
    assert_eq!(retry.status(), StatusCode::OK);
    assert_eq!(
        response_json(retry).await["data"]["refreshMarginSeconds"],
        9999
    );
}

#[tokio::test]
async fn guardian_reservation_round_trips_and_rejects_invalid_values() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let response = app(fixture.state())
        .oneshot(request(Method::GET, "/api/admin/settings", None))
        .await
        .unwrap();
    let mut revision = response_json(response).await["data"]["configRevision"].clone();
    for reserved in [1_u32, u32::MAX, 0] {
        let mut body = update_body();
        body["configRevision"] = revision;
        body["openaiGuardianReservedConcurrency"] = json!(reserved);
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response_json(response).await["data"]["openaiGuardianReservedConcurrency"],
            reserved
        );
        let response = app(fixture.state())
            .oneshot(request(Method::GET, "/api/admin/settings", None))
            .await
            .unwrap();
        let data = response_json(response).await["data"].clone();
        revision = data["configRevision"].clone();
        assert_eq!(data["openaiGuardianReservedConcurrency"], reserved);
    }
    for invalid in [json!(-1), json!(1.5), json!(4294967296_u64)] {
        let mut body = update_body();
        body["openaiGuardianReservedConcurrency"] = invalid;
        assert!(serde_json::from_value::<UpdateRuntimeSettingsRequest>(body).is_err());
    }
    let mut omitted = update_body();
    omitted
        .as_object_mut()
        .unwrap()
        .remove("openaiGuardianReservedConcurrency");
    assert!(serde_json::from_value::<UpdateRuntimeSettingsRequest>(omitted).is_err());
}

#[tokio::test]
async fn account_affinity_and_rotation_budget_round_trip_and_reject_invalid_values() {
    for (mode, rotations, ttl, action, delays) in [
        ("relaxed", 0, 1, "return_error", vec![]),
        ("preferred", 3, 24, "switch_account", vec![0]),
        ("strict", 31, 720, "retry_same_account", vec![2, 5]),
    ] {
        let fixture = AdminTestFixture::new().await;
        fixture.auth.insert_session("valid-session");
        let mut body = update_body();
        body["openaiAccountAffinity"] = json!(mode);
        body["overloadWaitAction"] = json!(action);
        body["overloadRetryDelaysSeconds"] = json!(delays);
        body["maxAccountRotations"] = json!(rotations);
        body["openaiSessionAffinityTtlHours"] = json!(ttl);
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let response = response_json(response).await;
        assert_eq!(response["data"]["openaiAccountAffinity"], mode);
        assert_eq!(response["data"]["overloadWaitAction"], action);
        assert_eq!(
            response["data"]["overloadRetryDelaysSeconds"],
            json!(delays)
        );
        assert_eq!(response["data"]["maxAccountRotations"], rotations);
        assert_eq!(response["data"]["openaiSessionAffinityTtlHours"], ttl);
    }
    // 类型错误沿用 AdminJson 的 422，合法类型越界由字段校验返回 400
    for (field, value, expected_status) in [
        (
            "openaiAccountAffinity",
            json!("unknown"),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "maxAccountRotations",
            json!(-1),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        ("maxAccountRotations", json!(32), StatusCode::BAD_REQUEST),
        (
            "maxAccountRotations",
            json!(1.5),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "openaiSessionAffinityTtlHours",
            json!(0),
            StatusCode::BAD_REQUEST,
        ),
        (
            "openaiSessionAffinityTtlHours",
            json!(721),
            StatusCode::BAD_REQUEST,
        ),
        (
            "openaiSessionAffinityTtlHours",
            json!(1.5),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let fixture = AdminTestFixture::new().await;
        fixture.auth.insert_session("valid-session");
        let mut body = update_body();
        body[field] = value;
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), expected_status, "{field}");
    }
}

#[test]
fn reset_credit_lead_minutes_requires_an_integer_within_one_day() {
    for (value, valid) in [
        (0, false),
        (1, true),
        (10, true),
        (1440, true),
        (1441, false),
    ] {
        let mut body = update_body();
        body["resetCreditLeadMinutes"] = json!(value);
        let request: UpdateRuntimeSettingsRequest = serde_json::from_value(body).unwrap();
        let result = request.validate();
        if valid {
            assert!(result.is_ok());
        } else {
            assert_eq!(result.unwrap_err().field(), "resetCreditLeadMinutes");
        }
    }
}

#[test]
fn reset_credit_weekly_threshold_accepts_unset_and_zero_to_one_hundred() {
    let mut omitted = update_body();
    omitted
        .as_object_mut()
        .unwrap()
        .remove("resetCreditMaxWeeklyRemainingPercent");
    let request: UpdateRuntimeSettingsRequest = serde_json::from_value(omitted).unwrap();
    request.validate().unwrap();
    assert!(
        request
            .values
            .reset_credit_max_weekly_remaining_percent
            .is_none()
    );
    for value in [json!(null), json!(0), json!(70), json!(100)] {
        let mut body = update_body();
        body["resetCreditMaxWeeklyRemainingPercent"] = value.clone();
        let request: UpdateRuntimeSettingsRequest = serde_json::from_value(body).unwrap();
        request.validate().unwrap();
        assert_eq!(
            serde_json::to_value(request.values.reset_credit_max_weekly_remaining_percent).unwrap(),
            value
        );
    }
    let mut body = update_body();
    body["resetCreditMaxWeeklyRemainingPercent"] = json!(101);
    let request: UpdateRuntimeSettingsRequest = serde_json::from_value(body).unwrap();
    assert_eq!(
        request.validate().unwrap_err().field(),
        "resetCreditMaxWeeklyRemainingPercent"
    );
    for value in [json!(-1), json!(70.5), json!("70")] {
        let mut body = update_body();
        body["resetCreditMaxWeeklyRemainingPercent"] = value;
        assert!(serde_json::from_value::<UpdateRuntimeSettingsRequest>(body).is_err());
    }
}

#[tokio::test]
async fn recovery_attempts_round_trip_and_reject_invalid_values() {
    for attempts in [1, 2, 3, 4, 5, 7, 31] {
        let fixture = AdminTestFixture::new().await;
        fixture.auth.insert_session("valid-session");
        let mut body = update_body();
        body["recoveryAttempts"] = json!(attempts);
        body["recoveryRotationAttempts"] = json!(if attempts == 31 { 0 } else { 1 });
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response_json(response).await["data"]["recoveryAttempts"],
            attempts
        );
        let response = app(fixture.state())
            .oneshot(request(Method::GET, "/api/admin/settings", None))
            .await
            .unwrap();
        assert_eq!(
            response_json(response).await["data"]["recoveryAttempts"],
            attempts
        );
    }
    for (value, status) in [
        (json!(0), StatusCode::BAD_REQUEST),
        (json!(32), StatusCode::BAD_REQUEST),
        (json!(-1), StatusCode::UNPROCESSABLE_ENTITY),
        (json!(1.5), StatusCode::UNPROCESSABLE_ENTITY),
        (Value::Null, StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let fixture = AdminTestFixture::new().await;
        fixture.auth.insert_session("valid-session");
        let mut body = update_body();
        body["recoveryAttempts"] = value;
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), status);
    }
    let mut omitted = update_body();
    omitted.as_object_mut().unwrap().remove("recoveryAttempts");
    let omitted: UpdateRuntimeSettingsRequest = serde_json::from_value(omitted).unwrap();
    assert_eq!(omitted.values.recovery_attempts, 4);
}

#[tokio::test]
async fn recovery_rotation_attempts_round_trip_preserve_omissions_and_validate_combined_budget() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    for rotations in [0, 1, 2, 30] {
        let current = response_json(
            app(fixture.state())
                .oneshot(request(Method::GET, "/api/admin/settings", None))
                .await
                .unwrap(),
        )
        .await;
        let mut body = update_body();
        body["configRevision"] = current["data"]["configRevision"].clone();
        body["recoveryAttempts"] = json!(1);
        body["recoveryRotationAttempts"] = json!(rotations);
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body.clone()),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response_json(response).await["data"]["recoveryRotationAttempts"],
            rotations
        );
        let current = response_json(
            app(fixture.state())
                .oneshot(request(Method::GET, "/api/admin/settings", None))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(current["data"]["recoveryRotationAttempts"], rotations);
        body["configRevision"] = current["data"]["configRevision"].clone();
        body.as_object_mut()
            .unwrap()
            .remove("recoveryRotationAttempts");
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response_json(response).await["data"]["recoveryRotationAttempts"],
            rotations
        );
    }
    for (attempts, rotations, status) in [
        (1, json!(31), StatusCode::BAD_REQUEST),
        (30, json!(2), StatusCode::BAD_REQUEST),
        (1, json!(-1), StatusCode::UNPROCESSABLE_ENTITY),
        (1, json!(1.5), StatusCode::UNPROCESSABLE_ENTITY),
        (1, json!(4294967296_u64), StatusCode::UNPROCESSABLE_ENTITY),
        (1, Value::Null, StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let mut body = update_body();
        body["recoveryAttempts"] = json!(attempts);
        body["recoveryRotationAttempts"] = rotations;
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), status);
    }
}

#[tokio::test]
async fn api_key_session_reset_recovery_round_trip_preserves_omitted_and_rejects_null() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    for enabled in [true, false] {
        let current = response_json(
            app(fixture.state())
                .oneshot(request(Method::GET, "/api/admin/settings", None))
                .await
                .unwrap(),
        )
        .await;
        let mut body = update_body();
        body["configRevision"] = current["data"]["configRevision"].clone();
        body["apiKeySessionResetRecovery"] = json!(enabled);
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body.clone()),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response_json(response).await["data"]["apiKeySessionResetRecovery"],
            enabled
        );
        let current = response_json(
            app(fixture.state())
                .oneshot(request(Method::GET, "/api/admin/settings", None))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(current["data"]["apiKeySessionResetRecovery"], enabled);
        body["configRevision"] = current["data"]["configRevision"].clone();
        body.as_object_mut()
            .unwrap()
            .remove("apiKeySessionResetRecovery");
        let response = app(fixture.state())
            .oneshot(request(
                Method::POST,
                "/api/admin/settings/update",
                Some(body),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response_json(response).await["data"]["apiKeySessionResetRecovery"],
            enabled
        );
    }
    let mut body = update_body();
    body["apiKeySessionResetRecovery"] = Value::Null;
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(body),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn window_smart_settings_round_trip_and_reject_incomplete_windows() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    let mut body = update_body();
    let mut custom =
        serde_json::to_value(gateway_core::account::SmartSchedulingConfig::default()).unwrap();
    custom["resetWeight"] = json!(2.0);
    custom["resetWindowWeights"] = json!({"fiveHour":1.0,"weekly":2.0,"monthly":0.0});
    body["smartScheduling"] = custom.clone();
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(body.clone()),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_json(response).await["data"]["smartScheduling"],
        custom
    );
    body["smartScheduling"]["resetWindowWeights"] = json!({"weekly":1});
    let response = app(fixture.state())
        .oneshot(request(
            Method::POST,
            "/api/admin/settings/update",
            Some(body),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let response = app(fixture.state())
        .oneshot(request(Method::GET, "/api/admin/settings", None))
        .await
        .unwrap();
    assert_eq!(
        response_json(response).await["data"]["smartScheduling"],
        custom
    );
}

#[test]
fn openai_transport_settings_validate_the_optional_wire_fields() {
    let mut body = update_body();
    let legacy: UpdateRuntimeSettingsRequest = serde_json::from_value(body.clone()).unwrap();
    assert!(legacy.validate().is_ok());
    assert_eq!(legacy.values.openai_request_settings, None);
    assert_eq!(legacy.values.openai_websocket_pool, None);

    body["openaiRequestSettings"] = json!({"residency": null});
    body["openaiWebsocketPool"] = json!({"fastPathBudgetMs": 15_000, "streamIdleTimeoutMs": 0});
    let request: UpdateRuntimeSettingsRequest = serde_json::from_value(body.clone()).unwrap();
    assert!(request.validate().is_ok());
    let routing = request.values.openai_request_settings.unwrap();
    assert_eq!(routing.residency, Some(None));
    assert_eq!(routing.account_routing_override, None);

    body["openaiRequestSettings"]["residency"] = json!("invalid\nvalue");
    let request: UpdateRuntimeSettingsRequest = serde_json::from_value(body.clone()).unwrap();
    assert!(request.validate().is_err());
    body["openaiRequestSettings"] = json!({});
    body["openaiWebsocketPool"]["fastPathBudgetMs"] = json!(15_001);
    let request: UpdateRuntimeSettingsRequest = serde_json::from_value(body).unwrap();
    assert!(request.validate().is_err());
}
