//! 亲和操作的精确预览、重复执行与逐项审计协调

use super::publish_committed;
use crate::{
    model::{AdminError, MutationContext, affinity::*},
    ports::affinity::AffinityStorePorts,
};
use chrono::{Duration, Utc};
use gateway_core::{
    account::ProviderAccountId,
    provider_ports::{ProviderSessionAffinityKey, SessionBindingDirective},
    routing::ProviderKind,
    runtime::SnapshotControl,
};
use std::{collections::BTreeSet, sync::Arc};

#[derive(Clone)]
pub struct AffinityService {
    stores: AffinityStorePorts,
    snapshot: Arc<dyn SnapshotControl>,
}

impl AffinityService {
    pub fn new(stores: AffinityStorePorts, snapshot: Arc<dyn SnapshotControl>) -> Self {
        Self { stores, snapshot }
    }

    pub async fn permanent_bindings(&self) -> Result<PermanentAffinityList, AdminError> {
        Ok(PermanentAffinityList {
            items: self.stores.journal.permanent_bindings().await?,
        })
    }

    pub async fn save_permanent_binding(
        &self,
        context: &MutationContext,
        update: PermanentAffinityUpdate,
    ) -> Result<(), AdminError> {
        if !update.identity.is_valid()
            || update
                .account_id
                .as_ref()
                .is_some_and(|id| ProviderAccountId::new(id.clone()).is_err())
            || update
                .expected_account_id
                .as_ref()
                .is_some_and(|id| ProviderAccountId::new(id.clone()).is_err())
            || (update.account_id.is_some()
                && update.client_key_id.as_deref().is_none_or(str::is_empty))
        {
            return Err(AdminError::invalid("永久绑定参数无效"));
        }
        if update.account_id.is_none() {
            let identity = &update.identity;
            let caller = gateway_core::policy::CallerIdentity::NewApi {
                source_id: identity.source_id.clone(),
                user_id: identity.user_id.clone(),
                token_id: identity.token_id.clone(),
            };
            let key = ProviderSessionAffinityKey::newapi_token_primary(&caller)
                .ok_or_else(|| AdminError::invalid("无效的 Token 身份"))?;
            // 先冻结临时记录的版本，避免并发解除时误删已经开始的新一轮
            let token = self
                .stores
                .bindings
                .session("openai", key.expose_to_store())
                .await?;
            if update.expected_account_id.is_none()
                || self.stores.journal.permanent_account(identity).await?
                    != update.expected_account_id
            {
                return Err(AdminError::conflict("永久绑定已变化，请刷新后重试"));
            }
            if let Some(token) = token {
                self.stores.bindings.reset_token_round(&token).await?;
            }
        }
        let revision = self
            .stores
            .journal
            .save_permanent_binding(context, &update)
            .await?;
        publish_committed(self.snapshot.as_ref(), revision).await?;
        Ok(())
    }

    pub async fn newapi_affinity(
        &self,
        identity: Option<&gateway_core::policy::NewApiTokenIdentity>,
    ) -> Result<NewApiAffinityView, AdminError> {
        if identity.is_some_and(|identity| !identity.is_valid()) {
            return Err(AdminError::invalid("New API 身份无效"));
        }
        self.stores.journal.newapi_affinity(identity).await
    }

    pub async fn save_newapi_affinity(
        &self,
        context: &MutationContext,
        update: NewApiAffinityUpdate,
    ) -> Result<(), AdminError> {
        if update
            .identity
            .as_ref()
            .is_some_and(|identity| !identity.is_valid())
            || update
                .config
                .as_ref()
                .is_some_and(|config| !config.is_valid())
            || (update.identity.is_none() && update.config.is_none())
            || (update.identity.is_some()
                && update.config.as_ref().is_some_and(|config| {
                    config.initial_account.is_some() || config.target_account.is_some()
                })
                && update.client_key_id.as_deref().is_none_or(str::is_empty))
        {
            return Err(AdminError::invalid("New API 规则无效"));
        }
        let revision = self
            .stores
            .journal
            .save_newapi_affinity(context, &update)
            .await?;
        publish_committed(self.snapshot.as_ref(), revision).await?;
        Ok(())
    }

