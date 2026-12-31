//! 管理控制面所需的持久化能力
//!
//! 端口按业务资源拆分，方法使用领域模型，不暴露连接池、事务或 Redis client

use std::{collections::BTreeMap, net::IpAddr, sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::backup::BackupStorePorts;
use crate::model::{
    MutationContext, Revision,
    account_groups::{
        AccountGroupListQuery, AccountGroupMemberFact, AccountGroupMutation,
        AccountGroupOptionsPage, AccountGroupPage, DeleteAccountGroup, NewAccountGroup,
        SetAccountGroupEnabled, UpdateAccountGroup,
    },
    accounts::{
        AccountListQuery, AccountModelTest, AccountModelTestDetail, AccountModelTestOutcome,
        AccountPage, AccountPageItem, AccountRuntimeSnapshot, AccountUpdateResult, AccountUsage,
        AccountUsageWindowBasis, AccountUsageWindowQuery, AccountUsageWindowResult,
        AccountsUpdateResult, BatchUpdateAccounts, DeleteAccounts, UpdateAccount,
    },
    auth::{AdminAuditEvent, AuthSession},
    client_keys::{
        BatchUpdateClientKeys, ClientKeyListQuery, ClientKeyPage, ClientKeyRecord, ClientKeySecret,
        DeleteClientKey, NewClientKey, ResetClientKeyBudget, SetClientKeyEnabled, UpdateClientKey,
        UpdateClientKeyBudgetLimits,
    },
    observability::{
        DashboardObservation, DashboardQuery, DiagnosticDimension, DiagnosticsObservation,
        Granularity, OpsErrorPage, OpsErrorQuery, RequestMetricPoint, TimeRange,
        UsageBillingProjection, UsageCalculatedBillingFact, UsageDetail, UsageFilter,
        UsageInsightsObservation, UsageOverview, UsagePage, UsageQuery,
    },
    provider_credentials::{
        AuthorizationCommit, CredentialDetails, CredentialImportCommit, CredentialImportResult,
        CredentialMutationResult, CredentialRotationCommit, ProviderExportCredentialInput,
    },
    quota_forecast_sampling::QuotaForecastHistory,
    settings::{AdminApiKey, AdminApiKeyMutation, ReplaceRuntimeSettings, RuntimeSettings},
};

/// 管理端可判定的持久化失败类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminStoreErrorKind {
    Invalid,
    NotFound,
    StaleRevision,
    DuplicateName,
    Conflict,
    Unavailable,
}

/// 隐藏数据库实现细节的持久化错误
#[derive(Debug, Clone, thiserror::Error)]
#[error("{resource} store operation failed: {message}")]
pub struct AdminStoreError {
    kind: AdminStoreErrorKind,
    resource: &'static str,
    message: String,
    source: Option<gateway_core::error::ErrorSource>,
}

impl AdminStoreError {
    #[must_use]
    pub fn new(
        kind: AdminStoreErrorKind,
        resource: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            resource,
            message: message.into(),
            source: None,
        }
    }

    /// 来源留在内部诊断链，公开消息不展开基础设施错误
    #[must_use]
    pub fn with_source(mut self, source: impl Into<gateway_core::error::ErrorSource>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// 清理失败不覆盖最初操作的分类与原因
    #[must_use]
    pub fn with_cleanup(mut self, cleanup: impl Into<gateway_core::error::ErrorSource>) -> Self {
        self.source = Some(gateway_core::error::ErrorSource::cleanup(
            self.source.take(),
            cleanup,
        ));
        self
    }

    #[must_use]
    pub const fn kind(&self) -> AdminStoreErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn resource(&self) -> &'static str {
        self.resource
    }
}

pub type AdminStoreResult<T> = Result<T, AdminStoreError>;

/// 在持有密钥行锁时用 Provider 准备好的纯合并操作更新原有画像
pub type BatchClientKeyProfileMerger = Box<
    dyn Fn(&mut crate::model::client_keys::ProviderRequestProfileOverrides) -> AdminStoreResult<()>
        + Send
        + Sync,
>;

fn model_tests_unavailable() -> AdminStoreError {
    AdminStoreError::new(
        AdminStoreErrorKind::Unavailable,
        "model tests",
        "store unavailable",
    )
}

