//! 验证亲和管理精确预览、部分结果、幂等重试与审计故障恢复

use async_trait::async_trait;
use chrono::{Duration, Utc};
use gateway_admin::{
    AffinityService,
    model::{AdminError, MutationActor, MutationContext, Revision, affinity::*},
    ports::affinity::*,
};
use gateway_core::{
    policy::CallerIdentity,
    provider_ports::{ProviderSessionObservation, SessionBindingDirective},
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

#[derive(Default)]
struct Stores {
    sessions: Mutex<BTreeMap<String, AffinitySession>>,
    operations: Mutex<BTreeMap<String, AffinityOperation>>,
    receipts: Mutex<BTreeMap<String, AffinityItemResult>>,
    unavailable: AtomicBool,
    eligible: AtomicBool,
    fail_audit: AtomicBool,
    mutations: AtomicUsize,
    permanent: AtomicBool,
}
fn unavailable() -> AdminError {
    AdminError::internal("synthetic unavailable")
}
#[async_trait]
impl AffinityBindingStore for Stores {
    async fn reset_token_round(&self, token: &AffinitySession) -> Result<(), AdminError> {
        self.sessions
            .lock()
            .unwrap()
            .remove(&format!("{}:{}", token.provider, token.reference));
        Ok(())
    }
    async fn list(&self, _: &AffinityQuery) -> Result<AffinityPage, AdminError> {
        Ok(AffinityPage {
            items: self.sessions.lock().unwrap().values().cloned().collect(),
            next_cursor: None,
            coverage: "observedOnly",
        })
    }
    async fn session(
        &self,
        provider: &str,
        reference: &str,
    ) -> Result<Option<AffinitySession>, AdminError> {
        Ok(self
            .sessions
            .lock()
            .unwrap()
            .get(&format!("{provider}:{reference}"))
            .cloned())
    }
    async fn receipt(
        &self,
        plan: &AffinityPlan,
        item: &AffinityPlanItem,
    ) -> Result<Option<AffinityItemResult>, AdminError> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(unavailable());
        }
        Ok(self
            .receipts
            .lock()
            .unwrap()
            .get(&format!("{}:{}", plan.operation_id, item.key()))
            .cloned())
    }
    async fn apply(
        &self,
        plan: &AffinityPlan,
        item: &AffinityPlanItem,
        rejection: Option<&str>,
    ) -> Result<AffinityItemResult, AdminError> {
        if let Some(receipt) = self.receipt(plan, item).await? {
            return Ok(receipt);
        }
        let status = if plan.expires_at <= Utc::now() || rejection.is_some() {
            "rejected"
        } else if item.session.reference == "conflict" {
            "conflict"
        } else {
            self.mutations.fetch_add(1, Ordering::SeqCst);
            "applied"
        };
        let result = AffinityItemResult {
            provider: item.session.provider.clone(),
            reference: item.session.reference.clone(),
            status: status.into(),
            message: status.into(),
            audit_recorded: false,
        };
        self.receipts.lock().unwrap().insert(
            format!("{}:{}", plan.operation_id, item.key()),
            result.clone(),
        );
        Ok(result)
    }
}
#[async_trait]
impl AffinityJournalStore for Stores {
    async fn permanent_bindings(&self) -> Result<Vec<PermanentAffinityItem>, AdminError> {
        Ok(vec![])
    }
    async fn permanent_account(
        &self,
        _: &gateway_core::policy::NewApiTokenIdentity,
    ) -> Result<Option<String>, AdminError> {
        Ok(self
            .permanent
            .load(Ordering::SeqCst)
            .then(|| "acct_a".to_owned()))
    }
    async fn save_permanent_binding(
        &self,
        _: &MutationContext,
        _: &PermanentAffinityUpdate,
    ) -> Result<Revision, AdminError> {
        Revision::new(1).map_err(|_| unavailable())
    }
    async fn newapi_affinity(
        &self,
        _: Option<&gateway_core::policy::NewApiTokenIdentity>,
    ) -> Result<NewApiAffinityView, AdminError> {
        unreachable!("unexpected rule lookup")
    }
    async fn save_newapi_affinity(
        &self,
        _: &MutationContext,
        _: &NewApiAffinityUpdate,
    ) -> Result<Revision, AdminError> {
        unreachable!("invalid rule reached storage")
    }
    async fn sources(&self) -> Result<Vec<IdentitySource>, AdminError> {
        Ok(vec![])
    }
    async fn save_source(
        &self,
        _: &MutationContext,
        _: IdentitySource,
    ) -> Result<Revision, AdminError> {
        Revision::new(1).map_err(|_| unavailable())
    }
    async fn eligible_target(
        &self,
        _: &AffinitySession,
        _: Option<&str>,
    ) -> Result<bool, AdminError> {
        Ok(self.eligible.load(Ordering::SeqCst))
    }
    async fn create_plan(
        &self,
        _: &MutationContext,
        plan: AffinityPlan,
    ) -> Result<AffinityOperation, AdminError> {
        let operation = AffinityOperation {
            plan,
            results: BTreeMap::new(),
        };
        self.operations
            .lock()
            .unwrap()
            .insert(operation.plan.operation_id.clone(), operation.clone());
        Ok(operation)
    }
    async fn operation(&self, id: &str) -> Result<Option<AffinityOperation>, AdminError> {
        Ok(self.operations.lock().unwrap().get(id).cloned())
    }
    async fn history(&self) -> Result<Vec<AffinityOperation>, AdminError> {
        Ok(self.operations.lock().unwrap().values().cloned().collect())
    }
    async fn record_result(
        &self,
        _: &MutationContext,
        id: &str,
        result: &AffinityItemResult,
    ) -> Result<AffinityItemResult, AdminError> {
        if self.fail_audit.load(Ordering::SeqCst) {
            return Err(unavailable());
        }
        let mut operations = self.operations.lock().unwrap();
        let operation = operations.get_mut(id).unwrap();
        let key = result.key();
        let mut result = operation
            .results
            .get(&key)
            .filter(|existing| existing.status != "failed")
            .cloned()
            .unwrap_or_else(|| result.clone());
        result.audit_recorded = true;
        operation.results.insert(key, result.clone());
        Ok(result)
    }
}
fn context() -> MutationContext {
    MutationContext {
        actor: MutationActor::System,
        request_id: "affinity-test".into(),
    }
}
fn session(provider: &str, reference: &str) -> AffinitySession {
    AffinitySession {
        reference: reference.into(),
        provider: provider.into(),
        observation: ProviderSessionObservation {
            token_name: None,
            binding_scope: Default::default(),
            caller: CallerIdentity::Direct {
                key_id: "key_direct".into(),
            },
            client_key_id: "key_direct".into(),
            request_id: "req_a".into(),
            actual_account_id: "acct_a".into(),
        },
        account_id: "acct_a".into(),
        revision: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        directive: None,
        first_observed_at: Utc::now(),
        last_admission_at: Utc::now(),
        expires_at: Utc::now() + Duration::hours(1),
        active: false,
        manual_target: false,
    }
}
fn fixture() -> (Arc<Stores>, AffinityService) {
    let stores = Arc::new(Stores::default());
    stores.eligible.store(true, Ordering::SeqCst);
    for session in [
        session("openai", "same"),
        session("other", "same"),
        session("openai", "conflict"),
    ] {
        stores.sessions.lock().unwrap().insert(
            format!("{}:{}", session.provider, session.reference),
            session,
        );
    }
    let service = AffinityService::new(
        AffinityStorePorts {
            bindings: stores.clone(),
            journal: stores.clone(),
        },
        Arc::new(super::NoopSnapshot),
    );
    (stores, service)
}

