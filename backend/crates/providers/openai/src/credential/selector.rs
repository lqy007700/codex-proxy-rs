//! AttemptContext 驱动的 Codex 账号选择与 Redis lease port

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use gateway_core::error::ErrorSource;

use gateway_core::account::{
    AccountAffinity, AccountCandidate, AccountCapacitySnapshot, AccountErrorReason,
    AccountFeedbackStats, AccountQuotaSignals, AccountRuntimeSignals, AccountSchedulingBlocker,
    AccountSelectionContext, AccountSelectionPolicy, AccountSelector, AccountStatus,
    CredentialRevision, CredentialState, PreferredAccountSelection, ProviderAccount,
    ProviderAccountId, QuotaEvidence, QuotaState,
};
use gateway_core::concurrency::{CapacityWait, ConcurrencyWaitQueue, QueueRejection, WaitPriority};
use gateway_core::engine::{
    AttemptContext, ClientReplayTrigger, ContinuationAttempt, policy::AccountPolicyError,
};
use gateway_core::provider_ports::{
    ProviderAffinityScope, ProviderConcurrencyPool, ProviderCooldownPort, ProviderCooldownScope,
    ProviderLeaseAcquisition, ProviderLeaseGuard, ProviderLeasePort, ProviderLeaseRequest,
    ProviderRoundRobinAdmission, ProviderSchedulingLeaseRequest, ProviderScopedCooldown,
    ProviderSessionAffinityKey, ProviderSessionAffinityPort, ProviderSessionBinding,
    ProviderSessionClaim, ProviderSessionExclusionPort, ProviderSessionExclusions,
    ProviderStoreError, ProviderTokenRequestAdmission,
};
use gateway_core::routing::ProviderKind;
use secrecy::ExposeSecret;
use thiserror::Error;
use url::Url;

use super::affinity::CodexSessionAffinity;
use super::api_key::ApiKeyProtocol;
use super::catalog::CodexCredentialCatalogService;
use super::codec::CodexRuntimeAuthentication;
use super::cookie::CodexCookiePolicy;
use super::eligibility::CodexSelectionModel;
use super::quota::CodexCredentialQuotaService;
use super::refresh::refresh_recovery_deadline;
use super::repository::{CodexCredentialRepository, CredentialRepositoryError};
use super::scheduling_projection::{SchedulingProjectionCache, SchedulingProjectionKey};
use super::types::{
    CODEX_AUTHENTICATION_KIND_OAUTH, CodexCookie, CodexCookieCaptureOutcome, RuntimeCodexCookie,
};

const CLOUDFLARE_RECOVERY_STALE_AFTER: Duration = Duration::from_secs(60 * 60);
const CLOUDFLARE_CHALLENGE_BACKOFF: [Duration; 4] = [
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(90),
    Duration::from_secs(120),
];
const CLOUDFLARE_PATH_BLOCK_THRESHOLD: u32 = 3;
// 绑定失败会阻止发送，预算容纳短暂调度抖动；可丢失的策略排除记录保持独立预算
pub(crate) const SESSION_AFFINITY_TIMEOUT: Duration = Duration::from_millis(500);
const CYBER_POLICY_TIMEOUT: Duration = Duration::from_millis(100);
const CYBER_POLICY_SESSION_TTL: Duration = Duration::from_secs(60 * 60);
const MAX_ACCOUNT_SNAPSHOT_RETRIES: u32 = 3;
// 套餐权限可能变化，明确拒绝只作有界的账号模型排除，不冻结整个账号
const MODEL_UNSUPPORTED_COOLDOWN: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexAccountFailure {
    /// Access token 已被上游明确判定为过期或失效
    CredentialExpired,
    /// 账号需要完成身份验证后才能继续使用
    IdentityVerificationRequired,
    /// 账号、workspace 或 organization 已被封禁或停用
    Banned,
    /// 账号信用额度已耗尽
    QuotaExhausted,
    /// 仅当前凭据被上游支出上限拒绝，其他凭据的归属未知
    SpendLimitExceeded,
    /// 当前用量窗口已耗尽；到重置时间后可自动恢复
    UsageLimitExhausted {
        /// 上游返回的窗口绝对重置时刻
        reset_at: Option<SystemTime>,
        /// 上游明确指出的通用窗口时长
        window_minutes: Option<u16>,
    },
    /// 账号触发临时用量限制
    RateLimited {
        /// 上游明确返回的最短冷却时长
        retry_after: Option<Duration>,
    },
    /// Cloudflare challenge 要求账号进入递增冷却
    CloudflareChallenge {
        /// 上游明确返回的最短冷却时长
        retry_after: Option<Duration>,
    },
    /// Cloudflare 对当前上游路径返回空 404
    CloudflarePathBlocked,
}

#[derive(Debug, Clone, Copy)]
struct RiskRecoveryState {
    challenge_count: u32,
    path_block_count: u32,
    observed_at: SystemTime,
}

#[derive(Debug, Clone, Copy)]
enum CookieRecovery {
    ExpireAt(SystemTime),
    Clear,
}

pub struct SelectCodexCredential<'a> {
    pub upstream_model: &'a str,
    pub request_url: &'a Url,
    pub attempt: &'a AttemptContext,
    pub session_affinity_key: Option<&'a ProviderSessionAffinityKey>,
}

pub(crate) struct SelectCodexProviderEndpointCredential<'a> {
    pub request_url: &'a Url,
    pub attempt: &'a AttemptContext,
    pub session_affinity: Option<&'a CodexSessionAffinity>,
    pub model: CodexSelectionModel<'a>,
}

struct CredentialSelectionInput<'a> {
    requires_direct_authentication: bool,
    managed_upstream: bool,
    requires_websocket: bool,
    request_url: &'a Url,
    attempt: &'a AttemptContext,
    session_affinity_key: Option<&'a ProviderSessionAffinityKey>,
    session_affinity_observation: Option<&'a CodexSessionAffinity>,
    /// Codex Guardian 自动审批请求；仅在配置独立额度时使用审批容量池
    guardian: bool,
}

#[derive(Clone)]
pub(crate) struct CodexCyberPolicyScope {
    key: ProviderSessionAffinityKey,
    state: Option<ProviderSessionExclusions>,
}

pub struct CodexCredentialSelector {
    waiting: ConcurrencyWaitQueue<ProviderAccountId>,
    reserved_waiting: ConcurrencyWaitQueue<ProviderAccountId>,
    provider_kind: ProviderKind,
    repository: CodexCredentialRepository,
    leases: Arc<dyn ProviderLeasePort>,
    session_affinity: Arc<dyn ProviderSessionAffinityPort>,
    session_exclusions: Arc<dyn ProviderSessionExclusionPort>,
    quota: Arc<CodexCredentialQuotaService>,
    catalog: Arc<CodexCredentialCatalogService>,
    cooldowns: Arc<dyn ProviderCooldownPort>,
    cookie_policy: CodexCookiePolicy,
    risk_recovery: Mutex<HashMap<String, RiskRecoveryState>>,
    account_feedback: Arc<AccountFeedbackStats>,
    scheduling_projection: SchedulingProjectionCache,
    endpoint_protocols:
        Mutex<lru::LruCache<ProviderAccountId, (CredentialRevision, ApiKeyProtocol)>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AffinityEscapeReason {
    HardUnavailable,
    QuotaExhausted,
    Cooldown,
    LeaseSaturated,
    HigherPriority,
    PinnedAccount,
    SchedulingPolicy,
    SelectionInvariant,
}

impl AffinityEscapeReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::HardUnavailable => "hard_unavailable",
            Self::QuotaExhausted => "quota_exhausted",
            Self::Cooldown => "cooldown",
            Self::LeaseSaturated => "lease_saturated",
            Self::HigherPriority => "higher_priority",
            Self::PinnedAccount => "pinned_account",
            Self::SchedulingPolicy => "scheduling_policy",
            Self::SelectionInvariant => "selection_invariant",
        }
    }
}

#[derive(Debug, Default)]
struct AffinitySelection {
    bound_account: Option<ProviderAccountId>,
    preferred_account: Option<ProviderAccountId>,
    escape_reason: Option<AffinityEscapeReason>,
}

impl AffinitySelection {
    fn preferred(account_id: ProviderAccountId) -> Self {
        Self {
            bound_account: Some(account_id.clone()),
            preferred_account: Some(account_id),
            escape_reason: None,
        }
    }

    fn escaped(account_id: ProviderAccountId, reason: AffinityEscapeReason) -> Self {
        Self {
            bound_account: Some(account_id),
            preferred_account: None,
            escape_reason: Some(reason),
        }
    }

    fn bound_account(&self) -> Option<&ProviderAccountId> {
        self.bound_account.as_ref()
    }

    fn preferred_account(&self) -> Option<&ProviderAccountId> {
        self.preferred_account.as_ref()
    }

    fn escape(&mut self, reason: AffinityEscapeReason) {
        if self.bound_account.is_some() && self.escape_reason.is_none() {
            self.escape_reason = Some(reason);
            self.preferred_account = None;
        }
    }

    fn observe_preferred_selection(&mut self, selection: PreferredAccountSelection) {
        if self.bound_account.is_none() || self.escape_reason.is_some() {
            return;
        }
        match selection {
            PreferredAccountSelection::Hit => {}
            PreferredAccountSelection::OverriddenByPolicy => {
                self.escape(AffinityEscapeReason::SchedulingPolicy);
            }
            PreferredAccountSelection::Blocked(AccountSchedulingBlocker::ConcurrencyLimit) => {
                self.escape(AffinityEscapeReason::LeaseSaturated);
            }
            PreferredAccountSelection::Blocked(AccountSchedulingBlocker::LowerWeight) => {
                self.escape(AffinityEscapeReason::HigherPriority);
            }
            PreferredAccountSelection::Blocked(
                AccountSchedulingBlocker::LocalAvailability
                | AccountSchedulingBlocker::Excluded
                | AccountSchedulingBlocker::OutsideClientScope,
            )
            | PreferredAccountSelection::Missing => {
                self.escape(AffinityEscapeReason::HardUnavailable);
            }
            PreferredAccountSelection::NotRequested => {
                self.escape(AffinityEscapeReason::SelectionInvariant);
            }
        }
    }

    fn observe_lease_busy(&mut self, account_id: &ProviderAccountId) {
        if self.bound_account.as_ref() == Some(account_id) {
            self.escape(AffinityEscapeReason::LeaseSaturated);
        }
    }