/// 账号目录与公共账号写操作
#[async_trait]
pub trait AccountStore:
    super::reset_credit_automation::ResetCreditAutomationStore + Send + Sync
{
    async fn begin_model_test(&self, _test: &AccountModelTestDetail) -> AdminStoreResult<()> {
        Err(model_tests_unavailable())
    }

    async fn finish_model_test(
        &self,
        _id: uuid::Uuid,
        _account_id: &str,
        _outcome: AccountModelTestOutcome,
        _keep: i64,
    ) -> AdminStoreResult<()> {
        Err(model_tests_unavailable())
    }

    async fn list_model_tests(
        &self,
        _account_id: Option<&str>,
        _offset: i64,
        _limit: i64,
    ) -> AdminStoreResult<(Vec<AccountModelTest>, u64)> {
        Err(model_tests_unavailable())
    }

    async fn expired_model_tests(
        &self,
        _account_id: Option<&str>,
        _before: DateTime<Utc>,
    ) -> AdminStoreResult<Vec<(uuid::Uuid, String)>> {
        Err(model_tests_unavailable())
    }

    async fn model_test_detail(
        &self,
        _id: uuid::Uuid,
    ) -> AdminStoreResult<Option<AccountModelTestDetail>> {
        Err(model_tests_unavailable())
    }

    async fn model_test_image(
        &self,
        _id: uuid::Uuid,
    ) -> AdminStoreResult<Option<(String, Vec<u8>)>> {
        Err(model_tests_unavailable())
    }

    async fn list_accounts(
        &self,
        query: AccountListQuery,
        runtime: AccountRuntimeSnapshot,
    ) -> AdminStoreResult<AccountPage>;

    async fn load_account(
        &self,
        account_id: &str,
        runtime: AccountRuntimeSnapshot,
    ) -> AdminStoreResult<Option<AccountPageItem>>;

    async fn account_exists(&self, account_id: &str) -> AdminStoreResult<bool>;
    /// 只读取账号记录，不加载运行配置、分组或额度展示
    async fn load_account_record(
        &self,
        account_id: &gateway_core::account::ProviderAccountId,
    ) -> AdminStoreResult<Option<crate::model::accounts::AccountRecord>>;

    async fn load_account_usage(
        &self,
        range: TimeRange,
        account_ids: &[String],
    ) -> AdminStoreResult<Vec<AccountUsage>>;

    async fn load_account_usage_by_windows(
        &self,
        windows: &[AccountUsageWindowQuery],
        basis: AccountUsageWindowBasis,
    ) -> AdminStoreResult<Vec<AccountUsageWindowResult>>;

    /// 从同一数据库语句取得截止快照的累计用量和有界历史观测
    async fn load_quota_forecast_history(
        &self,
        window: &AccountUsageWindowQuery,
    ) -> AdminStoreResult<QuotaForecastHistory>;

    async fn credential_details(
        &self,
        provider_kind: &gateway_core::routing::ProviderKind,
        account_id: &gateway_core::account::ProviderAccountId,
    ) -> AdminStoreResult<Option<CredentialDetails>>;

    /// 按全局账号 ID 读取时，由数据库记录提供权威 Provider 归属
    async fn credential_details_by_id(
        &self,
        account_id: &gateway_core::account::ProviderAccountId,
    ) -> AdminStoreResult<Option<CredentialDetails>>;

    async fn load_credentials_for_export(
        &self,
        provider_kind: &gateway_core::routing::ProviderKind,
        account_ids: &[gateway_core::account::ProviderAccountId],
    ) -> AdminStoreResult<Vec<ProviderExportCredentialInput>>;

    async fn commit_credential_import(
        &self,
        command: CredentialImportCommit,
        context: &MutationContext,
    ) -> AdminStoreResult<CredentialImportResult>;

    async fn commit_authorization(
        &self,
        command: AuthorizationCommit,
        context: &MutationContext,
    ) -> AdminStoreResult<crate::model::provider_credentials::AuthorizationCommitResult>;

    /// 已提交的授权结果独立于 Redis 临时状态；只有原管理员身份可读
    async fn authorization_receipt(
        &self,
        key: &crate::model::provider_credentials::AuthorizationReceiptKey,
    ) -> AdminStoreResult<Option<crate::model::provider_credentials::CredentialMutationResult>>;

    async fn commit_credential_rotation(
        &self,
        command: CredentialRotationCommit,
        context: &MutationContext,
    ) -> AdminStoreResult<CredentialMutationResult>;

    async fn commit_credential_refresh(
        &self,
        command: CredentialRotationCommit,
        context: &MutationContext,
    ) -> AdminStoreResult<CredentialMutationResult>;

    async fn update_account(
        &self,
        command: UpdateAccount,
        context: &MutationContext,
    ) -> AdminStoreResult<AccountUpdateResult>;

    async fn recover_account(
        &self,
        account_id: &gateway_core::account::ProviderAccountId,
        context: &MutationContext,
    ) -> AdminStoreResult<AccountUpdateResult>;

    async fn batch_update_accounts(
        &self,
        command: BatchUpdateAccounts,
        pauses: crate::model::accounts::PreparedQuotaPauses,
        context: &MutationContext,
    ) -> AdminStoreResult<AccountsUpdateResult>;

    async fn delete_accounts(
        &self,
        command: DeleteAccounts,
        context: &MutationContext,
    ) -> AdminStoreResult<Revision>;

    async fn record_credential_export(
        &self,
        account_ids: &[gateway_core::account::ProviderAccountId],
        context: &MutationContext,
    ) -> AdminStoreResult<()>;
}