#[tokio::test]
async fn newapi_rules_reject_invalid_identity_limits_and_missing_target_before_storage() {
    use gateway_admin::model::AdminErrorKind;
    use gateway_core::policy::{NewApiTokenAffinityConfig, NewApiTokenIdentity};
    let (_, service) = fixture();
    let identity = NewApiTokenIdentity {
        source_id: uuid::Uuid::new_v4().to_string(),
        user_id: "1".into(),
        token_id: "2".into(),
    };
    let mut update = NewApiAffinityUpdate {
        identity: Some(identity),
        client_key_id: None,
        config: Some(NewApiTokenAffinityConfig {
            enabled: true,
            request_limit: 50,
            initial_account: None,
            target_account: None,
            allow_failure_fallback: false,
        }),
    };
    assert_eq!(
        service
            .save_newapi_affinity(&context(), update.clone())
            .await
            .unwrap_err()
            .kind(),
        AdminErrorKind::Invalid
    );
    update.config.as_mut().unwrap().enabled = false;
    update.config.as_mut().unwrap().initial_account = Some("acct_a".into());
    assert_eq!(
        service
            .save_newapi_affinity(&context(), update.clone())
            .await
            .unwrap_err()
            .kind(),
        AdminErrorKind::Invalid
    );
    update.config.as_mut().unwrap().initial_account = None;
    update.config.as_mut().unwrap().enabled = true;
    update.config.as_mut().unwrap().target_account = Some("acct_a".into());
    assert_eq!(
        service
            .save_newapi_affinity(&context(), update.clone())
            .await
            .unwrap_err()
            .kind(),
        AdminErrorKind::Invalid
    );
    update.client_key_id = Some("key_a".into());
    update.config.as_mut().unwrap().request_limit = 0;
    assert_eq!(
        service
            .save_newapi_affinity(&context(), update.clone())
            .await
            .unwrap_err()
            .kind(),
        AdminErrorKind::Invalid
    );
    update.identity.as_mut().unwrap().token_id = "01".into();
    update.config = None;
    assert_eq!(
        service
            .save_newapi_affinity(&context(), update)
            .await
            .unwrap_err()
            .kind(),
        AdminErrorKind::Invalid
    );
}
async fn preview(
    service: &AffinityService,
    references: &[(&str, &str)],
    directive: SessionBindingDirective,
) -> AffinityOperation {
    service
        .preview(
            &context(),
            AffinityPreviewRequest {
                operation_id: uuid::Uuid::new_v4().to_string(),
                directive,
                selection: references
                    .iter()
                    .map(|(provider, reference)| AffinitySelection {
                        provider: (*provider).into(),
                        reference: (*reference).into(),
                        revision: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                    })
                    .collect(),
            },
        )
        .await
        .unwrap()
}
#[tokio::test]
async fn releasing_permanent_binding_resets_only_the_expected_token_round() {
    let (stores, service) = fixture();
    stores.permanent.store(true, Ordering::SeqCst);
    let caller = CallerIdentity::NewApi {
        source_id: "b7bb7de9-7b06-4caa-8070-352af86a8a4a".into(),
        user_id: "1".into(),
        token_id: "2".into(),
    };
    let reference =
        gateway_core::provider_ports::ProviderSessionAffinityKey::newapi_token_primary(&caller)
            .unwrap();
    let mut token = session("openai", reference.expose_to_store());
    token.observation.caller = caller.clone();
    token.observation.binding_scope = gateway_core::provider_ports::ProviderAffinityScope::Token;
    token.manual_target = true;
    let key = format!("openai:{}", token.reference);
    stores.sessions.lock().unwrap().insert(key.clone(), token);
    let mut update = PermanentAffinityUpdate {
        identity: gateway_core::policy::NewApiTokenIdentity::from_caller(&caller).unwrap(),
        account_id: None,
        client_key_id: None,
        expected_account_id: Some("acct_stale".into()),
    };
    assert!(
        service
            .save_permanent_binding(&context(), update.clone())
            .await
            .is_err()
    );
    assert!(stores.sessions.lock().unwrap().contains_key(&key));
    update.expected_account_id = Some("acct_a".into());
    service
        .save_permanent_binding(&context(), update)
        .await
        .unwrap();
    let sessions = stores.sessions.lock().unwrap();
    assert!(!sessions.contains_key(&key));
    assert!(sessions.contains_key("openai:same"));
}