    fn telemetry(
        &self,
        selected_account: &ProviderAccountId,
        preference_only: bool,
    ) -> AffinityTelemetry {
        AffinityTelemetry {
            affinity_hit: self.bound_account.as_ref() == Some(selected_account)
                && self.escape_reason.is_none(),
            escape_reason: self.escape_reason,
            // 选号提示不证明客户端轮次归属，临时分流不能据此清理轮次状态
            account_switch: !preference_only
                && self
                    .bound_account
                    .as_ref()
                    .is_some_and(|bound| bound != selected_account),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AffinityTelemetry {
    affinity_hit: bool,
    escape_reason: Option<AffinityEscapeReason>,
    account_switch: bool,
}

impl CodexCredentialSelector {
    pub(crate) fn affinity_store(&self) -> (ProviderKind, Arc<dyn ProviderSessionAffinityPort>) {
        (self.provider_kind.clone(), self.session_affinity.clone())
    }

    #[must_use]
    // 选择器显式持有各能力边界，避免把 Provider 私有服务重新包装成通用容器
    #[expect(clippy::too_many_arguments)]
    pub fn new(
        provider_kind: ProviderKind,
        repository: CodexCredentialRepository,
        leases: Arc<dyn ProviderLeasePort>,
        session_affinity: Arc<dyn ProviderSessionAffinityPort>,
        session_exclusions: Arc<dyn ProviderSessionExclusionPort>,
        quota: Arc<CodexCredentialQuotaService>,
        catalog: Arc<CodexCredentialCatalogService>,
        cooldowns: Arc<dyn ProviderCooldownPort>,
        account_feedback: Arc<AccountFeedbackStats>,
        cookie_policy: CodexCookiePolicy,
    ) -> Self {
        Self {
            provider_kind,
            repository,
            leases,
            session_affinity,
            session_exclusions,
            quota,
            catalog,
            cooldowns,
            cookie_policy,
            risk_recovery: Mutex::new(HashMap::new()),
            scheduling_projection: SchedulingProjectionCache::default(),
            waiting: ConcurrencyWaitQueue::default(),
            reserved_waiting: ConcurrencyWaitQueue::default(),
            account_feedback,
            endpoint_protocols: Mutex::new(lru::LruCache::new(
                std::num::NonZeroUsize::new(8192).expect("positive capacity"),
            )),
        }
    }

    pub async fn select(
        &self,
        request: &SelectCodexCredential<'_>,
    ) -> Result<CodexCredentialLease, CredentialSelectionError> {
        let input = CredentialSelectionInput {
            requires_direct_authentication: false,
            managed_upstream: false,
            requires_websocket: false,
            request_url: request.request_url,
            attempt: request.attempt,
            session_affinity_key: request.session_affinity_key,
            session_affinity_observation: None,
            guardian: false,
        };
        self.select_inner(
            &input,
            None,
            CodexSelectionModel::Requested(request.upstream_model),
        )
        .await
    }

    fn quota_signals(&self, account: &ProviderAccount) -> Option<AccountQuotaSignals> {
        if account.authentication_kind() == CODEX_AUTHENTICATION_KIND_OAUTH {
            self.quota.scheduling_signals(account)
        } else {
            None
        }
    }

    pub(crate) async fn select_with_cyber_policy(
        &self,
        request: &SelectCodexCredential<'_>,
        cyber_policy_session_key: Option<&ProviderSessionAffinityKey>,
        session_affinity_observation: Option<&CodexSessionAffinity>,
        requires_websocket: bool,
        guardian: bool,
        requires_direct_authentication: bool,
    ) -> Result<CodexCredentialLease, CredentialSelectionError> {
        let input = CredentialSelectionInput {
            requires_direct_authentication,
            managed_upstream: true,
            requires_websocket,
            request_url: request.request_url,
            attempt: request.attempt,
            session_affinity_key: request.session_affinity_key,
            session_affinity_observation,
            guardian,
        };
        self.select_inner(
            &input,
            cyber_policy_session_key,
            CodexSelectionModel::Requested(request.upstream_model),
        )
        .await
    }

    async fn observe_session(
        &self,
        key: &ProviderSessionAffinityKey,
        binding_scope: ProviderAffinityScope,
        attempt: &AttemptContext,
        account: &ProviderAccountId,
        policy: AccountSelectionPolicy,
    ) -> Result<(), CredentialSelectionError> {
        // 普通选号和改写后的会话校验共用有界观测，持有租约时不无限等待管理索引
        tokio::time::timeout(
            SESSION_AFFINITY_TIMEOUT,
            self.session_affinity.observe(
                &self.provider_kind,
                key,
                gateway_core::provider_ports::ProviderSessionObservation {
                    token_name: attempt.caller_token_name().map(str::to_owned),
                    binding_scope,
                    caller: attempt.caller_identity(),
                    client_key_id: attempt.client_api_key_ref().as_str().to_owned(),
                    request_id: attempt.request_id().as_str().to_owned(),
                    actual_account_id: account.as_str().to_owned(),
                },
                policy.openai_session_affinity_ttl(),
            ),
        )
        .await
        .map_err(binding_store_error)?
        .map_err(binding_store_error)
    }

    /// 中间件完成请求改写后，用真实 OpenAI 会话事实复验已持有的租约
    ///
    /// 此处只复用既有亲和与 cyber-policy 端口，不再次选号；冲突必须在发送前失败，
    /// 避免同一 attempt 持有旧租约时重入账号选择
    pub(crate) async fn validate_translated_selection(
        &self,
        lease: &mut CodexCredentialLease,
        session_affinity: Option<&CodexSessionAffinity>,
        cyber_policy_session_key: Option<&ProviderSessionAffinityKey>,
        policy: AccountSelectionPolicy,
        attempt: &AttemptContext,
    ) -> Result<(), CredentialSelectionError> {
        let selected_account = lease.account.id().clone();
        if let Some(affinity) =
            session_affinity.filter(|_| !attempt.caller_identity().is_unidentified())
            && lease.admitted_session.as_ref() != Some(affinity.key())
        {
            let current = self.lookup_session_affinity(affinity.key()).await?;
            if current
                .as_ref()
                .is_some_and(|binding| match binding.directive() {
                    Some(gateway_core::provider_ports::SessionBindingDirective::Clear) => false,
                    Some(gateway_core::provider_ports::SessionBindingDirective::Reassign) => {
                        binding.account_id() == &selected_account
                    }
                    Some(gateway_core::provider_ports::SessionBindingDirective::Target {
                        account_id,
                    }) => account_id != selected_account.as_str(),
                    None => binding.account_id() != &selected_account,
                })
                || !self
                    .admit_session(
                        affinity.key(),
                        current.as_ref(),
                        &selected_account,
                        policy.openai_session_affinity_ttl(),
                    )
                    .await?
            {
                return Err(CredentialSelectionError::SessionBound(Box::new(
                    CredentialSelectionError::NoEligibleCredential,
                )));
            }
            self.observe_session(
                affinity.key(),
                ProviderAffinityScope::Session,
                attempt,
                &selected_account,
                policy,
            )
            .await?;
            lease.admitted_session = Some(affinity.key().clone());
        }

        let cyber_policy_scope = self
            .prepare_cyber_policy_scope(cyber_policy_session_key)
            .await;
        if cyber_policy_scope
            .as_ref()
            .and_then(|scope| scope.state.as_ref())
            .is_some_and(|state| state.excluded_accounts().contains(&selected_account))
        {
            return Err(CredentialSelectionError::SessionPolicyRestricted);
        }
        lease.cyber_policy_scope = cyber_policy_scope;
        Ok(())
    }

    /// 为不属于 Responses 文本模型目录的 Provider 原生端点选择账号
    ///
    /// 账号范围、健康度、配额、并发租约、cookie 与认证准备仍走同一套选择链路；
    /// Images 与 live 语音按实际请求模型执行账号权限，不依赖文本模型目录
    pub(crate) async fn select_for_provider_endpoint(
        &self,
        request: &SelectCodexProviderEndpointCredential<'_>,
    ) -> Result<CodexCredentialLease, CredentialSelectionError> {
        let input = CredentialSelectionInput {
            requires_direct_authentication: false,
            managed_upstream: false,
            requires_websocket: false,
            request_url: request.request_url,
            attempt: request.attempt,
            session_affinity_key: request.session_affinity.map(CodexSessionAffinity::key),
            session_affinity_observation: request.session_affinity,
            guardian: false,
        };
        self.select_inner(&input, None, request.model).await
    }

    async fn select_inner(
        &self,
        request: &CredentialSelectionInput<'_>,
        cyber_policy_session_key: Option<&ProviderSessionAffinityKey>,
        model: CodexSelectionModel<'_>,
    ) -> Result<CodexCredentialLease, CredentialSelectionError> {
        let follow_only = !request.attempt.is_diagnostic_required_account()
            && request
                .attempt
                .account_selection_policy()
                .openai_account_affinity()
                == AccountAffinity::Strict
            && request
                .session_affinity_observation
                .is_some_and(CodexSessionAffinity::follow_only);
        let mut rule_target_selected = false;
        let result = tokio::select! {
            biased;
            () = request.attempt.cancellation().cancelled() => Err(CredentialSelectionError::Cancelled),
            result = self.select_inner_loop(request, cyber_policy_session_key, model, follow_only, &mut rule_target_selected) => result,
        };
        result.map_err(|error| {
            if (follow_only || rule_target_selected)
                && !matches!(
                    error,
                    CredentialSelectionError::SessionBound(_)
                        | CredentialSelectionError::ContinuationOwnerChanged
                        | CredentialSelectionError::PolicyFiltered
                        | CredentialSelectionError::PolicyRejected
                        | CredentialSelectionError::PolicyUnavailable
                )
            {
                CredentialSelectionError::SessionBound(Box::new(error))
            } else {
                error
            }
        })
    }

    async fn select_inner_loop(
        &self,
        request: &CredentialSelectionInput<'_>,
        cyber_policy_session_key: Option<&ProviderSessionAffinityKey>,
        model: CodexSelectionModel<'_>,
        follow_only: bool,
        rule_target_selected: &mut bool,
    ) -> Result<CodexCredentialLease, CredentialSelectionError> {
        let adapter_model = match model {
            CodexSelectionModel::Requested(model) if request.managed_upstream => Some(
                gateway_core::routing::UpstreamModelId::new(model)
                    .map_err(|_| CredentialSelectionError::NoEligibleCredential)?,
            ),
            _ => None,
        };
        let eligibility = request.attempt.account_eligibility();
        let diagnostic = eligibility.bypasses_local_eligibility();
        let affinity_mode = request
            .attempt
            .account_selection_policy()
            .openai_account_affinity();
        // 永久配置独立于 Redis 的观测记录，宽松模式同样按 Token 选号
        let permanent = request
            .attempt
            .newapi_permanent_account()
            .filter(|_| !diagnostic);
        let token_key = (!diagnostic
            && (permanent.is_some() || affinity_mode != AccountAffinity::Relaxed))
            .then(|| {
                ProviderSessionAffinityKey::newapi_token_primary(&request.attempt.caller_identity())
            })
            .flatten();
        let token_rule = token_key.as_ref().and_then(|_| {
            (!request.guardian
                && (request.attempt.required_account().is_none()
                    || request.attempt.newapi_token_affinity_admission().is_some()))
            .then(|| request.attempt.newapi_token_affinity_rule())
            .flatten()
        });
        let mut queue_policy = request.attempt.account_selection_policy().queue_policy();
        if follow_only {
            // 关闭普通账号排队不能放开后代线程换号，沿用队列时间设置并保留有界人数
            queue_policy.max_waiting = if queue_policy.max_waiting == 0 {
                1_000
            } else {
                queue_policy.max_waiting
            };
            if queue_policy.timeout.is_zero() {
                queue_policy.timeout = Duration::from_secs(30);
            }
        }
        let queue_replay_probe = request.attempt.continuation_attempt()
            == ContinuationAttempt::RotateForClientReplay(ClientReplayTrigger::AccountQueueTimeout);
        if queue_replay_probe {
            queue_policy.max_waiting = 0;
        }
        // 审批使用独立容量与等待队列，任一池饱和都不能阻塞另一池取得空闲名额
        let reserve = request
            .attempt
            .account_selection_policy()
            .openai_guardian_reserved_concurrency();
        let prioritized = request.guardian && reserve > 0;
        let reserved_concurrency = if prioritized { reserve } else { 0 };
        let concurrency_pool = if prioritized {
            ProviderConcurrencyPool::Reserved
        } else {
            ProviderConcurrencyPool::Shared
        };
        let mut waiting = CapacityWait::new(
            if prioritized {
                &self.reserved_waiting
            } else {
                &self.waiting
            },
            queue_policy,
            request.attempt.deadline().at(),
            request.attempt.concurrency_wait_budget(),
        )
        .with_periodic_recheck(true)
        .with_priority(if prioritized {
            WaitPriority::High
        } else {
            WaitPriority::Normal
        });
        let continuation_account = match request.attempt.continuation_attempt() {
            ContinuationAttempt::Native => request
                .attempt
                .continuation()
                .and_then(gateway_core::engine::continuation::ContinuationBinding::pinned)
                .map(|continuation| continuation.account().clone()),
            ContinuationAttempt::ReplayOwner => request
                .attempt
                .account_state_owner()
                .filter(|owner| owner.provider() == &self.provider_kind)
                .map(|owner| owner.account().clone()),
            ContinuationAttempt::None
            | ContinuationAttempt::ReplayAny
            | ContinuationAttempt::RotateForClientReplay(_) => None,
        };
        let file_account = match model {
            CodexSelectionModel::Video(_, owner) => owner,
            _ => None,
        };
        if file_account
            .zip(
                continuation_account
                    .as_ref()
                    .or(request.attempt.required_account()),
            )
            .is_some_and(|(owner, required)| owner != required)
        {
            return Err(CredentialSelectionError::NoEligibleCredential);
        }
        let required_account = request.attempt.required_account().or(file_account).cloned();
        if required_account
            .as_ref()
            .zip(continuation_account.as_ref())
            .is_some_and(|(required, continuation)| required != continuation)
        {
            return Err(CredentialSelectionError::NoEligibleCredential);
        }
        let pinned_account = required_account.or_else(|| continuation_account.clone());
        let header_preference = request
            .session_affinity_observation
            .is_some_and(CodexSessionAffinity::is_header_preference);
        // 固定账号不依赖头部提示，也不应把指定账号写成普通请求的偏好
        let binding_key = request.session_affinity_key.filter(|_| {
            !diagnostic
                && !request.attempt.caller_identity().is_unidentified()
                && (!header_preference || pinned_account.is_none())
        });
        // 只复用普通新链的原生候选观测，恢复阶段与账号级模型路由沿用完整实时读取
        let projection_key = match (model, request.attempt.account_scope()) {
            (CodexSelectionModel::Requested(model), Some(scope))
                if !diagnostic
                    && permanent.is_none()
                    && !follow_only
                    && pinned_account.is_none()
                    && request.attempt.attempt_index().get() == 1
                    && request.attempt.continuation_attempt() == ContinuationAttempt::None
                    && matches!(
                        request.attempt.recovery_stage(),
                        gateway_core::engine::recovery::AccountRecoveryStage::Initial
                    )
                    && affinity_mode != AccountAffinity::Relaxed
                    && (binding_key.is_some() || token_key.is_some())
                    && !request.attempt.has_account_model_routes()
                    && request.attempt.request_policy_context().is_none()
                    && adapter_model.as_ref().is_none_or(|model| {
                        matches!(
                        request.attempt.upstream_adapter(&self.provider_kind, model),
                        Ok(gateway_core::engine::upstream_adapter::UpstreamAdapterSelection::Native)
                    )
                    }) =>
            {
                Some(SchedulingProjectionKey {
                    client_key: request.attempt.client_api_key_ref().clone(),
                    scope: Arc::clone(scope),
                    model: model.to_owned(),
                    policy: request.attempt.account_selection_policy(),
                    requires_websocket: request.requires_websocket,
                    concurrency_pool,
                })
            }
            _ => None,
        };
        let mut refresh_candidates = false;
        let mut queued_binding = None;
        let mut snapshot_retries = 0;
        let mut defer_token_directive = false;
        let mut permanent_wait_rejection = None;
        let mut protected_target = None;
        'capacity: loop {
            let prior_rule_admission =
                token_rule.and_then(|_| request.attempt.newapi_token_affinity_admission());
            let token_snapshot = if let Some(key) = token_key.as_ref() {
                self.lookup_session_affinity(key).await?
            } else {
                None
            };
            // Token 记录承担管理和计数，只有显式指定才覆盖普通会话选号
            let manual_target = token_snapshot
                .as_ref()
                .filter(|binding| permanent.is_none() && binding.manual_target());
            let token_request_state = if let (Some(key), Some(_)) = (token_key.as_ref(), token_rule)
            {
                Some(
                    tokio::time::timeout(
                        SESSION_AFFINITY_TIMEOUT,
                        self.session_affinity.load_token_request_state(
                            &self.provider_kind,
                            key,
                            request.attempt.request_id().as_str(),
                        ),
                    )
                    .await
                    .map_err(binding_store_error)?
                    .map_err(binding_store_error)?,
                )
            } else {
                None
            };
            // 手工操作暂停本轮；已有轮次的不匹配结果不能被后续配置变化复活
            let rule = token_rule.filter(|_| {
                manual_target.is_none()
                    && (token_snapshot.is_none()
                        || token_request_state
                            .as_ref()
                            .is_none_or(|state| !state.paused && state.eligible != Some(false)))
            });
            let round_eligible =
                rule.zip(token_request_state.as_ref())
                    .and_then(|(rule, state)| {
                        token_snapshot.as_ref().map(|_| {
                            state.eligible.unwrap_or_else(|| {
                                rule.initial_account.as_ref().is_none_or(|initial| {
                                    state.initial_account.as_ref() == Some(initial)
                                })
                            })
                        })
                    });
            let request_switched = token_request_state.as_ref().and_then(|state| {
                (token_snapshot.is_some() && state.round == state.request_round)
                    .then_some(state.switched)
                    .flatten()
            });
            let prior_matches_round = token_request_state.as_ref().is_some_and(|state| {
                manual_target.is_none()
                    && token_snapshot.is_some()
                    && !state.paused
                    && request
                        .attempt
                        .newapi_token_affinity_admission_round()
                        .is_some()
                    && request.attempt.newapi_token_affinity_admission_round()
                        == state.round.as_deref()
            });
            if prior_rule_admission == Some(true) && !prior_matches_round {
                request.attempt.deactivate_newapi_token_affinity_target();
            }
            let switched = if let Some(prior) = prior_rule_admission {
                prior
                    && prior_matches_round
                    && request.attempt.newapi_token_affinity_target_active()
            } else {
                rule.zip(token_request_state.as_ref())
                    .is_some_and(|(rule, state)| {
                        token_snapshot
                            .as_ref()
                            .is_some_and(|binding| binding.directive().is_none())
                            && round_eligible == Some(true)
                            && request_switched.unwrap_or_else(|| {
                                state.latched
                                    || state.count.unwrap_or_default() >= rule.request_limit.get()
                            })
                    })
            };
            let rule_target = rule.filter(|_| switched).map(|rule| &rule.target_account);
            *rule_target_selected = rule_target.is_some();
            if let Some(target) = rule_target
                && continuation_account
                    .as_ref()
                    .is_some_and(|owner| owner != target)
            {
                return Err(CredentialSelectionError::ContinuationOwnerChanged);
            }
            let binding_snapshot = if let Some(key) = binding_key {
                self.lookup_session_affinity(key).await?
            } else {
                None
            };
            if queue_replay_probe
                && (rule_target.is_some()
                    || request
                        .session_affinity_observation
                        .is_some_and(CodexSessionAffinity::follow_only)
                    || token_snapshot
                        .iter()
                        .chain(binding_snapshot.iter())
                        .any(|binding| binding.directive().is_some()))
            {
                return Err(CredentialSelectionError::SessionBound(Box::new(
                    CredentialSelectionError::NoEligibleCredential,
                )));
            }
            // 已有 Key 指定或自动切换优先于更早挂起的单会话调整
            // 续接、重试与后代跟随保留旧会话，不能提前消费会话指令
            let safe_chain = prior_rule_admission.is_none()
                && request.attempt.attempt_index().get() == 1
                && request.attempt.continuation_attempt() == ContinuationAttempt::None
                && !follow_only
                && pinned_account.is_none()
                && matches!(
                    request.attempt.recovery_stage(),
                    gateway_core::engine::recovery::AccountRecoveryStage::Initial
                );
            let token_selection = token_key.is_some() && safe_chain && !defer_token_directive;
            let manual_preference = manual_target.filter(|_| token_selection);
            // 原生续接、显式归属和严格后代沿用已有约束，重试仍接受本轮排除列表
            let permanent_preference = permanent.filter(|_| {
                (!follow_only || binding_snapshot.is_none())
                    && pinned_account.is_none()
                    && !queue_replay_probe
            });
            let session_pending = binding_snapshot
                .as_ref()
                .filter(|binding| binding.directive().is_some());
            let defer_session = session_pending.is_some() && token_key.is_some() && !safe_chain;
            let session_directive = session_pending.filter(|_| {
                permanent.is_none()
                    && !defer_session
                    && manual_preference.is_none()
                    && rule_target.is_none()
            });
            if session_directive.is_some() && continuation_account.is_some() {
                return Err(CredentialSelectionError::ContinuationOwnerChanged);
            }
            let normal_admission = matches!(
                request.attempt.recovery_stage(),
                gateway_core::engine::recovery::AccountRecoveryStage::Initial
            ) || follow_only;
            let binding = binding_snapshot
                .as_ref()
                .filter(|_| normal_admission && session_directive.is_none())
                .cloned();
            // 非严格模式的续写可以归属分流账号；严格绑定迁移后才拒绝旧 owner
            if affinity_mode == AccountAffinity::Strict
                && binding
                    .as_ref()
                    .zip(continuation_account.as_ref())
                    .is_some_and(|(binding, owner)| binding.account_id() != owner)
            {
                // 旧账号的增量状态不能把已迁移的会话拉回去，交回客户端完整历史重放
                return Err(CredentialSelectionError::ContinuationOwnerChanged);
            }
            let force_full = std::mem::take(&mut refresh_candidates);
            // 可分流请求仍复核整个池；只有固定归属的等待者可以缩小读取范围
            let queued_account = waiting
                .queued_key()
                .filter(|&queued| {
                    !force_full
                        && rule_target.is_none()
                        && queued_binding == binding
                        && request.attempt.request_policy_context().is_none()
                        && (pinned_account.as_ref() == Some(queued)
                            || (follow_only
                                || affinity_mode == AccountAffinity::Strict && token_key.is_none())
                                && binding
                                    .as_ref()
                                    .is_some_and(|binding| binding.account_id() == queued))
                })
                .cloned();
            queued_binding = binding.clone();
            let healthy_binding = manual_preference.or(binding.as_ref()).filter(|_| {
                !defer_token_directive
                    && token_snapshot
                        .iter()
                        .chain(binding_snapshot.iter())
                        .all(|binding| binding.directive().is_none())
                    && (token_key.is_none() || token_snapshot.is_some())
            });
            let (projection, projection_fill) = match (projection_key.as_ref(), healthy_binding) {
                (Some(key), Some(_))
                    if !force_full && queued_account.is_none() && rule_target.is_none() =>
                {
                    self.scheduling_projection.read(key).await
                }
                _ => (None, None),
            };
            let projection = projection.filter(|candidates| {
                healthy_binding.is_some_and(|binding| {
                    candidates
                        .iter()
                        .any(|candidate| candidate.account.id() == binding.account_id())
                })
            });
            let projected_account = projection
                .as_ref()
                .and_then(|_| healthy_binding.map(ProviderSessionBinding::account_id));
            let projection_started = std::time::Instant::now();
            // 临时分流只放开本次物理选号，不改变自动切换轮次、指令优先级或主绑定。
            let diverted_target = rule_target.filter(|target| {
                rule.is_some_and(|rule| rule.allow_failure_fallback)
                    && !follow_only
                    && continuation_account.is_none()
                    && !queue_replay_probe
                    && ((token_selection && protected_target.as_ref() == Some(*target))
                        || (prior_rule_admission == Some(true)
                            && (request.attempt.newapi_token_skipped_protected_target()
                                || request.attempt.excluded_accounts().contains(*target))))
            });
            let single_target = pinned_account
                .as_ref()
                .or(queued_account.as_ref())
                .or(rule_target.filter(|_| diverted_target.is_none()))
                .or(projected_account);
            let selected_account = if let Some(target) = single_target {
                self.repository
                    .store()
                    .get_account(target)
                    .await
                    .map_err(|source| CredentialSelectionError::Store(ErrorSource::new(source)))?
            } else {
                None
            };
            // 仅普通新链可绕过已明确停用调度的规则目标，保留本轮计数和切换资格
            let disabled_target = diverted_target.is_none()
                && token_selection
                && rule_target.is_some()
                && request_switched.is_none()
                && selected_account
                    .as_ref()
                    .is_some_and(|account| !account.enabled());
            let rule_target = rule_target.filter(|_| !disabled_target);
            let switched = rule_target.is_some();
            *rule_target_selected = switched;
            let rule_target = rule_target.filter(|_| diverted_target.is_none());
            let accounts = if single_target.is_some() && !disabled_target {
                selected_account
                    .filter(|account| diagnostic || account.enabled())
                    .into_iter()
                    .collect()
            } else if diagnostic {
                self.repository.list_for_provider(false).await?
            } else {
                let ids = request
                    .attempt
                    .account_scope()
                    .into_iter()
                    .flat_map(|scope| scope.allowed_account_ids().cloned())
                    .collect::<Vec<_>>();
                self.repository.list_for_accounts(&ids).await?
            };
            // 普通管理记录只在账号失效时更新，不因不同会话选到不同账号而逐次回查旧账号
            let stale_token = token_snapshot.as_ref().filter(|binding| {
                token_selection
                    && manual_target.is_none()
                    && binding.directive().is_none()
                    && diverted_target.is_none()
                    && (single_target.is_none() || disabled_target)
                    && self
                        .primary_migration_reason(
                            request.attempt,
                            binding.account_id(),
                            accounts
                                .iter()
                                .find(|account| account.id() == binding.account_id()),
                        )
                        .is_some()
            });
            let token_directive = token_snapshot
                .as_ref()
                .filter(|_| token_selection && permanent.is_none())
                .and_then(ProviderSessionBinding::directive);
            let image_primary = binding
                .as_ref()
                .filter(|_| {
                    permanent_preference.is_none()
                        && matches!(model, CodexSelectionModel::Image(_))
                        && affinity_mode == AccountAffinity::Strict
                        && pinned_account.is_none()
                })
                .map(ProviderSessionBinding::account_id)
                .filter(|id| {
                    request
                        .attempt
                        .account_scope()
                        .is_some_and(|scope| scope.allows(id))
                        && accounts
                            .iter()
                            .any(|account| account.id() == *id && account.enabled())
                });
            let mut model_access_rejected = 0_usize;
            let accounts = accounts
                .into_iter()
                .filter(|account| {
                    account.provider() == &self.provider_kind
                        && (diagnostic
                            || request
                                .attempt
                                .account_scope()
                                .is_some_and(|scope| scope.allows(account.id())))
                        && model
                            .for_account(request.attempt, account.id())
                            .allows_account(account)
                        && (diagnostic || {
                            let allowed = request.attempt.account_scope().is_some_and(|scope| {
                                model.for_account(request.attempt, account.id()).allows(
                                    scope,
                                    account.id(),
                                    request.attempt,
                                )
                            });
                            if !allowed {
                                model_access_rejected += 1;
                            }
                            allowed
                        })
                })
                .collect::<Vec<_>>();
            let mut eligible = Vec::with_capacity(accounts.len());
            let mut catalog_excluded = std::collections::BTreeSet::new();
            if let CodexSelectionModel::Requested(default_model) = model
                && !diagnostic
            {
                if request.attempt.has_account_model_routes() {
                    let mut groups =
                        std::collections::BTreeMap::<&str, Vec<&ProviderAccount>>::new();
                    for account in &accounts {
                        let target = request
                            .attempt
                            .account_model_override(account.id())
                            .unwrap_or(default_model);
                        groups.entry(target).or_default().push(account);
                    }
                    for (target, accounts) in groups {
                        catalog_excluded.extend(self.catalog.scheduling_exclusions(
                            accounts.into_iter(),
                            target,
                            SystemTime::now(),
                        ));
                    }
                } else {
                    catalog_excluded = self.catalog.scheduling_exclusions(
                        accounts.iter(),
                        default_model,
                        SystemTime::now(),
                    );
                }
                if let Some(scope) = request.attempt.account_scope() {
                    // 只解除同账号精确白名单的目录遗漏，认证、冷却与续接门禁仍继续检查
                    catalog_excluded.retain(|id| {
                        !model
                            .for_account(request.attempt, id)
                            .allows_catalog_omission(scope, id, request.attempt)
                    });
                }
            }
            let mut catalog_rejected = 0_usize;
            let mut native_accounts = std::collections::BTreeSet::new();
            for account in accounts {
                let override_model = if adapter_model.is_some() {
                    request
                        .attempt
                        .account_model_override(account.id())
                        .filter(|target| {
                            adapter_model
                                .as_ref()
                                .is_none_or(|model| model.as_str() != *target)
                        })
                        .map(gateway_core::routing::UpstreamModelId::new)
                        .transpose()
                        .map_err(|_| CredentialSelectionError::NoEligibleCredential)?
                } else {
                    None
                };
                let adapter =
                    if let Some(model) = override_model.as_ref().or(adapter_model.as_ref()) {
                        match request.attempt.upstream_adapter_for_account(
                            &self.provider_kind,
                            model,
                            account.id(),
                        ) {
                            Ok(adapter) => adapter,
                            // 已匹配但不可用的适配器不能回退到该账号的原生目标
                            Err(_) => continue,
                        }
                    } else {
                        None
                    };
                if adapter.as_ref().is_some_and(|adapter| {
                    !adapter.supports_authentication(account.authentication_kind())
                }) {
                    continue;
                }
                // 受管适配器拥有其上游模型合同，不套用原生目录与拒绝反馈
                if adapter.is_none() {
                    if catalog_excluded.contains(account.id()) {
                        catalog_rejected += 1;
                        continue;
                    }
                    native_accounts.insert(account.id().clone());
                }
                let endpoint_requires_responses =
                    !matches!(model, CodexSelectionModel::Requested(_))
                        && account.authentication_kind()
                            == super::CODEX_AUTHENTICATION_KIND_API_KEY;
                let check_ws = request.requires_websocket
                    && pinned_account.as_ref().is_none_or(|id| id == account.id());
                if adapter.is_none() && (endpoint_requires_responses || check_ws) {
                    // 只复用同 revision 的协议类型；选中后仍以完整账号快照重读凭据
                    if endpoint_requires_responses && !check_ws {
                        let cached = self
                            .endpoint_protocols
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .get(account.id())
                            .copied()
                            .filter(|(revision, _)| *revision == account.revision());
                        if let Some((_, protocol)) = cached {
                            if protocol == ApiKeyProtocol::Responses {
                                eligible.push(account);
                            }
                            continue;
                        }
                    }
                    let runtime = match self.repository.reload_selected_credential(&account).await {
                        Ok((_, runtime)) => runtime,
                        Err(CredentialRepositoryError::RevisionConflict(_)) => {
                            if let Some(key) = projection_key.as_ref() {
                                self.scheduling_projection.invalidate(key);
                            }
                            refresh_candidates = true;
                            retry_account_snapshot(
                                request.attempt,
                                &account,
                                &mut snapshot_retries,
                            )?;
                            continue 'capacity;
                        }
                        // 非固定账号的损坏凭据不能阻断其余账号的传输资格检查
                        Err(CredentialRepositoryError::InvalidCredentialData(_))
                            if pinned_account.is_none() =>
                        {
                            continue;
                        }
                        Err(error) => return Err(error.into()),
                    };
                    if endpoint_requires_responses {
                        self.endpoint_protocols
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .put(
                                account.id().clone(),
                                (account.revision(), runtime.authentication.api_protocol()),
                            );
                    }
                    if (check_ws && runtime.transport == super::ResponsesTransport::Http)
                        || (endpoint_requires_responses
                            && runtime.authentication.api_protocol() == ApiKeyProtocol::Messages)
                    {
                        continue;
                    }
                }
                eligible.push(account);
            }
            let accounts = eligible;
            if catalog_rejected > 0 && request.attempt.trace().is_enabled() {
                request.attempt.trace().record(
                    "account.model_catalog",
                    serde_json::json!({"rejectedCount": catalog_rejected}),
                );
            }
            if model_access_rejected > 0 && request.attempt.trace().is_enabled() {
                request.attempt.trace().record(
                    "account.model_access",
                    serde_json::json!({"rejectedCount": model_access_rejected}),
                );
            }
            if !diagnostic {
                self.quota.prepare_scheduling(&accounts).await;
            }
            let account_ids = accounts
                .iter()
                .map(|account| account.id().clone())
                .collect::<Vec<_>>();
            // 主账号缺少生图资格时只为本次图片借号，繁忙或冷却仍由普通亲和规则处理
            let image_primary_to_keep = image_primary.filter(|id| !account_ids.contains(id));
            if image_primary_to_keep.is_some() && queued_account.is_some() {
                refresh_candidates = true;
                continue 'capacity;
            }
            let follow_only =
                follow_only && image_primary_to_keep.is_none() && rule_target.is_none();
            // 借号不认领或迁移 Token 主绑定，显式管理员指令仍由原逻辑处理
            let token_selection =
                token_selection && (image_primary_to_keep.is_none() || token_directive.is_some());
            let account_revisions = accounts
                .iter()
                .map(|account| (account.id().clone(), account.revision()))
                .collect::<HashMap<_, _>>();
            let mut rate_limits = HashMap::with_capacity(accounts.len());
            if !diagnostic {
                // 模型映射按每个账号的冻结目标分组，不能用入口模型查询所有账号的冷却
                let mut model_groups =
                    std::collections::BTreeMap::<String, Vec<ProviderAccountId>>::new();
                for account in &accounts {
                    if native_accounts.contains(account.id())
                        && let CodexSelectionModel::Requested(target) =
                            model.for_account(request.attempt, account.id())
                    {
                        model_groups
                            .entry(target.to_owned())
                            .or_default()
                            .push(account.id().clone());
                    }
                }
                let model_cooldowns = async {
                    let mut results = Vec::new();
                    for (target, ids) in &model_groups {
                        let Ok(target) =
                            gateway_core::routing::UpstreamModelId::new(target.as_str())
                        else {
                            continue;
                        };
                        let scope = ProviderCooldownScope::upstream_model(target);
                        let cooldowns = self.cooldowns.read_scoped_many(ids, &scope).await;
                        results.extend(ids.iter().cloned().zip(cooldowns));
                    }
                    results
                };
                let (account_cooldowns, model_cooldowns) =
                    futures::join!(self.cooldowns.read_many(&account_ids), model_cooldowns);
                for (id, cooldown) in account_ids.iter().zip(account_cooldowns) {
                    let state = cooldown
                        .ok()
                        .flatten()
                        .map(|value| value.scheduling_state());
                    let active = state.filter(|state| state.is_active(SystemTime::now()));
                    if token_selection
                        && !queue_replay_probe
                        && rule_target == Some(id)
                        && rule.is_some_and(|rule| rule.allow_failure_fallback)
                        && active.is_some_and(|state| state.kind.is_error_protection())
                    {
                        protected_target = Some(id.clone());
                        request.attempt.trace().record(
                            "account.affinity.fallback",
                            serde_json::json!({"reason": "error_protection"}),
                        );
                        continue 'capacity;
                    }
                    rate_limits.insert(id.clone(), active);
                }
                for (id, cooldown) in model_cooldowns {
                    if let Some(cooldown) = cooldown.ok().flatten().filter(|cooldown| {
                        account_revisions
                            .get(&id)
                            .is_some_and(|revision| cooldown.credential_revision() == *revision)
                            && cooldown.until() > SystemTime::now()
                    }) {
                        let until = rate_limits.entry(id).or_default().get_or_insert(
                            gateway_core::account::AccountCooldown {
                                until: cooldown.until(),
                                kind: gateway_core::account::AccountCooldownKind::RateLimit,
                            },
                        );
                        until.until = until.until.max(cooldown.until());
                    }
                }
            }
            let policy = request.attempt.account_selection_policy();
            // 成功分配游标只服务安全新链；已有主绑定、等待与恢复继续使用原策略
            let use_assignment_cursor = policy.strategy()
                == gateway_core::account::RotationStrategy::RoundRobin
                && prior_rule_admission.is_none()
                && !diagnostic
                && !follow_only
                && !request.guardian
                && request.attempt.attempt_index().get() == 1
                && request.attempt.continuation_attempt() == ContinuationAttempt::None
                && matches!(
                    request.attempt.recovery_stage(),
                    gateway_core::engine::recovery::AccountRecoveryStage::Initial
                )
                && pinned_account.is_none()
                && queued_account.is_none()
                && binding_snapshot.is_none()
                && permanent.is_none()
                && manual_target.is_none()
                && rule_target.is_none()
                && token_snapshot
                    .as_ref()
                    .is_none_or(|binding| binding.directive().is_none());
            let scheduling = if queue_replay_probe {
                self.leases
                    .load_state_for_replay(&account_ids, concurrency_pool)
                    .await?
            } else {
                self.leases
                    .load_state(
                        request.attempt.client_api_key_ref(),
                        &self.provider_kind,
                        &account_ids,
                        concurrency_pool,
                    )
                    .await?
            };
            let assignment_cursor = if use_assignment_cursor {
                Some(
                    tokio::time::timeout(
                        SESSION_AFFINITY_TIMEOUT,
                        self.session_affinity.round_robin_cursor(
                            &self.provider_kind,
                            request.attempt.client_api_key_ref(),
                        ),
                    )
                    .await
                    .map_err(|source| {
                        ProviderStoreError::caused_by(
                            gateway_core::provider_ports::ProviderStoreErrorKind::Unavailable,
                            "read round robin cursor",
                            source,
                        )
                    })??,
                )
            } else {
                None
            };
            let round_robin_cursor =
                assignment_cursor.unwrap_or_else(|| scheduling.round_robin_cursor());
            let mut candidates = accounts
                .into_iter()
                .map(|account| {
                    let health = self
                        .account_feedback
                        .scheduling_signals(&self.provider_kind, account.id());
                    let signals = scheduling
                        .signals()
                        .get(account.id())
                        .cloned()
                        .unwrap_or(AccountRuntimeSignals {
                            in_flight: 0,
                            last_started_at: None,
                            quota_reset_at: None,
                            quota_reset_windows: None,
                            quota_remaining_rank: None,
                            cooldown: None,
                            failure_rate_basis_points: None,
                            first_output_latency_ms: None,
                        })
                        .with_provider_quota(self.quota_signals(&account))
                        .with_rate_limit(rate_limits.get(account.id()).copied().flatten())
                        .with_runtime_health(health.0, health.1);
                    AccountCandidate { account, signals }
                })
                .collect::<Vec<_>>();
            if let Some(projection) = projection.as_ref() {
                let Some(current) = candidates.pop() else {
                    if let Some(key) = projection_key.as_ref() {
                        self.scheduling_projection.invalidate(key);
                    }
                    refresh_candidates = true;
                    continue 'capacity;
                };
                candidates = projection
                    .iter()
                    .map(|candidate| {
                        if candidate.account.id() == current.account.id() {
                            current.clone()
                        } else {
                            candidate.clone()
                        }
                    })
                    .collect();
            } else if queued_account.is_none()
                && let Some(key) = projection_key.as_ref()
            {
                self.scheduling_projection
                    .publish(key.clone(), projection_started, &candidates);
            }
            drop(projection_fill);
            let session_preference = manual_preference
                .or(binding.as_ref())
                .filter(|_| affinity_mode != AccountAffinity::Relaxed)
                .map(ProviderSessionBinding::account_id);
            let mut affinity = permanent_preference.or(session_preference).map_or_else(
                AffinitySelection::default,
                |id| {
                    affinity_selection_for_bound_account(id.clone(), &candidates, SystemTime::now())
                },
            );
            let cyber_policy_scope = self
                .prepare_cyber_policy_scope(cyber_policy_session_key)
                .await;
            let mut excluded = request.attempt.excluded_accounts().clone();
            excluded.extend(diverted_target.cloned());
            if queue_replay_probe && request.requires_direct_authentication {
                excluded.extend(
                    candidates
                        .iter()
                        .filter(|candidate| {
                            candidate.account.authentication_kind()
                                != CODEX_AUTHENTICATION_KIND_OAUTH
                        })
                        .map(|candidate| candidate.account.id().clone()),
                );
            }
            if !diagnostic {
                excluded.extend(
                    candidates
                        .iter()
                        .filter(|candidate| {
                            request
                                .attempt
                                .excludes_proxy(candidate.account.outbound_proxy())
                        })
                        .map(|candidate| candidate.account.id().clone()),
                );
            }
            if let Some(pending) = session_directive {
                match pending.directive() {
                    Some(gateway_core::provider_ports::SessionBindingDirective::Reassign) => {
                        excluded.insert(pending.account_id().clone());
                    }
                    Some(gateway_core::provider_ports::SessionBindingDirective::Target {
                        account_id,
                    }) => {
                        excluded.extend(
                            candidates
                                .iter()
                                .filter(|candidate| candidate.account.id().as_str() != account_id)
                                .map(|candidate| candidate.account.id().clone()),
                        );
                    }
                    _ => {}
                }
            }
            if let Some(directive) = token_directive {
                match directive {
                    gateway_core::provider_ports::SessionBindingDirective::Reassign => {
                        if let Some(binding) = token_snapshot.as_ref() {
                            excluded.insert(binding.account_id().clone());
                        }
                    }
                    gateway_core::provider_ports::SessionBindingDirective::Target {
                        account_id,
                    } => {
                        excluded.extend(
                            candidates
                                .iter()
                                .filter(|candidate| candidate.account.id().as_str() != account_id)
                                .map(|candidate| candidate.account.id().clone()),
                        );
                    }
                    gateway_core::provider_ports::SessionBindingDirective::Clear => {}
                }
            }
            if let Some(target) = rule_target {
                excluded.extend(
                    candidates
                        .iter()
                        .filter(|candidate| candidate.account.id() != target)
                        .map(|candidate| candidate.account.id().clone()),
                );
            }
            if let Some(state) = cyber_policy_scope
                .as_ref()
                .and_then(|scope| scope.state.as_ref())
            {
                excluded.extend(state.excluded_accounts().iter().cloned());
            }
            // 本地用量上限是临时调度门禁，插件也不能绕过
            if !diagnostic {
                excluded.extend(
                    candidates
                        .iter()
                        .filter(|candidate| candidate.account.quota_paused())
                        .map(|candidate| candidate.account.id().clone()),
                );
            }
            // 原生续写归属和显式固定账号优先于会话偏好，不能把增量状态发送给其他账号
            if let Some(required) = pinned_account.as_ref() {
                excluded.extend(
                    candidates
                        .iter()
                        .filter(|candidate| candidate.account.id() != required)
                        .map(|candidate| candidate.account.id().clone()),
                );
                if affinity
                    .bound_account()
                    .is_some_and(|bound| bound != required)
                {
                    affinity.escape(AffinityEscapeReason::PinnedAccount);
                }
            }
            let mut shortest_retry = None;
            let mut busy_accounts = std::collections::BTreeSet::new();
            let binding_wait_error = |rejection| {
                if rejection == QueueRejection::Timeout
                    && follow_only
                    && pinned_account.is_none()
                    && let Some(account) = binding.as_ref().map(ProviderSessionBinding::account_id)
                {
                    if let Some(candidate) = candidates
                        .iter()
                        .find(|candidate| candidate.account.id() == account)
                    {
                        return if candidate.account.quota_paused() {
                            CredentialSelectionError::IneligibleSessionAccountTimeout(
                                "The parent session's account is paused by its quota limit.",
                            )
                        } else {
                            CredentialSelectionError::QueueRejected(rejection)
                        };
                    }
                    // 沿用选号的冻结模型权限，账号不在当前授权范围时只返回通用原因
                    let account_model = model.for_account(request.attempt, account);
                    let model_denied = account_model.model().is_some()
                        && request.attempt.account_scope().is_some_and(|scope| {
                            scope.allows(account)
                                && !account_model.allows(scope, account, request.attempt)
                        });
                    let reason = if model_denied {
                        "The parent session's account does not allow the requested model."
                    } else {
                        "The parent session's account cannot serve this request."
                    };
                    CredentialSelectionError::IneligibleSessionAccountTimeout(reason)
                } else {
                    CredentialSelectionError::QueueRejected(rejection)
                }
            };

            loop {
                let preferred = rule_target
                    .cloned()
                    .or_else(|| pinned_account.clone())
                    .or_else(|| affinity.preferred_account().cloned());
                let mut context = AccountSelectionContext {
                    policy,
                    now: SystemTime::now(),
                    excluded_accounts: excluded.clone(),
                    busy_accounts: busy_accounts.clone(),
                    preferred_account: preferred.clone(),
                    preferred_account_overrides_weight: true,
                    round_robin_cursor,
                    eligibility,
                    account_scope: request.attempt.account_scope().cloned(),
                    reserved_concurrency,
                };
                for candidate in &candidates {
                    if !waiting.can_try(candidate.account.id()) {
                        context.busy_accounts.insert(candidate.account.id().clone());
                    }
                }
                let selection = match request
                    .attempt
                    .select_account(
                        &self.provider_kind,
                        model.model(),
                        &candidates,
                        &mut context,
                    )
                    .await
                {
                    Ok(selection) => selection,
                    Err(AccountPolicyError::StaleCandidate) => continue 'capacity,
                    Err(AccountPolicyError::Filtered) => {
                        return Err(CredentialSelectionError::PolicyFiltered);
                    }
                    Err(AccountPolicyError::Rejected) => {
                        return Err(CredentialSelectionError::PolicyRejected);
                    }
                    Err(AccountPolicyError::Fault) => {
                        return Err(CredentialSelectionError::PolicyUnavailable);
                    }
                };
                let can_wait_for = |id: &ProviderAccountId| {
                    candidates.iter().any(|candidate| {
                        candidate.account.id() == id
                            && AccountSelector.can_wait_for(candidate, &context)
                    })
                };
                if let Some(queued) = queued_account.as_ref() {
                    if waiting.can_try(queued) && selection.is_some() {
                        refresh_candidates = true;
                    } else if follow_only || can_wait_for(queued) {
                        waiting
                            .wait(std::slice::from_ref(queued))
                            .await
                            .map_err(binding_wait_error)?;
                    } else {
                        refresh_candidates = true;
                    }
                    continue 'capacity;
                }
                let preferred_wait = preferred.as_ref().filter(|account| {
                    !diagnostic
                        && permanent_wait_rejection.is_none()
                        && (permanent_preference.is_some()
                            || (affinity_mode == AccountAffinity::Strict
                                && manual_preference.is_none())
                            || pinned_account.is_some())
                        && queue_policy.max_waiting > 0
                        && can_wait_for(account)
                });
                let capacity = AccountSelector.capacity_snapshot(&candidates, &context);
                // 只约束内置调度；插件的显式选号保留原裁决和完整候选
                // 首次绑定由任意会话请求原子认领；后代只在已有绑定时限制为跟随当前账号
                let selection = if ((follow_only && binding.is_some())
                    || ((affinity_mode == AccountAffinity::Preferred
                        || manual_preference.is_some())
                        && affinity.preferred_account().is_some()))
                    && selection.is_none_or(|selection| !selection.is_policy_choice())
                {
                    // 优先模式先尝试会话主账号，繁忙或不可用时才采用调度结果
                    let preferred = if follow_only {
                        binding.as_ref().map(ProviderSessionBinding::account_id)
                    } else {
                        preferred.as_ref()
                    };
                    if follow_only
                        && preferred.is_some_and(|account| {
                            context.excluded_accounts.contains(account)
                                && !excluded.contains(account)
                        })
                    {
                        return Err(CredentialSelectionError::PolicyFiltered);
                    }
                    let mut follow_context = context.clone();
                    follow_context.now = SystemTime::now();
                    follow_context.excluded_accounts.extend(
                        candidates
                            .iter()
                            .filter(|candidate| preferred != Some(candidate.account.id()))
                            .map(|candidate| candidate.account.id().clone()),
                    );
                    let preferred_selection = AccountSelector.select(&candidates, &follow_context);
                    if follow_only {
                        preferred_selection
                    } else {
                        preferred_selection.or(selection)
                    }
                } else {
                    selection
                };
                // 软亲和只等待本地容量，策略排除不能被当作繁忙账号恢复
                let selection = selection.filter(|selection| {
                    preferred_wait.is_none()
                        || selection.is_policy_choice()
                        || !matches!(
                            selection.preferred(),
                            PreferredAccountSelection::Blocked(
                                AccountSchedulingBlocker::ConcurrencyLimit
                            )
                        )
                });
                request.attempt.trace().account_selection(
                    &candidates,
                    &context,
                    selection.as_ref(),
                );
                // 分流、排队和改绑必须基于本轮完整池，短时观测不能裁决其他账号的准入
                if projection.is_some()
                    && selection.is_none_or(|selection| {
                        Some(selection.candidate().account.id()) != projected_account
                    })
                {
                    if let Some(key) = projection_key.as_ref() {
                        self.scheduling_projection.invalidate(key);
                    }
                    refresh_candidates = true;
                    continue 'capacity;
                }
                let Some(selection) = selection else {
                    if token_directive.is_some() {
                        // 管理偏好不能中断聊天，目标暂不可用时保留指令并按原偏好重选
                        // 每次请求最多退让一次，不放宽权限、原生归属或策略过滤
                        defer_token_directive = true;
                        continue 'capacity;
                    }
                    if follow_only
                        && rule_target.is_none()
                        && let Some(binding) = binding.as_ref()
                    {
                        // 如果整个候选池共用本请求已排除的入口，等待根线程迁移也没有可用出口
                        if !candidates.is_empty()
                            && candidates.iter().all(|candidate| {
                                request
                                    .attempt
                                    .excludes_proxy(candidate.account.outbound_proxy())
                            })
                        {
                            return Err(CredentialSelectionError::NoEligibleCredential);
                        }
                        // 冷却、排除、停用或当前账号不在本次范围时也只等待根线程恢复或迁移
                        waiting
                            .wait(std::slice::from_ref(binding.account_id()))
                            .await
                            .map_err(binding_wait_error)?;
                        continue 'capacity;
                    }
                    if let Some(rejection) = permanent_wait_rejection {
                        return Err(CredentialSelectionError::QueueRejected(rejection));
                    }
                    let wait_candidates = preferred_wait.map_or_else(
                        || AccountSelector.wait_candidates(&candidates, &context),
                        |preferred| vec![preferred.clone()],
                    );
                    if !diagnostic && queue_policy.max_waiting > 0 && !wait_candidates.is_empty() {
                        let result = AccountSelector
                            .wait_for_capacity(
                                &mut waiting,
                                &wait_candidates,
                                &candidates,
                                &context,
                            )
                            .await;
                        if let Err(error) = result
                            && permanent_preference.is_some()
                            && preferred_wait.is_some()
                            && !request.attempt.deadline().is_elapsed()
                        {
                            // 放弃队位后重读完整候选池，只尝试即时可用的账号，不重启等待预算
                            waiting.leave_queue();
                            permanent_wait_rejection = Some(error);
                            continue 'capacity;
                        }
                        result.map_err(|error| {
                            tracing::info!(
                                request_id = request.attempt.request_id().as_str(),
                                queue_layer = "account",
                                queue_wait_ms = waiting.elapsed().as_millis() as u64,
                                reason = %error,
                                "OpenAI 账号排队请求被拒绝"
                            );
                            CredentialSelectionError::QueueRejected(error)
                        })?;
                        continue 'capacity;
                    }
                    // 只判断本次账号范围；空池、认证失效和租约失败不能伪装成额度耗尽
                    // 策略排除与临时容量阻塞分开，保留繁忙账号的可恢复语义
                    let remaining = candidates.iter().filter(|candidate| {
                        !context.excluded_accounts.contains(candidate.account.id())
                    });
                    let mut statuses = remaining.clone().map(|candidate| {
                        candidate
                            .account
                            .status_projection(context.now, candidate.signals.cooldown)
                            .status
                    });
                    let quota_exhausted = !diagnostic
                        && statuses.next() == Some(AccountStatus::QuotaExhausted)
                        && statuses.all(|status| status == AccountStatus::QuotaExhausted);
                    return if !wait_candidates.is_empty() || shortest_retry.is_some() {
                        Err(CredentialSelectionError::CapacityUnavailable {
                            retry_after: shortest_retry,
                        })
                    } else if quota_exhausted {
                        let reset_at = remaining
                            .filter_map(|candidate| {
                                self.quota.exhausted_reset_at(&candidate.account)
                            })
                            .filter(|at| *at > context.now)
                            .min();
                        Err(CredentialSelectionError::QuotaExhausted { reset_at })
                    } else if cyber_policy_scope
                        .as_ref()
                        .and_then(|scope| scope.state.as_ref())
                        .is_some_and(|state| {
                            let mut effective = candidates.iter().filter(|candidate| {
                                pinned_account
                                    .as_ref()
                                    .is_none_or(|id| candidate.account.id() == id)
                            });
                            effective.next().is_some_and(|first| {
                                state.excluded_accounts().contains(first.account.id())
                                    && effective.all(|candidate| {
                                        state.excluded_accounts().contains(candidate.account.id())
                                    })
                            })
                        })
                    {
                        // 仅明确的会话策略排除使用此分类，空池、传输和容量失败保持原分类
                        Err(CredentialSelectionError::SessionPolicyRestricted)
                    } else {
                        Err(CredentialSelectionError::NoEligibleCredential)
                    };
                };
                affinity.observe_preferred_selection(selection.preferred());
                let selected = selection.candidate();
                if rule_target.is_some_and(|target| target != selected.account.id())
                    || diverted_target == Some(selected.account.id())
                {
                    return Err(CredentialSelectionError::NoEligibleCredential);
                }
                // 管理员挂起指令属于发送边界，插件的显式选号也不能绕过
                if session_directive
                    .into_iter()
                    .chain(
                        token_snapshot
                            .iter()
                            .filter(|_| token_selection && permanent.is_none()),
                    )
                    .any(|binding| match binding.directive() {
                        Some(gateway_core::provider_ports::SessionBindingDirective::Reassign) => {
                            binding.account_id() == selected.account.id()
                        }
                        Some(gateway_core::provider_ports::SessionBindingDirective::Target {
                            account_id,
                        }) => account_id != selected.account.id().as_str(),
                        _ => false,
                    })
                {
                    return Err(CredentialSelectionError::NoEligibleCredential);
                }
                let account = candidates
                    .iter()
                    .find(|candidate| candidate.account.id() == selected.account.id())
                    .map(|candidate| candidate.account.clone())
                    .ok_or(CredentialSelectionError::InvalidCredential(None))?;
                // 凭据、状态或额度结论的并发更新会使账号快照失效，必须重新选号并校验资格；
                // 仅额度观测时刻前进时沿用最新快照
                // 在占用租约前完成校验，避免重读被自己的异步释放挡住
                let (account, runtime) = match self
                    .repository
                    .reload_selected_credential(&account)
                    .await
                {
                    Ok(reloaded) => reloaded,
                    Err(CredentialRepositoryError::RevisionConflict(_)) => {
                        if let Some(key) = projection_key.as_ref() {
                            self.scheduling_projection.invalidate(key);
                        }
                        refresh_candidates = true;
                        retry_account_snapshot(request.attempt, &account, &mut snapshot_retries)?;
                        continue 'capacity;
                    }
                    Err(error) => return Err(error.into()),
                };
                if !diagnostic && account.quota_paused() {
                    if let Some(key) = projection_key.as_ref() {
                        self.scheduling_projection.invalidate(key);
                    }
                    refresh_candidates = true;
                    continue 'capacity;
                }
                if queue_replay_probe
                    && request.requires_direct_authentication
                    && account.authentication_kind() != CODEX_AUTHENTICATION_KIND_OAUTH
                {
                    excluded.insert(account.id().clone());
                    continue;
                }
                // 凭据重读和插件选号都可能挂起，取得租约前再次让位于新队首
                if !waiting.can_try(account.id()) {
                    busy_accounts.insert(account.id().clone());
                    continue;
                }
                let allows_account_state_mutation =
                    eligibility.allows_account_state_mutation(account.enabled());
                let lease_request = ProviderSchedulingLeaseRequest::new(
                    self.provider_kind.clone(),
                    account.id().clone(),
                    account.revision(),
                    context.concurrency_limit(&account),
                    request.attempt.deadline(),
                )
                .with_metadata(request.attempt.lease_metadata())
                .with_concurrency_pool(concurrency_pool)
                .with_cancellation(request.attempt.cancellation().clone());
                let lease_request = if queue_replay_probe {
                    lease_request.without_recorded_start().with_metadata(None)
                } else {
                    lease_request
                };
                match self
                    .leases
                    .try_acquire(ProviderLeaseRequest::Scheduling(lease_request))
                    .await?
                {
                    ProviderLeaseAcquisition::Busy { retry_after } => {
                        if projection.is_some() {
                            if let Some(key) = projection_key.as_ref() {
                                self.scheduling_projection.invalidate(key);
                            }
                            refresh_candidates = true;
                            continue 'capacity;
                        }
                        if preferred_wait != Some(account.id())
                            && permanent_preference != Some(account.id())
                        {
                            affinity.observe_lease_busy(account.id());
                        }
                        shortest_retry = minimum_duration(shortest_retry, retry_after);
                        busy_accounts.insert(account.id().clone());
                    }
                    ProviderLeaseAcquisition::Acquired(guard) => {
                        if queue_replay_probe {
                            // 探测没有发送请求，不认领绑定、游标或 Token 请求计数
                            guard.release().await?;
                            return Err(CredentialSelectionError::ClientReplayAvailable);
                        }
                        let regular_account = request
                            .attempt
                            .account_scope()
                            .and_then(|scope| scope.scheduling_role(account.id()))
                            .unwrap_or_else(|| account.scheduling_role())
                            == gateway_core::account::AccountSchedulingRole::Regular;
                        if switched && prior_rule_admission.is_some() {
                            let active = tokio::time::timeout(
                                SESSION_AFFINITY_TIMEOUT,
                                self.session_affinity.token_rule_active(
                                    &self.provider_kind,
                                    token_key.as_ref().expect("rule token key"),
                                    token_snapshot.as_ref().expect("rule binding"),
                                    request
                                        .attempt
                                        .newapi_token_affinity_admission_round()
                                        .expect("rule round"),
                                ),
                            )
                            .await
                            .map_err(binding_store_error)?
                            .map_err(binding_store_error)?;
                            if !active {
                                guard.release().await?;
                                if request.attempt.deadline().is_elapsed() {
                                    return Err(CredentialSelectionError::AccountSnapshotChanged);
                                }
                                continue 'capacity;
                            }
                        }
                        let migration_reason = if let Some(primary) =
                            stale_token.filter(|binding| {
                                regular_account
                                    && token_selection
                                    && request_switched.is_none()
                                    && binding.account_id() != account.id()
                            }) {
                            self.current_primary_migration_reason(request.attempt, primary)
                                .await?
                        } else {
                            None
                        };
                        let token_account = token_snapshot
                            .as_ref()
                            .filter(|_| migration_reason.is_none() && token_directive.is_none())
                            .map_or(account.id(), ProviderSessionBinding::account_id);
                        let rule_admitted = if token_rule.is_some()
                            && prior_rule_admission.is_some()
                        {
                            // 已准入的逻辑请求不再认领或续期当前绑定，过期后也不能创建新一轮
                            true
                        } else if let (Some(rule), Some(state), Some(key)) =
                            (rule, token_request_state.as_ref(), token_key.as_ref())
                        {
                            // 过期重建从零开始，重试复用标记，计数饱和于 u32::MAX
                            let count = if token_snapshot.is_some() {
                                state.count.unwrap_or_default()
                            } else {
                                0
                            };
                            let next_count =
                                if token_snapshot.is_some() && request_switched.is_some() {
                                    count
                                } else {
                                    count.saturating_add(1)
                                };
                            let cursor = assignment_cursor
                                .filter(|_| {
                                    !selection.is_policy_choice()
                                        && selection.preferred() != PreferredAccountSelection::Hit
                                        && regular_account
                                })
                                .map(|cursor| (request.attempt.client_api_key_ref(), cursor));
                            let preserve_token_directive = token_snapshot
                                .as_ref()
                                .is_some_and(|binding| binding.directive().is_some())
                                && (!token_selection
                                    || defer_token_directive
                                    || request_switched.is_some());
                            // 已准入的旧请求只能续期当前绑定，不能把新主账号改回去
                            let primary = if token_snapshot
                                .as_ref()
                                .is_some_and(|binding| binding.directive().is_some())
                            {
                                if preserve_token_directive {
                                    token_snapshot.as_ref().unwrap().account_id()
                                } else {
                                    account.id()
                                }
                            } else if switched {
                                &rule.target_account
                            } else if token_snapshot.is_some() {
                                token_account
                            } else {
                                image_primary_to_keep.unwrap_or_else(|| account.id())
                            };
                            let eligible = round_eligible.unwrap_or_else(|| {
                                rule.initial_account
                                    .as_ref()
                                    .is_none_or(|initial| initial == primary)
                            });
                            let round = if token_snapshot.is_some() {
                                state
                                    .round
                                    .clone()
                                    .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string())
                            } else {
                                uuid::Uuid::new_v4().simple().to_string()
                            };
                            let mut claims = vec![ProviderSessionClaim {
                                key,
                                expected: token_snapshot.as_ref(),
                                account: primary,
                                ttl: policy.openai_session_affinity_ttl(),
                            }];
                            if let Some(session_key) = binding_key.filter(|_| {
                                regular_account
                                    && normal_admission
                                    && !defer_session
                                    && !(state.latched && request_switched == Some(false))
                            }) {
                                let session_account = if switched {
                                    &rule.target_account
                                } else if let Some(primary) = image_primary_to_keep {
                                    primary
                                } else if request_switched.is_some() {
                                    binding
                                        .as_ref()
                                        .map_or(account.id(), ProviderSessionBinding::account_id)
                                } else if let Some(primary) = binding
                                    .as_ref()
                                    .filter(|_| affinity_mode == AccountAffinity::Preferred)
                                {
                                    if token_selection
                                        && primary.account_id() != account.id()
                                        && self
                                            .current_primary_migration_reason(
                                                request.attempt,
                                                primary,
                                            )
                                            .await?
                                            .is_some()
                                    {
                                        account.id()
                                    } else {
                                        primary.account_id()
                                    }
                                } else {
                                    account.id()
                                };
                                claims.push(ProviderSessionClaim {
                                    key: session_key,
                                    expected: binding_snapshot.as_ref(),
                                    account: session_account,
                                    ttl: policy.openai_session_affinity_ttl(),
                                });
                            }
                            let admitted = tokio::time::timeout(
                                SESSION_AFFINITY_TIMEOUT,
                                self.session_affinity.admit_token_request(
                                    &self.provider_kind,
                                    ProviderTokenRequestAdmission {
                                        token_key: key,
                                        request_id: request.attempt.request_id().as_str(),
                                        expected: state.clone(),
                                        next_count: eligible.then_some(next_count),
                                        eligible,
                                        round: &round,
                                        latched: (token_snapshot.is_some() && state.latched)
                                            || switched,
                                        switched: request_switched.unwrap_or(switched),
                                        preserve_token_directive,
                                        ttl: policy.openai_session_affinity_ttl(),
                                        claims: &claims,
                                        cursor,
                                    },
                                ),
                            )
                            .await
                            .map_err(binding_store_error)?
                            .map_err(binding_store_error)?;
                            if !admitted {
                                guard.release().await?;
                                if request.attempt.deadline().is_elapsed() {
                                    return Err(CredentialSelectionError::AccountSnapshotChanged);
                                }
                                continue 'capacity;
                            }
                            request.attempt.record_newapi_token_selection(
                                request_switched.unwrap_or(switched),
                                round,
                                (token_selection && !queue_replay_probe && !diagnostic)
                                    .then_some(account.id()),
                            );
                            true
                        } else {
                            false
                        };
                        let round_robin_admitted = if let Some(cursor) =
                            assignment_cursor.filter(|_| {
                                !rule_admitted
                                    && !selection.is_policy_choice()
                                    && selection.preferred() != PreferredAccountSelection::Hit
                                    && regular_account
                            }) {
                            let mut claims = Vec::with_capacity(2);
                            if let Some(key) = token_key.as_ref().filter(|_| token_selection) {
                                claims.push(ProviderSessionClaim {
                                    key,
                                    expected: token_snapshot.as_ref(),
                                    // 同一 Key 下的新会话也推进游标，不用本次分配覆盖 Key 的管理记录
                                    account: token_account,
                                    ttl: policy.openai_session_affinity_ttl(),
                                });
                            }
                            if let Some(key) = binding_key.filter(|_| normal_admission) {
                                claims.push(ProviderSessionClaim {
                                    key,
                                    expected: binding_snapshot.as_ref(),
                                    account: account.id(),
                                    ttl: policy.openai_session_affinity_ttl(),
                                });
                            }
                            let admitted = tokio::time::timeout(
                                SESSION_AFFINITY_TIMEOUT,
                                self.session_affinity.admit_round_robin(
                                    &self.provider_kind,
                                    ProviderRoundRobinAdmission {
                                        client_key: request.attempt.client_api_key_ref(),
                                        cursor,
                                        claims: &claims,
                                        token_key: token_key.as_ref().filter(|_| token_selection),
                                    },
                                ),
                            )
                            .await
                            .map_err(|source| {
                                ProviderStoreError::caused_by(
                                    gateway_core::provider_ports::ProviderStoreErrorKind::Unavailable,
                                    "admit round robin account",
                                    source,
                                )
                            })??;
                            if !admitted {
                                // CAS 失败必须确认租约释放，再重读绑定和游标
                                guard.release().await?;
                                if request.attempt.deadline().is_elapsed() {
                                    return Err(CredentialSelectionError::AccountSnapshotChanged);
                                }
                                continue 'capacity;
                            }
                            true
                        } else {
                            false
                        };
                        // 先校验 Key 管理版本，冲突后重读指令，不把其他会话的分配当作本次偏好
                        if let Some(key) = token_key.as_ref().filter(|_| {
                            !round_robin_admitted
                                && !rule_admitted
                                && regular_account
                                && (token_selection
                                    || token_snapshot
                                        .as_ref()
                                        .is_some_and(|binding| binding.directive().is_none()))
                        }) {
                            if !self
                                .admit_token(
                                    key,
                                    token_snapshot.as_ref(),
                                    token_account,
                                    policy.openai_session_affinity_ttl(),
                                )
                                .await?
                            {
                                drop(guard);
                                retry_account_snapshot(
                                    request.attempt,
                                    &account,
                                    &mut snapshot_retries,
                                )?;
                                continue 'capacity;
                            }
                            if let Some(reason) = migration_reason {
                                request.attempt.trace().record("account.affinity.migrated", serde_json::json!({
                                    "bindingScope": "token", "fromAccountId": token_snapshot.as_ref().map(|binding| binding.account_id().as_str()),
                                    "toAccountId": account.id().as_str(), "reason": reason,
                                }));
                            }
                        }
                        // 实际请求账号独立于主绑定，保底及待执行指令也应保留实际选号观测
                        if let Some(key) = token_key.as_ref().filter(|_| {
                            token_snapshot.is_some() || (token_selection && regular_account)
                        }) {
                            self.observe_session(
                                key,
                                ProviderAffinityScope::Token,
                                request.attempt,
                                account.id(),
                                policy,
                            )
                            .await?;
                        }
                        let assigned_by_key = permanent_preference.is_some()
                            || manual_preference
                                .is_some_and(|target| target.account_id() == account.id())
                            || matches!(
                                token_directive,
                                Some(
                                    gateway_core::provider_ports::SessionBindingDirective::Target { .. }
                                )
                            );
                        let session_migration_reason = if !rule_admitted
                            && !assigned_by_key
                            && regular_account
                            && safe_chain
                            && affinity_mode == AccountAffinity::Preferred
                        {
                            if let Some(primary) = binding
                                .as_ref()
                                .filter(|binding| binding.account_id() != account.id())
                            {
                                self.current_primary_migration_reason(request.attempt, primary)
                                    .await?
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(key) = binding_key.filter(|_| {
                            !round_robin_admitted
                                && !rule_admitted
                                && !defer_session
                                && regular_account
                                && (normal_admission
                                    || binding_snapshot
                                        .as_ref()
                                        .is_some_and(|binding| binding.directive().is_some()))
                        }) && !self
                            .admit_session(
                                key,
                                binding_snapshot.as_ref(),
                                // 临时分流保留主账号，已确认不可用或持续耗尽时才迁移主绑定
                                image_primary_to_keep
                                    .or_else(|| {
                                        binding
                                            .as_ref()
                                            .filter(|_| {
                                                !assigned_by_key
                                                    && affinity_mode == AccountAffinity::Preferred
                                                    && session_migration_reason.is_none()
                                            })
                                            .map(ProviderSessionBinding::account_id)
                                    })
                                    .unwrap_or_else(|| account.id()),
                                request
                                    .attempt
                                    .account_selection_policy()
                                    .openai_session_affinity_ttl(),
                            )
                            .await?
                        {
                            drop(guard);
                            continue 'capacity;
                        }
                        if let Some(reason) = session_migration_reason {
                            request.attempt.trace().record("account.affinity.migrated", serde_json::json!({
                                "bindingScope": "session", "fromAccountId": binding.as_ref().map(|binding| binding.account_id().as_str()),
                                "toAccountId": account.id().as_str(), "reason": reason,
                            }));
                        }
                        if let Some(key) = binding_key {
                            self.observe_session(
                                key,
                                ProviderAffinityScope::Session,
                                request.attempt,
                                account.id(),
                                policy,
                            )
                            .await?;
                        }
                        let affinity_observation = request.session_affinity_observation;
                        if let Some(target) = permanent
                            && request.attempt.trace().is_enabled()
                        {
                            let reason = if target == account.id() {
                                None
                            } else if permanent_preference.is_none() {
                                Some(AffinityEscapeReason::PinnedAccount)
                            } else {
                                affinity.escape_reason
                            };
                            request.attempt.trace().record("account.affinity.permanent", serde_json::json!({
                                "targetAccountId": target.as_str(), "accountId": account.id().as_str(),
                                "reason": reason.map(AffinityEscapeReason::as_str),
                            }));
                        }
                        let preference_only = manual_preference.is_none() && header_preference;
                        let affinity_telemetry = affinity.telemetry(account.id(), preference_only);
                        tracing::info!(
                            request_id = %request.attempt.request_id(),
                            attempt_index = request.attempt.attempt_index().get(),
                            rotation_strategy = policy.strategy().as_str(),
                            account_id = %account.id(),
                            affinity_hit = affinity_telemetry.affinity_hit,
                            escape_reason = affinity_telemetry
                                .escape_reason
                                .map_or("", AffinityEscapeReason::as_str),
                            account_switch = affinity_telemetry.account_switch,
                            affinity_key_hash = affinity_observation
                                .map_or("", CodexSessionAffinity::key_hash),
                            affinity_anchor_source = affinity_observation
                                .map_or("", CodexSessionAffinity::anchor_source),
                            affinity_anchor = affinity_observation
                                .map_or("", CodexSessionAffinity::anchor),
                            session_id = affinity_observation
                                .and_then(CodexSessionAffinity::session_id)
                                .unwrap_or(""),
                            session_id_present = affinity_observation
                                .is_some_and(CodexSessionAffinity::session_id_present),
                            "OpenAI account selected"
                        );
                        let cookies = runtime
                            .cookies
                            .into_iter()
                            .filter(|cookie| {
                                cookie
                                    .expires_at
                                    .is_none_or(|expires| expires > chrono::Utc::now())
                                    && self.cookie_policy.may_replay(
                                        request.request_url,
                                        &cookie.domain,
                                        &cookie.path,
                                        cookie.host_only,
                                        cookie.secure,
                                    )
                            })
                            .collect();
                        if !waiting.elapsed().is_zero() {
                            request.attempt.trace().record(
                                "account.queue.acquired",
                                serde_json::json!({"waitMs": waiting.elapsed().as_millis() as u64}),
                            );
                        }
                        return Ok(CodexCredentialLease {
                            installation_id: runtime.installation_id,
                            transport: runtime.transport,
                            account,
                            authentication: runtime.authentication,
                            oauth_identity_changed: runtime.oauth_identity_changed,
                            cookies,
                            cyber_policy_scope,
                            allows_account_state_mutation,
                            affinity_telemetry,
                            // 恢复选号已校验原会话，但不认领或迁移根绑定；正文改写成其他
                            // 会话时仍由 validate_translated_selection 重新执行亲和复验
                            admitted_session: binding_key.filter(|_| !header_preference).cloned(),
                            capacity: capacity.map(AccountCapacitySnapshot::with_acquired_request),
                            _guard: guard,
                        });
                    }
                }
            }
        }
    }

    /// 主绑定迁移只认账号级不可用或有效额度耗尽，不将繁忙、冷却和单模型拒绝升级为迁移
    fn primary_migration_reason(
        &self,
        attempt: &AttemptContext,
        account_id: &ProviderAccountId,
        account: Option<&ProviderAccount>,
    ) -> Option<&'static str> {
        // 请求级过滤可以临时借号，目录移除、Key 分组失权或账号用途变更才允许迁移
        if attempt.account_scope().is_some_and(|scope| {
            scope.excluded_by_client_groups(account_id)
                || scope.scheduling_role(account_id)
                    != Some(gateway_core::account::AccountSchedulingRole::Regular)
        }) {
            return Some("account_out_of_scope");
        }
        let Some(account) = account else {
            return Some("account_unavailable");
        };
        if !account.enabled()
            || account.provider() != &self.provider_kind
            || matches!(
                account.credential_state(),
                CredentialState::Expired | CredentialState::Banned | CredentialState::Invalid
            )
        {
            return Some("account_unavailable");
        }
        let recovery_window = attempt.account_selection_policy().queue_policy().timeout;
        let now = SystemTime::now();
        // reset 前后沿用请求冻结的恢复宽限；时间到期不能自行证明额度恢复
        (account.quota().is_exhausted()
            && account.quota().reset_at().is_none_or(|reset| {
                reset
                    .duration_since(now)
                    .unwrap_or_else(|error| error.duration())
                    > recovery_window
            }))
        .then_some("quota_exhausted")
    }

    async fn current_primary_migration_reason(
        &self,
        attempt: &AttemptContext,
        binding: &ProviderSessionBinding,
    ) -> Result<Option<&'static str>, CredentialSelectionError> {
        let account = self
            .repository
            .store()
            .get_account(binding.account_id())
            .await
            .map_err(|source| CredentialSelectionError::Store(ErrorSource::new(source)))?;
        Ok(self.primary_migration_reason(attempt, binding.account_id(), account.as_ref()))
    }

    pub(crate) async fn record_model_unsupported(
        &self,
        account: &ProviderAccount,
        model: &gateway_core::routing::UpstreamModelId,
    ) -> Result<(), ProviderStoreError> {
        let now = SystemTime::now();
        self.cooldowns
            .put_scoped_if_later(ProviderScopedCooldown::new(
                account.id().clone(),
                account.revision(),
                ProviderCooldownScope::upstream_model(model.clone()),
                now.checked_add(MODEL_UNSUPPORTED_COOLDOWN).unwrap_or(now),
            ))
            .await?;
        Ok(())
    }

    pub(crate) async fn remember_turn(
        &self,
        turn: &ProviderSessionAffinityKey,
        session: &CodexSessionAffinity,
        session_ttl: Duration,
    ) -> Result<(), CredentialSelectionError> {
        let mut alias = session.alias_record();
        if session.turn_alias().is_none()
            && let Some(existing) = self.session_for_turn(turn).await?
        {
            // 同一轮次可能保存在线程键下；复验会话与权限后续期原记录，不能因格式不同改写归属
            if existing.key() != session.key() || existing.follow_only() != session.follow_only() {
                return Err(CredentialSelectionError::SessionBound(Box::new(
                    CredentialSelectionError::NoEligibleCredential,
                )));
            }
            alias = existing.alias_record();
        }
        let applied = tokio::time::timeout(
            SESSION_AFFINITY_TIMEOUT,
            self.session_affinity
                .bind_alias(&self.provider_kind, turn, &alias, session_ttl),
        )
        .await
        .map_err(binding_store_error)?
        .map_err(binding_store_error)?;
        if !applied {
            return Err(CredentialSelectionError::SessionBound(Box::new(
                CredentialSelectionError::NoEligibleCredential,
            )));
        }
        Ok(())
    }

    pub(crate) async fn session_for_turn(
        &self,
        turn: &ProviderSessionAffinityKey,
    ) -> Result<Option<CodexSessionAffinity>, CredentialSelectionError> {
        tokio::time::timeout(
            SESSION_AFFINITY_TIMEOUT,
            self.session_affinity.load_alias(&self.provider_kind, turn),
        )
        .await
        .map_err(binding_store_error)?
        .map_err(binding_store_error)
        .map(|alias| alias.map(|alias| CodexSessionAffinity::from_turn_alias(turn.clone(), alias)))
    }

    pub(crate) async fn lookup_session_affinity(
        &self,
        key: &ProviderSessionAffinityKey,
    ) -> Result<Option<ProviderSessionBinding>, CredentialSelectionError> {
        tokio::time::timeout(
            SESSION_AFFINITY_TIMEOUT,
            self.session_affinity.load(&self.provider_kind, key),
        )
        .await
        .map_err(binding_store_error)?
        .map_err(binding_store_error)
    }

    async fn admit_token(
        &self,
        key: &ProviderSessionAffinityKey,
        expected: Option<&ProviderSessionBinding>,
        account: &ProviderAccountId,
        session_ttl: Duration,
    ) -> Result<bool, CredentialSelectionError> {
        tokio::time::timeout(
            SESSION_AFFINITY_TIMEOUT,
            self.session_affinity.compare_and_bind_token(
                &self.provider_kind,
                key,
                expected,
                account,
                session_ttl,
            ),
        )
        .await
        .map_err(binding_store_error)?
        .map(|binding| binding.is_some())
        .map_err(binding_store_error)
    }

    async fn admit_session(
        &self,
        key: &ProviderSessionAffinityKey,
        expected: Option<&ProviderSessionBinding>,
        account: &ProviderAccountId,
        session_ttl: Duration,
    ) -> Result<bool, CredentialSelectionError> {
        tokio::time::timeout(
            SESSION_AFFINITY_TIMEOUT,
            self.session_affinity.compare_and_bind(
                &self.provider_kind,
                key,
                expected,
                account,
                session_ttl,
            ),
        )
        .await
        .map_err(binding_store_error)?
        .map(|binding| binding.is_some())
        .map_err(binding_store_error)
    }

    async fn prepare_cyber_policy_scope(
        &self,
        key: Option<&ProviderSessionAffinityKey>,
    ) -> Option<CodexCyberPolicyScope> {
        let key = key?.clone();
        let state = match tokio::time::timeout(
            CYBER_POLICY_TIMEOUT,
            self.session_exclusions.load(&self.provider_kind, &key),
        )
        .await
        {
            Ok(Ok(state)) => state,
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "OpenAI cyber policy state read failed open");
                None
            }
            Err(_) => {
                tracing::warn!(
                    timeout_ms = CYBER_POLICY_TIMEOUT.as_millis(),
                    "OpenAI cyber policy state read timed out"
                );
                None
            }
        };
        Some(CodexCyberPolicyScope { key, state })
    }

    pub(crate) async fn record_cyber_policy_failure(
        &self,
        scope: Option<&CodexCyberPolicyScope>,
        account: &ProviderAccount,
    ) {
        let Some(scope) = scope else {
            return;
        };
        match tokio::time::timeout(
            CYBER_POLICY_TIMEOUT,
            self.session_exclusions.record_failure(
                &self.provider_kind,
                &scope.key,
                account.id(),
                CYBER_POLICY_SESSION_TTL,
            ),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::warn!(
                    account_id = %account.id(),
                    error = %error,
                    "OpenAI cyber policy exclusion write failed open"
                );
            }
            Err(_) => {
                tracing::warn!(
                    account_id = %account.id(),
                    timeout_ms = CYBER_POLICY_TIMEOUT.as_millis(),
                    "OpenAI cyber policy exclusion write timed out"
                );
            }
        }
    }

    pub(crate) async fn observe_cyber_policy_success(&self, scope: Option<&CodexCyberPolicyScope>) {
        let Some(scope) = scope.filter(|scope| scope.state.is_some()) else {
            return;
        };
        let Some(state) = scope.state.as_ref() else {
            return;
        };
        match tokio::time::timeout(
            CYBER_POLICY_TIMEOUT,
            self.session_exclusions
                .clear(&self.provider_kind, &scope.key, state.revision()),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "OpenAI cyber policy exclusion clear failed open");
            }
            Err(_) => {
                tracing::warn!(
                    timeout_ms = CYBER_POLICY_TIMEOUT.as_millis(),
                    "OpenAI cyber policy exclusion clear timed out"
                );
            }
        }
    }

    pub async fn record_failure(
        &self,
        account: &ProviderAccount,
        failure: CodexAccountFailure,
        message: Option<String>,
    ) -> Result<(), CredentialSelectionError> {
        let now = SystemTime::now();
        let message = message.filter(|value| !value.trim().is_empty());
        match failure {
            CodexAccountFailure::CredentialExpired => {
                if account.authentication_kind() == CODEX_AUTHENTICATION_KIND_OAUTH
                    && account.has_refresh_token()
                    && account
                        .access_token_expires_at()
                        .is_some_and(|expires_at| expires_at <= now)
                    && refresh_recovery_deadline(account.access_token_expires_at())
                        .is_some_and(|deadline| deadline > now)
                {
                    tracing::info!(
                        account_id = %account.id(),
                        access_token_expires_at = ?account.access_token_expires_at()
                            .map(chrono::DateTime::<chrono::Utc>::from),
                        recovery_deadline = ?refresh_recovery_deadline(account.access_token_expires_at())
                            .map(chrono::DateTime::<chrono::Utc>::from),
                        "OpenAI access token expired; retaining account for bounded OAuth refresh recovery"
                    );
                    return self
                        .apply_credential_state(
                            account,
                            CredentialState::Ready,
                            AccountErrorReason::AccessTokenExpired,
                            now,
                            message,
                        )
                        .await;
                }
                self.apply_credential_state(
                    account,
                    CredentialState::Expired,
                    AccountErrorReason::AccessTokenExpired,
                    now,
                    message,
                )
                .await
            }
            CodexAccountFailure::IdentityVerificationRequired => {
                self.apply_credential_state(
                    account,
                    CredentialState::Invalid,
                    AccountErrorReason::AccountUnverified,
                    now,
                    message,
                )
                .await
            }
            CodexAccountFailure::Banned => {
                self.apply_credential_state(
                    account,
                    CredentialState::Banned,
                    AccountErrorReason::AccountBanned,
                    now,
                    message,
                )
                .await
            }
            CodexAccountFailure::QuotaExhausted => self
                .quota
                .record_confirmed_exhaustion(
                    account,
                    QuotaState::exhausted(QuotaEvidence::PaymentRequired, now, None),
                )
                .await
                .map_err(|source| CredentialSelectionError::Store(ErrorSource::new(source))),
            CodexAccountFailure::SpendLimitExceeded => self
                .quota
                .record_confirmed_exhaustion(
                    account,
                    QuotaState::exhausted(QuotaEvidence::ProviderDenied, now, None),
                )
                .await
                .map_err(|source| CredentialSelectionError::Store(ErrorSource::new(source))),
            CodexAccountFailure::UsageLimitExhausted {
                reset_at,
                window_minutes,
            } => self
                .quota
                .record_confirmed_exhaustion(
                    account,
                    QuotaState::exhausted(QuotaEvidence::UsageLimitReached, now, reset_at)
                        .with_limit_window_minutes(window_minutes),
                )
                .await
                .map_err(|source| CredentialSelectionError::Store(ErrorSource::new(source))),
            // 429：临时限流只写运行时冷却，不改变凭据或额度事实
            CodexAccountFailure::RateLimited { retry_after } => {
                self.quota
                    .apply_rate_limit_429(account, retry_after, now)
                    .await
                    .map_err(|source| CredentialSelectionError::Store(ErrorSource::new(source)))?;
                Ok(())
            }
            // Cloudflare 挑战：内存退避表（记录风险计数），不写账号事实
            CodexAccountFailure::CloudflareChallenge { retry_after } => {
                let delay = self.cloudflare_challenge_delay(account.id(), now, retry_after);
                let recovery = now
                    .checked_add(delay)
                    .map_or(CookieRecovery::Clear, CookieRecovery::ExpireAt);
                self.apply_cookie_recovery(account, recovery).await?;
                Ok(())
            }
            // Cloudflare 路径被封：连续超阈值才置 Invalid；否则内存退避
            CodexAccountFailure::CloudflarePathBlocked => {
                let blocked = self.record_cloudflare_path_block(account.id(), now);
                if blocked >= CLOUDFLARE_PATH_BLOCK_THRESHOLD {
                    self.apply_credential_state(
                        account,
                        CredentialState::Invalid,
                        AccountErrorReason::CredentialInvalid,
                        now,
                        message,
                    )
                    .await?;
                }
                self.apply_cookie_recovery(account, CookieRecovery::Clear)
                    .await?;
                Ok(())
            }
        }
    }

    async fn apply_credential_state(
        &self,
        account: &ProviderAccount,
        credential_state: CredentialState,
        error_reason: AccountErrorReason,
        observed_at: SystemTime,
        message: Option<String>,
    ) -> Result<(), CredentialSelectionError> {
        self.repository
            .apply_state_with_reason(
                account,
                credential_state,
                observed_at,
                Some(error_reason),
                message,
            )
            .await?;
        Ok(())
    }

    pub async fn record_success(&self, account: &ProviderAccount) {
        self.restore_recoverable_account_state(account).await;
        self.risk_recovery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(account.id().as_str());
        // 绑定只在发送前认领，迟到的响应不能迁移或复活已经过期的会话绑定
    }

    async fn restore_recoverable_account_state(&self, account: &ProviderAccount) {
        let Ok(current) = self.current_account(account.id()).await else {
            return;
        };
        if current.provider() != &self.provider_kind
            || current.revision() != account.revision()
            || !current.enabled()
        {
            return;
        }
        let observed_at = SystemTime::now();
        if current.credential_state() != CredentialState::Ready
            && let Err(error) = self
                .repository
                .apply_state(&current, CredentialState::Ready, observed_at)
                .await
        {
            tracing::warn!(
                account_id = %account.id(),
                error = %error,
                "OpenAI credential recovery after successful upstream response failed"
            );
        }
        // 被动响应可能已在本次成功之后写入更晚的窗口耗尽事实，不能用成功回调覆盖它
        let newer_quota = current.quota_fact().observed_at().is_some_and(|current| {
            account
                .quota_fact()
                .observed_at()
                .is_none_or(|selected| current > selected)
        });
        if !newer_quota
            && let Err(error) = self
                .quota
                .record_successful_inference(&current, observed_at)
                .await
        {
            tracing::warn!(
                account_id = %account.id(),
                error = %error,
                "OpenAI quota recovery after successful upstream response failed"
            );
        }
    }

    pub async fn current_account(
        &self,
        account_id: &ProviderAccountId,
    ) -> Result<ProviderAccount, CredentialSelectionError> {
        self.repository
            .store()
            .get_account(account_id)
            .await
            .map_err(|source| CredentialSelectionError::Store(ErrorSource::new(source)))?
            .ok_or(CredentialSelectionError::InvalidCredential(None))
    }

    pub async fn capture_response_cookies(
        &self,
        account: &ProviderAccount,
        response_origin: &Url,
        headers: &[String],
    ) -> Result<CodexCookieCaptureOutcome, CredentialSelectionError> {
        if account.authentication_kind() != CODEX_AUTHENTICATION_KIND_OAUTH {
            return Ok(CodexCookieCaptureOutcome {
                credential_revision: None,
                rejected: headers.len(),
            });
        }
        let parsed = self.cookie_policy.parse_response_headers(
            account.id().as_str(),
            account.revision().get(),
            response_origin,
            headers,
            chrono::Utc::now(),
        );
        if parsed.inputs.is_empty() {
            return Ok(CodexCookieCaptureOutcome {
                credential_revision: None,
                rejected: parsed.rejected,
            });
        }
        let mut data = self.repository.load_complete_data(account).await?;
        let Some(cookies) = data.cookies_mut() else {
            return Ok(CodexCookieCaptureOutcome {
                credential_revision: None,
                rejected: headers.len(),
            });
        };
        for input in parsed.inputs {
            let scope = self.cookie_policy.validate_capture(
                &input.response_origin,
                input.domain_attribute.as_deref(),
                &input.name,
                &input.path,
            )?;
            cookies.retain(|cookie| {
                !(cookie.name == input.name
                    && cookie.domain == scope.domain
                    && cookie.path == input.path)
            });
            if !input.delete {
                cookies.push(CodexCookie {
                    name: input.name,
                    value: input.value.expose_secret().to_owned(),
                    domain: scope.domain,
                    path: input.path,
                    host_only: scope.host_only,
                    secure: input.secure,
                    expires_at: input.expires_at,
                });
            }
        }
        let revision = self.repository.compare_and_swap_data(account, data).await?;
        Ok(CodexCookieCaptureOutcome {
            credential_revision: Some(revision.get()),
            rejected: parsed.rejected,
        })
    }

    fn cloudflare_challenge_delay(
        &self,
        account_id: &ProviderAccountId,
        now: SystemTime,
        retry_after: Option<Duration>,
    ) -> Duration {
        let mut recovery = self
            .risk_recovery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = active_risk_recovery(&mut recovery, account_id.as_str(), now);
        state.challenge_count = state.challenge_count.saturating_add(1);
        state.observed_at = now;
        let index = usize::try_from(state.challenge_count.saturating_sub(1))
            .unwrap_or(usize::MAX)
            .min(CLOUDFLARE_CHALLENGE_BACKOFF.len() - 1);
        retry_after
            .unwrap_or_default()
            .max(CLOUDFLARE_CHALLENGE_BACKOFF[index])
    }

    fn record_cloudflare_path_block(&self, account_id: &ProviderAccountId, now: SystemTime) -> u32 {
        let mut recovery = self
            .risk_recovery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = active_risk_recovery(&mut recovery, account_id.as_str(), now);
        state.path_block_count = state.path_block_count.saturating_add(1);
        state.observed_at = now;
        state.path_block_count
    }

    async fn apply_cookie_recovery(
        &self,
        account: &ProviderAccount,
        recovery: CookieRecovery,
    ) -> Result<(), CredentialSelectionError> {
        let mut data = self.repository.load_complete_data(account).await?;
        if data.cookies().is_empty() {
            return Ok(());
        }
        let Some(cookies) = data.cookies_mut() else {
            return Ok(());
        };
        match recovery {
            CookieRecovery::ExpireAt(expires_at) => {
                let expires_at = chrono::DateTime::<chrono::Utc>::from(expires_at);
                for cookie in cookies {
                    cookie.expires_at = Some(
                        cookie
                            .expires_at
                            .map_or(expires_at, |current| current.min(expires_at)),
                    );
                }
            }
            CookieRecovery::Clear => cookies.clear(),
        }
        self.repository.compare_and_swap_data(account, data).await?;
        Ok(())
    }
}