/// 按输入顺序读取已经装配的队列与租约，不参与准入和队位分配
#[async_trait]
pub trait QueueStore: Send + Sync {
    async fn accounts(
        &self,
        ids: &[gateway_core::account::ProviderAccountId],
        pool: gateway_core::provider_ports::ProviderConcurrencyPool,
    ) -> Vec<crate::model::observability::QueueCounts>;

    async fn keys(
        &self,
        ids: &[gateway_core::policy::ClientApiKeyId],
    ) -> Vec<crate::model::observability::QueueCounts>;
}

/// 可丢失账号运行态的管理读端口；跨存储编排由 Admin application service 拥有
#[async_trait]
pub trait AccountRuntimeStore: Send + Sync {
    async fn account_concurrency(
        &self,
        account_id: &str,
        offset: u64,
        limit: u32,
    ) -> AdminStoreResult<crate::model::accounts::AccountConcurrencyPage>;

    async fn active_rate_limits(&self) -> AdminStoreResult<AccountRuntimeSnapshot>;
    async fn account_runtime(
        &self,
        account_ids: &[String],
    ) -> AdminStoreResult<AccountRuntimeSnapshot>;

    /// 只需账号可用状态时不读取在途租约，避免池规模放大容量查询
    async fn account_rate_limits(
        &self,
        account_ids: &[String],
    ) -> AdminStoreResult<AccountRuntimeSnapshot> {
        self.account_runtime(account_ids).await
    }

    /// 账号错误保护中的账号与其冻结快照；临时限流不包含在内
    async fn active_freezes(
        &self,
    ) -> AdminStoreResult<BTreeMap<String, crate::model::accounts::AccountFreeze>>;

    /// 仅当冻结快照仍匹配时解除或顺延；旧探测不得覆盖手动恢复或新一轮冻结
    async fn finish_freeze(
        &self,
        account_id: &str,
        expected: &crate::model::accounts::AccountFreeze,
        postpone_until: Option<DateTime<Utc>>,
    ) -> AdminStoreResult<bool>;
}

/// 控制面凭据、统一会话、登录限流与管理员安全审计
#[async_trait]
pub trait AuthStore: Send + Sync {
    async fn load_password_hash(&self, admin_user_id: &str) -> AdminStoreResult<Option<String>>;
    /// 密码更新与审计必须在同一事务提交；旧哈希不匹配时不写入
    async fn change_password(
        &self,
        admin_user_id: &str,
        expected_hash: &str,
        password_hash: &str,
        audit: AdminAuditEvent,
    ) -> AdminStoreResult<bool>;

    async fn create_password_hash_if_absent(
        &self,
        admin_user_id: &str,
        password_hash: &str,
    ) -> AdminStoreResult<bool>;

    async fn load_admin_api_key(&self) -> AdminStoreResult<Option<AdminApiKey>>;
    async fn load_session(&self, session_id: &str) -> AdminStoreResult<Option<AuthSession>>;
    async fn store_session(&self, session_id: &str, session: &AuthSession) -> AdminStoreResult<()>;
    /// 原子替换或撤销仍匹配的会话并返回当前值；过期或退出后不重新创建
    async fn compare_exchange_session(
        &self,
        session_id: &str,
        expected: &AuthSession,
        replacement: Option<&AuthSession>,
    ) -> AdminStoreResult<Option<AuthSession>>;

