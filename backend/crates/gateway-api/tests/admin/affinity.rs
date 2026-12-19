//! 验证亲和管理的管理员认证、服务未装配边界与列表展示投影

use super::AdminTestFixture;
use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use tower::ServiceExt as _;

#[tokio::test]
async fn every_affinity_route_requires_admin_and_reports_unavailable_optional_service() {
    let fixture = AdminTestFixture::new().await;
    fixture.auth.insert_session("valid-session");
    for (method, path, body) in [
        ("GET", "permanent", ""),
        (
            "POST",
            "permanent",
            r#"{"identity":{"sourceId":"source","userId":"1","tokenId":"2"},"clientKeyId":null,"accountId":null,"expectedAccountId":null}"#,
        ),
        ("GET", "sessions", ""),
        ("GET", "sources", ""),
        ("GET", "operations", ""),
        ("GET", "newapi-rule", ""),
        (
            "POST",
            "newapi-rule",
            r#"{"identity":null,"clientKeyId":null,"config":{"enabled":false,"requestLimit":50,"targetAccount":null}}"#,
        ),
        (
            "POST",
            "sources/save",
            r#"{"id":"b7bb7de9-7b06-4caa-8070-352af86a8a4a","name":"fixture","enabled":true}"#,
        ),
        (
            "POST",
            "preview",
            r#"{"operationId":"b7bb7de9-7b06-4caa-8070-352af86a8a4a","selection":[],"directive":{"action":"clear"}}"#,
        ),
        (
            "POST",
            "apply",
            r#"{"operationId":"b7bb7de9-7b06-4caa-8070-352af86a8a4a"}"#,
        ),
    ] {
        for (cookie, expected) in [
            ("", StatusCode::UNAUTHORIZED),
            ("cpr_session=valid-session", StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let response = crate::openai::api_router_with_admin(fixture.services.clone())
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(format!("/api/admin/affinity/{path}"))
                        .header(header::COOKIE, cookie)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{method} {path}");
        }
    }
}

use async_trait::async_trait;
use gateway_admin::{
    model::{AdminError, MutationContext, Revision, affinity::*},
    ports::affinity::*,
};
use std::sync::Arc;

#[derive(Default)]
struct NamedBindings {
    saved_rule: std::sync::Mutex<Option<NewApiAffinityUpdate>>,
}
#[async_trait]
impl AffinityBindingStore for NamedBindings {
    async fn reset_token_round(&self, _: &AffinitySession) -> Result<(), AdminError> {
        Ok(())
    }
    async fn list(&self, _: &AffinityQuery) -> Result<AffinityPage, AdminError> {
        let now = chrono::Utc::now();
        Ok(AffinityPage {
            items: [Some("开发用 Key".to_owned()), None]
                .into_iter()
                .enumerate()
                .map(|(index, token_name)| AffinitySession {
                    reference: format!("binding-{index}"),
                    provider: "openai".into(),
                    observation: gateway_core::provider_ports::ProviderSessionObservation {
                        token_name,
                        binding_scope: gateway_core::provider_ports::ProviderAffinityScope::Token,
                        caller: gateway_core::policy::CallerIdentity::NewApi {
                            source_id: "source".into(),
                            user_id: "1".into(),
                            token_id: index.to_string(),
                        },
                        client_key_id: "shared-key".into(),
                        request_id: "req_fixture".into(),
                        actual_account_id: "acct_recent".into(),
                    },
                    account_id: "acct_primary".into(),
                    revision: "revision".into(),
                    directive: None,
                    first_observed_at: now,
                    last_admission_at: now,
                    expires_at: now + chrono::Duration::hours(1),
                    active: false,
                    manual_target: index == 0,
                })
                .collect(),
            next_cursor: Some("next-page".into()),
            coverage: "observedOnly",
        })
    }
    async fn session(&self, _: &str, _: &str) -> Result<Option<AffinitySession>, AdminError> {
        panic!("unused session lookup")
    }
    async fn receipt(
        &self,
        _: &AffinityPlan,
        _: &AffinityPlanItem,
    ) -> Result<Option<AffinityItemResult>, AdminError> {
        panic!("unused receipt")
    }
    async fn apply(
        &self,
        _: &AffinityPlan,
        _: &AffinityPlanItem,
        _: Option<&str>,
    ) -> Result<AffinityItemResult, AdminError> {
        panic!("unused mutation")
    }
}
#[async_trait]
impl AffinityJournalStore for NamedBindings {
    async fn permanent_bindings(&self) -> Result<Vec<PermanentAffinityItem>, AdminError> {
        Ok(vec![PermanentAffinityItem {
            identity: gateway_core::policy::NewApiTokenIdentity {
                source_id: "b7bb7de9-7b06-4caa-8070-352af86a8a4a".into(),
                user_id: "1".into(),
                token_id: "2".into(),
            },
            account_id: "acct_a".into(),
            client_key_id: "key_fixture".into(),
            updated_at: chrono::Utc::now(),
            account_name: Some("fixture".into()),
            account_enabled: true,
        }])
    }
    async fn permanent_account(
        &self,
        _: &gateway_core::policy::NewApiTokenIdentity,
    ) -> Result<Option<String>, AdminError> {
        Ok(None)
    }
    async fn save_permanent_binding(
        &self,
        _: &MutationContext,
        update: &PermanentAffinityUpdate,
    ) -> Result<Revision, AdminError> {
        assert_eq!(update.account_id.as_deref(), Some("acct_a"));
        assert_eq!(update.identity.token_id, "2");
        Ok(Revision::new(1).unwrap())
    }
    async fn newapi_affinity(
        &self,
        identity: Option<&gateway_core::policy::NewApiTokenIdentity>,
    ) -> Result<NewApiAffinityView, AdminError> {
        Ok(NewApiAffinityView {
            default: Default::default(),
            override_config: identity.map(|_| gateway_core::policy::NewApiTokenAffinityConfig {
                enabled: false,
                request_limit: 7,
                initial_account: None,
                target_account: None,
                allow_failure_fallback: true,
            }),
        })
    }
    async fn save_newapi_affinity(
        &self,
        _: &MutationContext,
        update: &NewApiAffinityUpdate,
    ) -> Result<Revision, AdminError> {
        *self.saved_rule.lock().unwrap() = Some(update.clone());
        Ok(Revision::new(1).unwrap())
    }
    async fn sources(&self) -> Result<Vec<IdentitySource>, AdminError> {
        panic!("unused sources")
    }
    async fn save_source(
        &self,
        _: &MutationContext,
        _: IdentitySource,
    ) -> Result<Revision, AdminError> {
        panic!("unused source mutation")
    }
    async fn eligible_target(
        &self,
        _: &AffinitySession,
        _: Option<&str>,
    ) -> Result<bool, AdminError> {
        panic!("unused target lookup")
    }
    async fn create_plan(
        &self,
        _: &MutationContext,
        _: AffinityPlan,
    ) -> Result<AffinityOperation, AdminError> {
        panic!("unused plan mutation")
    }
    async fn operation(&self, _: &str) -> Result<Option<AffinityOperation>, AdminError> {
        panic!("unused operation lookup")
    }
    async fn history(&self) -> Result<Vec<AffinityOperation>, AdminError> {
        panic!("unused history")
    }
    async fn record_result(
        &self,
        _: &MutationContext,
        _: &str,
        _: &AffinityItemResult,
    ) -> Result<AffinityItemResult, AdminError> {
        panic!("unused audit mutation")
    }
}

#[tokio::test]
async fn permanent_binding_api_checks_key_and_returns_display_time_without_a_session() {
    let store = Arc::new(NamedBindings::default());
    let fixture = AdminTestFixture::with_affinity(AffinityStorePorts {
        bindings: store.clone(),
        journal: store,
    })
    .await;
    fixture.auth.insert_session("valid-session");
    let router = crate::openai::api_router_with_admin(fixture.services);
    let request = || {
        Request::builder()
            .uri("/api/admin/affinity/permanent")
            .header(header::COOKIE, "cpr_session=valid-session")
    };
    let response = router
        .clone()
        .oneshot(request().body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 10240)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let item = &body["data"]["items"][0];
    assert!(item["updatedAtDisplay"].is_string());
    assert_eq!(item["accountName"], "fixture");
    for (key, status) in [
        (None, StatusCode::BAD_REQUEST),
        (Some("key_fixture"), StatusCode::OK),
    ] {
        let body = serde_json::json!({ "identity": item["identity"], "accountId": "acct_a", "clientKeyId": key, "expectedAccountId": null });
        let response = router
            .clone()
            .oneshot(
                request()
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
    }
}

#[tokio::test]
async fn newapi_rule_api_reads_by_identity_and_rejects_invalid_configuration() {
    let store = Arc::new(NamedBindings::default());
    let fixture = AdminTestFixture::with_affinity(AffinityStorePorts {
        bindings: store.clone(),
        journal: store.clone(),
    })
    .await;
    fixture.auth.insert_session("valid-session");
    let router = crate::openai::api_router_with_admin(fixture.services);
    let response = router.clone().oneshot(Request::builder()
        .uri("/api/admin/affinity/newapi-rule?sourceId=b7bb7de9-7b06-4caa-8070-352af86a8a4a&userId=1&tokenId=2")
        .header(header::COOKIE, "cpr_session=valid-session")
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["data"]["default"]["requestLimit"], 50);
    assert!(body["data"]["default"]["initialAccount"].is_null());
    assert_eq!(body["data"]["overrideConfig"]["requestLimit"], 7);
    assert!(body["data"]["overrideConfig"]["initialAccount"].is_null());
    assert_eq!(body["data"]["default"]["allowFailureFallback"], false);
    assert_eq!(body["data"]["overrideConfig"]["allowFailureFallback"], true);
    for (config, expected) in [
        (
            r#"{"enabled":false,"requestLimit":50,"targetAccount":null}"#,
            false,
        ),
        (
            r#"{"enabled":false,"requestLimit":50,"initialAccount":"acct_a","targetAccount":null,"allowFailureFallback":true}"#,
            true,
        ),
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/admin/affinity/newapi-rule")
                    .header(header::COOKIE, "cpr_session=valid-session")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(format!(
                        r#"{{"identity":null,"clientKeyId":null,"config":{config}}}"#
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let update = store.saved_rule.lock().unwrap().take().unwrap();
        assert_eq!(update.config.unwrap().allow_failure_fallback, expected);
    }
    let response = router.clone().oneshot(Request::builder().method("POST")
        .uri("/api/admin/affinity/newapi-rule")
        .header(header::COOKIE, "cpr_session=valid-session")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"identity":{"sourceId":"b7bb7de9-7b06-4caa-8070-352af86a8a4a","userId":"1","tokenId":"2"},"clientKeyId":null,"config":{"enabled":false,"requestLimit":50,"initialAccount":"acct_a","targetAccount":null}}"#)).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = router.oneshot(Request::builder().method("POST")
        .uri("/api/admin/affinity/newapi-rule")
        .header(header::COOKIE, "cpr_session=valid-session")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"identity":null,"clientKeyId":null,"config":{"enabled":true,"requestLimit":0,"targetAccount":null}}"#)).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn affinity_list_projects_optional_name_outside_strict_observation_and_keeps_time_and_cursor()
{
    let store = Arc::new(NamedBindings::default());
    let fixture = AdminTestFixture::with_affinity(AffinityStorePorts {
        bindings: store.clone(),
        journal: store,
    })
    .await;
    fixture.auth.insert_session("valid-session");
    let response = crate::openai::api_router_with_admin(fixture.services)
        .oneshot(
            Request::builder()
                .uri("/api/admin/affinity/sessions?mode=newApi&bindingScope=token")
                .header(header::COOKIE, "cpr_session=valid-session")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let page = &body["data"];
    assert_eq!(page["coverage"], "observedOnly");
    assert_eq!(page["nextCursor"], "next-page");
    assert_eq!(page["items"][0]["tokenName"], "开发用 Key");
    assert!(page["items"][1]["tokenName"].is_null());
    for (index, item) in page["items"].as_array().unwrap().iter().enumerate() {
        assert!(item["observation"].get("tokenName").is_none());
        assert_eq!(item["accountId"], "acct_primary");
        if index == 0 {
            assert_eq!(item["manualTarget"], true);
        } else {
            assert!(item.get("manualTarget").is_none());
        }
        assert_eq!(item["observation"]["actualAccountId"], "acct_recent");
        assert!(item["lastAdmissionAtDisplay"].is_string());
        assert!(item["expiresAtDisplay"].is_string());
    }
}