fn binding_store_error(
    source: impl std::error::Error + Send + Sync + 'static,
) -> CredentialSelectionError {
    CredentialSelectionError::SessionBound(Box::new(CredentialSelectionError::Store(
        ErrorSource::new(source),
    )))
}

fn affinity_selection_for_bound_account(
    account_id: ProviderAccountId,
    candidates: &[AccountCandidate],
    now: SystemTime,
) -> AffinitySelection {
    let Some(candidate) = candidates
        .iter()
        .find(|candidate| candidate.account.id() == &account_id)
    else {
        return AffinitySelection::escaped(account_id, AffinityEscapeReason::HardUnavailable);
    };
    match candidate
        .account
        .status_projection(now, candidate.signals.cooldown)
        .status
    {
        AccountStatus::Normal => AffinitySelection::preferred(account_id),
        AccountStatus::QuotaPaused
        | AccountStatus::QuotaExhausted
        | AccountStatus::RateLimited
        | AccountStatus::Disabled
        | AccountStatus::Error => {
            AffinitySelection::escaped(account_id, affinity_unavailable_reason(candidate, now))
        }
    }
}

fn affinity_unavailable_reason(
    candidate: &AccountCandidate,
    now: SystemTime,
) -> AffinityEscapeReason {
    match candidate
        .account
        .status_projection(now, candidate.signals.cooldown)
        .status
    {
        AccountStatus::QuotaExhausted => AffinityEscapeReason::QuotaExhausted,
        AccountStatus::RateLimited | AccountStatus::QuotaPaused => AffinityEscapeReason::Cooldown,
        AccountStatus::Normal => AffinityEscapeReason::SelectionInvariant,
        AccountStatus::Disabled | AccountStatus::Error => AffinityEscapeReason::HardUnavailable,
    }
}