    async fn delete_session(&self, session_id: &str) -> AdminStoreResult<Option<AuthSession>>;
    async fn client_key_enabled(
        &self,
        id: &gateway_core::policy::ClientApiKeyId,
    ) -> AdminStoreResult<bool>;

    /// 原子消费来源桶与全局桶的一次登录尝试；被拒绝时返回建议重试间隔
    async fn consume_login_attempt(
        &self,
        source_ip: IpAddr,
        source_limit: u32,
        global_limit: u32,
        window: Duration,
    ) -> AdminStoreResult<Option<Duration>>;

    async fn append_audit_event(&self, event: AdminAuditEvent) -> AdminStoreResult<()>;
}

/// Client API Key 资料读取与管理写入
#[async_trait]
pub trait ClientKeyStore: Send + Sync {
    /// 按已验证的 ID 读取资料，不读取完整明文 Key
    async fn get_client_key(
        &self,
        id: &gateway_core::policy::ClientApiKeyId,
    ) -> AdminStoreResult<Option<ClientKeyRecord>>;

    async fn list_client_keys(&self, query: ClientKeyListQuery) -> AdminStoreResult<ClientKeyPage>;
    async fn reveal_client_key(
        &self,
        id: &gateway_core::policy::ClientApiKeyId,
    ) -> AdminStoreResult<Option<ClientKeySecret>>;

    async fn create_client_key(
        &self,
        command: NewClientKey,
        context: &MutationContext,
    ) -> AdminStoreResult<(Revision, ClientKeyRecord)>;
    async fn update_client_key(
        &self,
        command: UpdateClientKey,
        context: &MutationContext,
    ) -> AdminStoreResult<(Revision, ClientKeyRecord)>;
    async fn batch_update_client_keys(
        &self,
        command: BatchUpdateClientKeys,
        merge_profiles: BatchClientKeyProfileMerger,
        context: &MutationContext,
    ) -> AdminStoreResult<Revision>;
    async fn set_client_key_enabled(
        &self,
        command: SetClientKeyEnabled,
        context: &MutationContext,
    ) -> AdminStoreResult<(Revision, ClientKeyRecord)>;
    async fn delete_client_key(
        &self,
        command: DeleteClientKey,
        context: &MutationContext,
    ) -> AdminStoreResult<Revision>;

    /// 局部更新预算上限，保留其他策略和账本；无变化时不产生配置版本或审计
    async fn update_client_key_budget_limits(
        &self,
        command: UpdateClientKeyBudgetLimits,
        context: &MutationContext,
    ) -> AdminStoreResult<Option<Revision>>;

    /// 仅修改运行时账本并原子记录审计，不推进配置版本
    async fn reset_client_key_budget(
        &self,
        command: ResetClientKeyBudget,
        context: &MutationContext,
    ) -> AdminStoreResult<()>;
}

/// 跨 Provider 的账号分组管理事务
#[async_trait]
pub trait AccountGroupStore: Send + Sync {
    async fn list_account_groups(
        &self,
        query: AccountGroupListQuery,
    ) -> AdminStoreResult<AccountGroupPage>;

    async fn list_account_group_options(
        &self,
        query: AccountGroupListQuery,
    ) -> AdminStoreResult<AccountGroupOptionsPage>;

    async fn load_account_group_members(
        &self,
        group_ids: &[gateway_core::routing::AccountGroupId],
    ) -> AdminStoreResult<Vec<AccountGroupMemberFact>>;

    async fn create_account_group(
        &self,
        command: NewAccountGroup,
        context: &MutationContext,
    ) -> AdminStoreResult<AccountGroupMutation>;

    async fn update_account_group(
        &self,
        command: UpdateAccountGroup,
        context: &MutationContext,
    ) -> AdminStoreResult<AccountGroupMutation>;

    async fn set_account_group_enabled(
        &self,
        command: SetAccountGroupEnabled,
        context: &MutationContext,
    ) -> AdminStoreResult<AccountGroupMutation>;

    async fn delete_account_group(
        &self,
        command: DeleteAccountGroup,
        context: &MutationContext,
    ) -> AdminStoreResult<AccountGroupMutation>;
}