    pub async fn list(&self, query: &AffinityQuery) -> Result<AffinityPage, AdminError> {
        for value in [
            &query.cursor,
            &query.mode,
            &query.source_id,
            &query.client_key_id,
            &query.user_id,
            &query.token_id,
            &query.provider,
            &query.account_id,
            &query.reference,
            &query.request_id,
            &query.status,
        ]
        .into_iter()
        .flatten()
        {
            if value.len() > 256 || value.chars().any(char::is_control) {
                return Err(AdminError::invalid("亲和筛选参数无效"));
            }
        }
        if query
            .mode
            .as_deref()
            .is_some_and(|value| !["direct", "newApi"].contains(&value))
            || query
                .status
                .as_deref()
                .is_some_and(|value| !["bound", "pending", "primary", "spillover"].contains(&value))
        {
            return Err(AdminError::invalid("亲和筛选类型无效"));
        }
        if let Some(provider) = &query.provider {
            ProviderKind::new(provider.clone()).map_err(|_| AdminError::invalid("渠道无效"))?;
        }
        if let Some(reference) = &query.reference {
            ProviderSessionAffinityKey::try_new(reference.clone())
                .map_err(|_| AdminError::invalid("绑定引用无效"))?;
        }
        self.stores.bindings.list(query).await
    }

    pub async fn sources(&self) -> Result<Vec<IdentitySource>, AdminError> {
        self.stores.journal.sources().await
    }

    pub async fn save_source(
        &self,
        context: &MutationContext,
        mut source: IdentitySource,
    ) -> Result<(), AdminError> {
        uuid::Uuid::parse_str(&source.id).map_err(|_| AdminError::invalid("来源 ID 无效"))?;
        source.name = source.name.trim().to_owned();
        if source.name.is_empty()
            || source.name.len() > 128
            || source.name.chars().any(char::is_control)
        {
            return Err(AdminError::invalid("来源名称无效"));
        }
        let revision = self.stores.journal.save_source(context, source).await?;
        publish_committed(self.snapshot.as_ref(), revision).await?;
        Ok(())
    }