fn active_risk_recovery<'a>(
    recovery: &'a mut HashMap<String, RiskRecoveryState>,
    account_id: &str,
    now: SystemTime,
) -> &'a mut RiskRecoveryState {
    recovery.retain(|_, state| match now.duration_since(state.observed_at) {
        Ok(elapsed) => elapsed <= CLOUDFLARE_RECOVERY_STALE_AFTER,
        Err(_) => true,
    });
    recovery
        .entry(account_id.to_owned())
        .or_insert(RiskRecoveryState {
            challenge_count: 0,
            path_block_count: 0,
            observed_at: now,
        })
}

impl fmt::Debug for CodexCredentialSelector {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CodexCredentialSelector")
            .field("repository", &"ProviderAccountStore")
            .field("leases", &"ProviderLeasePort")
            .field("quota", &"CodexCredentialQuotaService")
            .field("cookie_policy", &self.cookie_policy)
            .finish()
    }
}

pub struct CodexCredentialLease {
    transport: super::ResponsesTransport,
    account: ProviderAccount,
    authentication: CodexRuntimeAuthentication,
    oauth_identity_changed: bool,
    cookies: Vec<RuntimeCodexCookie>,
    installation_id: String,
    cyber_policy_scope: Option<CodexCyberPolicyScope>,
    allows_account_state_mutation: bool,
    affinity_telemetry: AffinityTelemetry,
    // 已复验会话允许完成；恢复租约不迁移根绑定，只有中间件改写会话身份时重新复验
    admitted_session: Option<ProviderSessionAffinityKey>,
    capacity: Option<AccountCapacitySnapshot>,
    _guard: Box<dyn ProviderLeaseGuard>,
}