/// 后台投影复用 Admin 与 Provider 的费用规则，Store 不重新解释价格
pub trait UsageBillingProjector: Send + Sync {
    fn project(
        &self,
        fact: &UsageCalculatedBillingFact,
    ) -> Result<UsageBillingProjection, crate::model::AdminError>;
}

/// 用量、趋势、诊断与运维错误的只读能力
#[async_trait]
pub trait ObservabilityStore: Send + Sync {
    /// 读取实现声明的总预算，缓存等待沿用同一配置，避免外层提前截断
    fn query_timeout(&self) -> std::time::Duration;
    /// 缓存必须与删除和后台投影提交的版本一致
    async fn analytics_cache_generation(&self) -> AdminStoreResult<u64>;
    /// 返回历史统计区间和指定观测时刻下的实时账号状态
    async fn dashboard_summary(
        &self,
        query: DashboardQuery,
        observed_at: DateTime<Utc>,
    ) -> AdminStoreResult<DashboardObservation>;

    async fn dashboard_trend(
        &self,
        range: TimeRange,
        granularity: Granularity,
    ) -> AdminStoreResult<Vec<RequestMetricPoint>>;

    async fn client_key_statistics(
        &self,
        range: TimeRange,
        id: &gateway_core::policy::ClientApiKeyId,
        query: crate::model::observability::KeyUsageMetric,
    ) -> AdminStoreResult<crate::model::observability::KeyStatisticsOverview>;

    async fn client_key_models(
        &self,
        range: TimeRange,
        id: &gateway_core::policy::ClientApiKeyId,
    ) -> AdminStoreResult<Vec<crate::model::observability::KeyModelRow>>;

    async fn usage_trend(
        &self,
        range: TimeRange,
        filter: UsageFilter,
        granularity: Granularity,
    ) -> AdminStoreResult<Vec<RequestMetricPoint>>;

    /// 同一读取快照中的汇总、趋势和已投影情景费用
    async fn usage_insights_observation(
        &self,
        range: TimeRange,
        filter: UsageFilter,
        granularity: Granularity,
    ) -> AdminStoreResult<UsageInsightsObservation>;

    async fn list_usage_records(&self, query: UsageQuery) -> AdminStoreResult<UsagePage>;
    async fn usage_record_detail(&self, request_id: &str) -> AdminStoreResult<UsageDetail>;
    async fn usage_summary(
        &self,
        range: TimeRange,
        filter: UsageFilter,
    ) -> AdminStoreResult<UsageOverview>;

    async fn usage_diagnostics(
        &self,
        range: TimeRange,
        filter: UsageFilter,
        dimension: DiagnosticDimension,
        limit: u16,
    ) -> AdminStoreResult<DiagnosticsObservation>;

    async fn list_ops_errors(&self, query: OpsErrorQuery) -> AdminStoreResult<OpsErrorPage>;
    /// 按精确目标读取受控错误，不受列表时间窗口与当前页面影响
    async fn diagnostic_errors(
        &self,
        target: &crate::model::diagnostics::DiagnosticTarget,
        limit: u16,
    ) -> AdminStoreResult<Vec<crate::model::observability::OpsError>>;
}

/// Runtime settings 与管理员 API Key 写入
#[async_trait]
pub trait SettingsStore: Send + Sync {
    async fn load_pricing(&self) -> AdminStoreResult<crate::model::pricing::StoredPricing>;
    async fn sync_pricing(
        &self,
        changes: crate::model::pricing::PricingSyncChanges,
        context: &MutationContext,
    ) -> AdminStoreResult<crate::model::Revision>;
    async fn update_pricing(
        &self,
        command: crate::model::pricing::UpdatePricing,
        context: &MutationContext,
    ) -> AdminStoreResult<crate::model::Revision>;

    async fn load_runtime_settings(&self) -> AdminStoreResult<RuntimeSettings>;
    async fn admin_api_key_exists(&self) -> AdminStoreResult<bool>;
    async fn replace_runtime_settings(
        &self,
        command: ReplaceRuntimeSettings,
        context: &MutationContext,
    ) -> AdminStoreResult<RuntimeSettings>;

    async fn replace_admin_api_key(
        &self,
        key: AdminApiKey,
        context: &MutationContext,
    ) -> AdminStoreResult<AdminApiKeyMutation>;

    async fn delete_admin_api_key(
        &self,
        context: &MutationContext,
    ) -> AdminStoreResult<AdminApiKeyMutation>;
}