    pub async fn preview(
        &self,
        context: &MutationContext,
        command: AffinityPreviewRequest,
    ) -> Result<AffinityOperation, AdminError> {
        uuid::Uuid::parse_str(&command.operation_id)
            .map_err(|_| AdminError::invalid("操作 ID 无效"))?;
        if command.selection.is_empty() || command.selection.len() > 200 {
            return Err(AdminError::invalid("每次请选择 1 至 200 个绑定"));
        }
        if let SessionBindingDirective::Target { account_id } = &command.directive {
            ProviderAccountId::new(account_id.clone())
                .map_err(|_| AdminError::invalid("目标账号无效"))?;
        }
        let mut unique = BTreeSet::new();
        let mut items = Vec::with_capacity(command.selection.len());
        for selection in command.selection {
            ProviderKind::new(selection.provider.clone())
                .map_err(|_| AdminError::invalid("渠道无效"))?;
            ProviderSessionAffinityKey::try_new(selection.reference.clone())
                .map_err(|_| AdminError::invalid("绑定引用无效"))?;
            if selection.revision.len() != 32
                || !selection
                    .revision
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(AdminError::invalid("绑定版本无效"));
            }
            if !unique.insert(format!("{}:{}", selection.provider, selection.reference)) {
                return Err(AdminError::invalid("绑定不能重复选择"));
            }
            let session = self
                .stores
                .bindings
                .session(&selection.provider, &selection.reference)
                .await?
                .ok_or_else(|| AdminError::conflict("绑定已过期，请刷新后重新选择"))?;
            if session.revision != selection.revision {
                return Err(AdminError::conflict("绑定已变化，请刷新后重新预览"));
            }
            let rejection = self.rejection(&session, &command.directive).await?;
            items.push(AffinityPlanItem {
                session,
                next_revision: uuid::Uuid::new_v4().simple().to_string(),
                rejection,
            });
        }
        let now = Utc::now();
        self.stores
            .journal
            .create_plan(
                context,
                AffinityPlan {
                    operation_id: command.operation_id,
                    directive: command.directive,
                    items,
                    created_at: now,
                    expires_at: now + Duration::minutes(15),
                },
            )
            .await
    }

    async fn rejection(
        &self,
        session: &AffinitySession,
        directive: &SessionBindingDirective,
    ) -> Result<Option<String>, AdminError> {
        if let Some(identity) =
            gateway_core::policy::NewApiTokenIdentity::from_caller(session.caller())
            && self
                .stores
                .journal
                .permanent_account(&identity)
                .await?
                .is_some()
        {
            return Ok(Some("该 Token 已永久绑定账号，请先解除永久绑定".to_owned()));
        }
        // 同一 Key 已手动指定目标时，会话调整会与跨会话目标冲突
        let newapi_session = matches!(
            session.caller(),
            gateway_core::policy::CallerIdentity::NewApi { .. }
        ) && session.observation.binding_scope
            == gateway_core::provider_ports::ProviderAffinityScope::Session;
        if newapi_session
            && let Some(token_key) =
                ProviderSessionAffinityKey::newapi_token_primary(session.caller())
            && self
                .stores
                .bindings
                .session(&session.provider, token_key.expose_to_store())
                .await?
                .is_some_and(|token| token.manual_target)
        {
            return Ok(Some(
                "该 Token 已手动指定目标账号，请先取消指定后再调整会话".to_owned(),
            ));
        }
        if matches!(directive, SessionBindingDirective::Clear) {
            return Ok(None);
        }
        let target = match directive {
            SessionBindingDirective::Target { account_id } => Some(account_id.as_str()),
            _ => None,
        };
        if self.stores.journal.eligible_target(session, target).await? {
            Ok(None)
        } else {
            Ok(Some("目标账号不在当前 Key 的可调度范围内".to_owned()))
        }
    }

    pub async fn apply(
        &self,
        context: &MutationContext,
        id: &str,
    ) -> Result<AffinityOperation, AdminError> {
        uuid::Uuid::parse_str(id).map_err(|_| AdminError::invalid("操作 ID 无效"))?;
        let mut operation = self
            .stores
            .journal
            .operation(id)
            .await?
            .ok_or_else(|| AdminError::not_found("亲和操作不存在"))?;
        for item in &operation.plan.items {
            if operation.results.get(&item.key()).is_some_and(|result| {
                ["applied", "conflict", "rejected"].contains(&result.status.as_str())
                    && result.audit_recorded
            }) {
                continue;
            }
            // 先恢复 Redis 的原子回执，避免日志故障后因权限变化把已生效结果改写为拒绝
            let mutation = async {
                if let Some(receipt) = self.stores.bindings.receipt(&operation.plan, item).await? {
                    return Ok(receipt);
                }
                // 过期判定仍经过 Redis 原子回执，不能与刚完成的并发操作争写终态
                let rejection = if operation.plan.expires_at <= Utc::now() {
                    None
                } else {
                    match &item.rejection {
                        Some(reason) => Some(reason.clone()),
                        None => {
                            self.rejection(&item.session, &operation.plan.directive)
                                .await?
                        }
                    }
                };
                self.stores
                    .bindings
                    .apply(&operation.plan, item, rejection.as_deref())
                    .await
            }
            .await;
            let result = mutation.unwrap_or_else(|_| AffinityItemResult {
                provider: item.session.provider.clone(),
                reference: item.session.reference.clone(),
                status: "failed".to_owned(),
                message: "亲和存储不可用，可重试此操作".to_owned(),
                audit_recorded: false,
            });
            let result = self
                .stores
                .journal
                .record_result(context, id, &result)
                .await
                .unwrap_or(result);
            operation.results.insert(result.key(), result);
        }
        Ok(operation)
    }

    pub async fn history(&self) -> Result<Vec<AffinityOperation>, AdminError> {
        self.stores.journal.history().await
    }
}