impl CodexCredentialLease {
    pub(crate) const fn oauth_identity_changed(&self) -> bool {
        self.oauth_identity_changed
    }

    pub(crate) const fn transport(&self) -> super::ResponsesTransport {
        self.transport
    }

    #[must_use]
    pub const fn account(&self) -> &ProviderAccount {
        &self.account
    }

    #[must_use]
    pub const fn account_id(&self) -> &ProviderAccountId {
        self.account.id()
    }

    #[must_use]
    pub const fn authentication(&self) -> &CodexRuntimeAuthentication {
        &self.authentication
    }

    #[must_use]
    pub fn cookies(&self) -> &[RuntimeCodexCookie] {
        &self.cookies
    }

    #[must_use]
    pub fn installation_id(&self) -> &str {
        &self.installation_id
    }

    #[must_use]
    pub(crate) const fn cyber_policy_scope(&self) -> Option<&CodexCyberPolicyScope> {
        self.cyber_policy_scope.as_ref()
    }

    /// 租约保留本次选号的回写权限，覆盖成功、失败与流式反馈
    #[must_use]
    pub(crate) const fn allows_account_state_mutation(&self) -> bool {
        self.allows_account_state_mutation
    }

    #[must_use]
    pub const fn affinity_hit(&self) -> bool {
        self.affinity_telemetry.affinity_hit
    }