#[tokio::test]
async fn permanent_binding_rejects_preview_and_rechecks_existing_plan_on_apply() {
    let (stores, service) = fixture();
    let mut entry = session("openai", "permanent");
    entry.observation.caller = CallerIdentity::NewApi {
        source_id: uuid::Uuid::new_v4().to_string(),
        user_id: "1".into(),
        token_id: "2".into(),
    };
    stores
        .sessions
        .lock()
        .unwrap()
        .insert("openai:permanent".into(), entry);
    let operation = preview(
        &service,
        &[("openai", "permanent")],
        SessionBindingDirective::Clear,
    )
    .await;
    stores.permanent.store(true, Ordering::SeqCst);
    let blocked = preview(
        &service,
        &[("openai", "permanent")],
        SessionBindingDirective::Clear,
    )
    .await;
    assert!(blocked.plan.items[0].rejection.is_some());
    let result = service
        .apply(&context(), &operation.plan.operation_id)
        .await
        .unwrap();
    assert_eq!(result.results.values().next().unwrap().status, "rejected");
    assert_eq!(stores.mutations.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn exact_preview_partial_results_and_retries_keep_provider_namespaces_separate() {
    let (stores, service) = fixture();
    let operation = preview(
        &service,
        &[
            ("openai", "same"),
            ("other", "same"),
            ("openai", "conflict"),
        ],
        SessionBindingDirective::Clear,
    )
    .await;
    assert_eq!(stores.mutations.load(Ordering::SeqCst), 0);
    let result = service
        .apply(&context(), &operation.plan.operation_id)
        .await
        .unwrap();
    assert_eq!(result.results.len(), 3);
    assert_eq!(result.results["openai:same"].status, "applied");
    assert_eq!(result.results["other:same"].status, "applied");
    assert_eq!(result.results["openai:conflict"].status, "conflict");
    service
        .apply(&context(), &operation.plan.operation_id)
        .await
        .unwrap();
    assert_eq!(stores.mutations.load(Ordering::SeqCst), 2);
}
#[tokio::test]
async fn receipt_recovers_applied_change_after_audit_failure_expiry_and_eligibility_revocation() {
    let (stores, service) = fixture();
    let operation = preview(
        &service,
        &[("openai", "same")],
        SessionBindingDirective::Reassign,
    )
    .await;
    stores.fail_audit.store(true, Ordering::SeqCst);
    let first = service
        .apply(&context(), &operation.plan.operation_id)
        .await
        .unwrap();
    assert_eq!(first.results["openai:same"].status, "applied");
    assert!(!first.results["openai:same"].audit_recorded);
    stores.eligible.store(false, Ordering::SeqCst);
    stores.fail_audit.store(false, Ordering::SeqCst);
    stores
        .operations
        .lock()
        .unwrap()
        .get_mut(&operation.plan.operation_id)
        .unwrap()
        .plan
        .expires_at = Utc::now() - Duration::seconds(1);
    let recovered = service
        .apply(&context(), &operation.plan.operation_id)
        .await
        .unwrap();
    assert_eq!(recovered.results["openai:same"].status, "applied");
    assert!(recovered.results["openai:same"].audit_recorded);
    assert_eq!(stores.mutations.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn expired_preview_never_mutates_and_redis_outage_is_a_retryable_item_result() {
    let (stores, service) = fixture();
    let operation = preview(
        &service,
        &[("openai", "same")],
        SessionBindingDirective::Clear,
    )
    .await;
    stores.unavailable.store(true, Ordering::SeqCst);
    let result = service
        .apply(&context(), &operation.plan.operation_id)
        .await
        .unwrap();
    assert_eq!(result.results["openai:same"].status, "failed");
    stores.unavailable.store(false, Ordering::SeqCst);
    stores
        .operations
        .lock()
        .unwrap()
        .get_mut(&operation.plan.operation_id)
        .unwrap()
        .plan
        .expires_at = Utc::now() - Duration::seconds(1);
    // 清除故障结果模拟持久层允许 failed 被后续终态更新
    stores
        .operations
        .lock()
        .unwrap()
        .get_mut(&operation.plan.operation_id)
        .unwrap()
        .results
        .clear();
    let result = service
        .apply(&context(), &operation.plan.operation_id)
        .await
        .unwrap();
    assert_eq!(result.results["openai:same"].status, "rejected");
    assert_eq!(stores.mutations.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn preview_rejects_stale_and_duplicate_selections_and_validates_target() {
    let (stores, service) = fixture();
    for selection in [
        vec![AffinitySelection {
            provider: "openai".into(),
            reference: "same".into(),
            revision: "old".into(),
        }],
        vec![
            AffinitySelection {
                provider: "openai".into(),
                reference: "same".into(),
                revision: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()
            };
            2
        ],
        vec![],
    ] {
        assert!(
            service
                .preview(
                    &context(),
                    AffinityPreviewRequest {
                        operation_id: uuid::Uuid::new_v4().to_string(),
                        selection,
                        directive: SessionBindingDirective::Clear
                    }
                )
                .await
                .is_err()
        );
    }
    stores.eligible.store(false, Ordering::SeqCst);
    let operation = preview(
        &service,
        &[("openai", "same")],
        SessionBindingDirective::Target {
            account_id: "acct_outside_scope".into(),
        },
    )
    .await;
    assert!(operation.plan.items[0].rejection.is_some());
    assert_eq!(
        service
            .apply(&context(), &operation.plan.operation_id)
            .await
            .unwrap()
            .results["openai:same"]
            .status,
        "rejected"
    );
    assert_eq!(stores.mutations.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn invalid_management_inputs_fail_before_store_access() {
    let (_, service) = fixture();
    for query in [
        AffinityQuery {
            mode: Some("unknown".into()),
            ..Default::default()
        },
        AffinityQuery {
            status: Some("unknown".into()),
            ..Default::default()
        },
        AffinityQuery {
            reference: Some("invalid:reference".into()),
            ..Default::default()
        },
    ] {
        assert!(service.list(&query).await.is_err());
    }
    assert!(
        service
            .apply(&context(), "invalid-operation")
            .await
            .is_err()
    );
    let selection = vec![AffinitySelection {
        provider: "openai".into(),
        reference: "same".into(),
        revision: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
    }];
    assert!(
        service
            .preview(
                &context(),
                AffinityPreviewRequest {
                    operation_id: uuid::Uuid::new_v4().to_string(),
                    selection,
                    directive: SessionBindingDirective::Target {
                        account_id: "".into()
                    }
                }
            )
            .await
            .is_err()
    );
}

#[test]
fn scope_filter_distinguishes_token_primary_and_legacy_session_observations() {
    use gateway_core::provider_ports::ProviderAffinityScope;
    let mut item = session("openai", "scope-filter");
    let mut legacy = serde_json::to_value(&item.observation).unwrap();
    legacy.as_object_mut().unwrap().remove("bindingScope");
    item.observation = serde_json::from_value(legacy).unwrap();
    let query = |scope| AffinityQuery {
        binding_scope: Some(scope),
        ..Default::default()
    };
    assert!(query(ProviderAffinityScope::Session).matches(&item));
    assert!(!query(ProviderAffinityScope::Token).matches(&item));
    item.observation.binding_scope = ProviderAffinityScope::Token;
    assert!(query(ProviderAffinityScope::Token).matches(&item));
    assert!(!query(ProviderAffinityScope::Session).matches(&item));
    assert!(AffinityQuery::default().matches(&item));
}

#[tokio::test]
async fn newapi_session_operations_follow_token_manual_target_but_token_primary_can_be_managed() {
    use gateway_core::provider_ports::{ProviderAffinityScope, ProviderSessionAffinityKey};
    let (stores, service) = fixture();
    let caller = CallerIdentity::NewApi {
        source_id: "source".into(),
        user_id: "1".into(),
        token_id: "2".into(),
    };
    let token_reference = ProviderSessionAffinityKey::newapi_token_primary(&caller)
        .unwrap()
        .expose_to_store()
        .to_owned();
    {
        let mut sessions = stores.sessions.lock().unwrap();
        let item = sessions.get_mut("openai:same").unwrap();
        item.observation.caller = caller.clone();
        item.observation.binding_scope = ProviderAffinityScope::Session;
        let mut token = item.clone();
        token.reference = token_reference.clone();
        token.observation.binding_scope = ProviderAffinityScope::Token;
        token.manual_target = false;
        sessions.insert(format!("openai:{token_reference}"), token);
    }
    for manual_target in [false, true] {
        stores
            .sessions
            .lock()
            .unwrap()
            .get_mut(&format!("openai:{token_reference}"))
            .unwrap()
            .manual_target = manual_target;
        let op = preview(
            &service,
            &[("openai", "same")],
            SessionBindingDirective::Clear,
        )
        .await;
        assert_eq!(op.plan.items[0].rejection.is_some(), manual_target);
        let result = service
            .apply(&context(), &op.plan.operation_id)
            .await
            .unwrap();
        assert_eq!(
            result.results["openai:same"].status,
            if manual_target { "rejected" } else { "applied" }
        );
    }
    let token_op = preview(
        &service,
        &[("openai", &token_reference)],
        SessionBindingDirective::Target {
            account_id: "acct_b".into(),
        },
    )
    .await;
    assert!(token_op.plan.items[0].rejection.is_none());
    assert_eq!(
        service
            .apply(&context(), &token_op.plan.operation_id)
            .await
            .unwrap()
            .results[&format!("openai:{token_reference}")]
            .status,
        "applied"
    );
    assert_eq!(stores.mutations.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn token_status_filters_require_manual_target_and_pending_changes() {
    use gateway_core::provider_ports::ProviderAffinityScope;
    let (_, service) = fixture();
    let query = |value: &str| AffinityQuery {
        status: Some(value.into()),
        ..Default::default()
    };
    let mut item = session("openai", "routing-status");
    item.observation.binding_scope = ProviderAffinityScope::Token;
    // 未手动指定时记录账号不代表当前偏好，不参与 primary/spillover 误导显示
    assert!(!query("primary").matches(&item));
    assert!(!query("spillover").matches(&item));
    item.manual_target = true;
    assert!(query("primary").matches(&item));
    assert!(!query("spillover").matches(&item));
    service.list(&query("primary")).await.unwrap();
    service.list(&query("spillover")).await.unwrap();
    item.observation.actual_account_id = "acct_b".into();
    assert!(query("spillover").matches(&item));
    assert!(query("bound").matches(&item));
    assert!(!query("primary").matches(&item));
    item.directive = Some(SessionBindingDirective::Reassign);
    assert!(query("pending").matches(&item));
    assert!(!query("spillover").matches(&item));
    item.directive = None;
    item.observation.binding_scope = ProviderAffinityScope::Session;
    assert!(!query("spillover").matches(&item));
}

#[test]
fn affinity_session_manual_target_defaults_false_and_omits_false_on_serialization() {
    let item = session("openai", "manual-serialization");
    assert!(!item.manual_target);
    let mut value = serde_json::to_value(&item).unwrap();
    assert!(value.get("manualTarget").is_none());
    value
        .as_object_mut()
        .unwrap()
        .insert("manualTarget".into(), true.into());
    let restored: AffinitySession = serde_json::from_value(value.clone()).unwrap();
    assert!(restored.manual_target);
    assert_eq!(
        serde_json::to_value(&restored).unwrap()["manualTarget"],
        true
    );
    value.as_object_mut().unwrap().remove("manualTarget");
    let legacy: AffinitySession = serde_json::from_value(value).unwrap();
    assert!(!legacy.manual_target);
}

#[test]
fn affinity_plan_and_legacy_snapshot_deserialize_missing_manual_target() {
    let item = session("openai", "legacy-snapshot");
    let plan = AffinityPlan {
        operation_id: uuid::Uuid::new_v4().to_string(),
        directive: SessionBindingDirective::Clear,
        items: vec![AffinityPlanItem {
            session: item,
            next_revision: "b".repeat(32),
            rejection: None,
        }],
        created_at: Utc::now(),
        expires_at: Utc::now() + Duration::minutes(15),
    };
    let mut value = serde_json::to_value(&plan).unwrap();
    assert!(value["items"][0]["session"].get("manualTarget").is_none());
    let restored: AffinityPlan = serde_json::from_value(value.clone()).unwrap();
    assert!(!restored.items[0].session.manual_target);
    value["items"][0]["session"]["manualTarget"] = true.into();
    let restored: AffinityPlan = serde_json::from_value(value).unwrap();
    assert!(restored.items[0].session.manual_target);
}