/// 账号目录、运行态与分组所需的 Store 能力集合
#[derive(Clone)]
pub struct AdminAccountStorePorts {
    accounts: Arc<dyn AccountStore>,
    runtime: Arc<dyn AccountRuntimeStore>,
    groups: Arc<dyn AccountGroupStore>,
    proxies: Arc<dyn super::proxy::ProxyStore>,
}

impl AdminAccountStorePorts {
    #[must_use]
    pub fn new(
        accounts: Arc<dyn AccountStore>,
        runtime: Arc<dyn AccountRuntimeStore>,
        groups: Arc<dyn AccountGroupStore>,
        proxies: Arc<dyn super::proxy::ProxyStore>,
    ) -> Self {
        Self {
            accounts,
            runtime,
            groups,
            proxies,
        }
    }
}

/// 管理用例所需能力的封闭集合
///
/// 字段保持私有，每个 getter 只交出一种明确能力
/// 该类型不提供通用拆包入口
#[derive(Clone)]
pub struct AdminStorePorts {
    affinity: Option<super::affinity::AffinityStorePorts>,
    accounts: AdminAccountStorePorts,
    auth: Arc<dyn AuthStore>,
    client_keys: Arc<dyn ClientKeyStore>,
    queues: Arc<dyn QueueStore>,
    observability: Arc<dyn ObservabilityStore>,
    settings: Arc<dyn SettingsStore>,
    backup: BackupStorePorts,
    usage_data: Arc<dyn super::usage_data::UsageDataStore>,
    alerts: Arc<dyn super::alerts::AlertRepository>,
}

impl AdminStorePorts {
    #[must_use]
    pub fn with_affinity(mut self, affinity: super::affinity::AffinityStorePorts) -> Self {
        self.affinity = Some(affinity);
        self
    }

    #[must_use]
    pub fn affinity(&self) -> Option<super::affinity::AffinityStorePorts> {
        self.affinity.clone()
    }

    #[must_use]
    pub fn usage_data(&self) -> Arc<dyn super::usage_data::UsageDataStore> {
        self.usage_data.clone()
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "组合根需显式注入各领域窄端口，不能用服务定位器隐藏依赖"
    )]
    #[must_use]
    pub fn new(
        accounts: AdminAccountStorePorts,
        auth: Arc<dyn AuthStore>,
        client_keys: Arc<dyn ClientKeyStore>,
        queues: Arc<dyn QueueStore>,
        observability: Arc<dyn ObservabilityStore>,
        settings: Arc<dyn SettingsStore>,
        backup: BackupStorePorts,
        usage_data: Arc<dyn super::usage_data::UsageDataStore>,
        alerts: Arc<dyn super::alerts::AlertRepository>,
    ) -> Self {
        Self {
            affinity: None,
            accounts,
            auth,
            client_keys,
            queues,
            observability,
            settings,
            backup,
            usage_data,
            alerts,
        }
    }

    #[must_use]
    pub fn accounts(&self) -> Arc<dyn AccountStore> {
        self.accounts.accounts.clone()
    }

    #[must_use]
    pub fn account_runtime(&self) -> Arc<dyn AccountRuntimeStore> {
        self.accounts.runtime.clone()
    }

    #[must_use]
    pub fn account_groups(&self) -> Arc<dyn AccountGroupStore> {
        self.accounts.groups.clone()
    }

    #[must_use]
    pub fn proxies(&self) -> Arc<dyn super::proxy::ProxyStore> {
        self.accounts.proxies.clone()
    }

    #[must_use]
    pub fn auth(&self) -> Arc<dyn AuthStore> {
        self.auth.clone()
    }

    #[must_use]
    pub fn client_keys(&self) -> Arc<dyn ClientKeyStore> {
        self.client_keys.clone()
    }

    #[must_use]
    pub fn queues(&self) -> Arc<dyn QueueStore> {
        self.queues.clone()
    }

    #[must_use]
    pub fn observability(&self) -> Arc<dyn ObservabilityStore> {
        self.observability.clone()
    }

    #[must_use]
    pub fn settings(&self) -> Arc<dyn SettingsStore> {
        self.settings.clone()
    }

    #[must_use]
    pub fn alerts(&self) -> Arc<dyn super::alerts::AlertRepository> {
        self.alerts.clone()
    }

    #[must_use]
    pub fn backup(&self) -> BackupStorePorts {
        self.backup.clone()
    }
}