    #[must_use]
    pub const fn escape_reason(&self) -> Option<&'static str> {
        match self.affinity_telemetry.escape_reason {
            Some(reason) => Some(reason.as_str()),
            None => None,
        }
    }

    #[must_use]
    pub const fn account_switch(&self) -> bool {
        self.affinity_telemetry.account_switch
    }

    #[must_use]
    pub const fn capacity_snapshot(&self) -> Option<AccountCapacitySnapshot> {
        self.capacity
    }
}

impl fmt::Debug for CodexCredentialLease {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CodexCredentialLease")
            .field("account", &self.account)
            .field("authentication", &"<redacted>")
            .field("cookies", &self.cookies)
            .field("installation_id", &"<pseudonymous>")
            .finish()
    }
}

fn retry_account_snapshot(
    attempt: &AttemptContext,
    account: &ProviderAccount,
    retries: &mut u32,
) -> Result<(), CredentialSelectionError> {
    let retry = *retries < MAX_ACCOUNT_SNAPSHOT_RETRIES;
    if retry {
        *retries += 1;
    }
    attempt.trace().record(
        "account.snapshot_conflict",
        serde_json::json!({
            "accountId": account.id().as_str(),
            "credentialRevision": account.revision().get(),
            "retry": retry,
            "retryCount": *retries,
            "maxRetries": MAX_ACCOUNT_SNAPSHOT_RETRIES,
        }),
    );
    if retry {
        Ok(())
    } else {
        Err(CredentialSelectionError::AccountSnapshotChanged)
    }
}

#[derive(Debug, Error)]
pub enum CredentialSelectionError {
    #[error("request was cancelled")]
    Cancelled,
    #[error("session account changed during native continuation")]
    ContinuationOwnerChanged,
    #[error("an account is immediately available for client replay")]
    ClientReplayAvailable,
    #[error("session account binding cannot be bypassed: {0}")]
    SessionBound(#[source] Box<CredentialSelectionError>),
    #[error(transparent)]
    QueueRejected(#[from] QueueRejection),
    #[error("{0} Timed out waiting for the session to switch accounts.")]
    IneligibleSessionAccountTimeout(&'static str),
    #[error("no eligible Codex account")]
    NoEligibleCredential,
    #[error("upstream safety policy temporarily excludes accounts for this session")]
    SessionPolicyRestricted,
    #[error("all eligible Codex accounts have exhausted their quota")]
    QuotaExhausted { reset_at: Option<SystemTime> },
    #[error("Codex account capacity is unavailable")]
    CapacityUnavailable { retry_after: Option<Duration> },
    #[error("Codex account data is invalid")]
    InvalidCredential(#[source] Option<ErrorSource>),
    #[error("Codex account changed repeatedly during selection")]
    AccountSnapshotChanged,
    #[error("Codex credential revision conflict")]
    RevisionConflict(#[source] ErrorSource),
    #[error("Codex account store is unavailable")]
    Store(#[source] ErrorSource),
    #[error("Codex account lease runtime is unavailable")]
    Coordinator(#[source] ProviderStoreError),
    #[error("Codex Cookie policy rejected the value")]
    CookiePolicy(#[source] super::cookie::CookiePolicyError),
    #[error("account scheduling policy left no selectable account")]
    PolicyFiltered,
    #[error("account scheduling policy rejected the request")]
    PolicyRejected,
    #[error("account scheduling policy is unavailable")]
    PolicyUnavailable,
}

impl From<CredentialRepositoryError> for CredentialSelectionError {
    fn from(error: CredentialRepositoryError) -> Self {
        match &error {
            CredentialRepositoryError::InvalidCredentialData(_) => {
                Self::InvalidCredential(Some(ErrorSource::new(error)))
            }
            CredentialRepositoryError::RevisionConflict(_) => {
                Self::RevisionConflict(ErrorSource::new(error))
            }
            CredentialRepositoryError::Store(_) => Self::Store(ErrorSource::new(error)),
        }
    }
}

impl From<ProviderStoreError> for CredentialSelectionError {
    fn from(error: ProviderStoreError) -> Self {
        Self::Coordinator(error)
    }
}

impl From<super::cookie::CookiePolicyError> for CredentialSelectionError {
    fn from(error: super::cookie::CookiePolicyError) -> Self {
        Self::CookiePolicy(error)
    }
}

fn minimum_duration(current: Option<Duration>, candidate: Option<Duration>) -> Option<Duration> {
    match (current, candidate) {
        (Some(current), Some(candidate)) => Some(current.min(candidate)),
        (Some(current), None) => Some(current),
        (None, candidate) => candidate,
    }
}
