//! 终态配置表的一致性 `RuntimeSnapshot` 输入读取

use std::collections::BTreeMap;

use async_trait::async_trait;
use gateway_core::account::{AccountModelAccess, FastMode, ProviderAccountId};
use gateway_core::routing::{
    AccountGroupId, ConfigRevision,
    snapshot::{
        SnapshotAccountGroupFacts, SnapshotAccountGroupMemberFacts, SnapshotClientPolicyFacts,
        SnapshotFacts, SnapshotProviderAccountFacts, SnapshotStoreError, SnapshotStorePort,
    },
};
use gateway_core::settings::SettingsValues;
use sqlx::{PgPool, Postgres, Transaction};

use crate::{Revision, StoreError, StoreResult, postgres_unavailable};

use super::ClientApiKeySnapshot;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeSnapshotData {
    pub config_revision: Revision,
    pub observed_current_revision: Revision,
    pub settings: SettingsValues,
    pub client_api_keys: Vec<ClientApiKeySnapshot>,
    pub account_groups: Vec<SnapshotAccountGroupData>,
    pub provider_accounts: Vec<SnapshotProviderAccountData>,
    pub group_memberships: Vec<SnapshotGroupMembershipData>,
    pub newapi_permanent: BTreeMap<gateway_core::policy::NewApiTokenIdentity, ProviderAccountId>,
    pub newapi_default: gateway_core::policy::NewApiTokenAffinityConfig,
    pub newapi_overrides: BTreeMap<
        gateway_core::policy::NewApiTokenIdentity,
        gateway_core::policy::NewApiTokenAffinityConfig,
    >,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotAccountGroupData {
    pub allow_image_generation: bool,
    pub allow_subagents: bool,
    pub model_access: AccountModelAccess,
    pub id: AccountGroupId,
    pub name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotProviderAccountData {
    pub fast_mode: FastMode,
    pub id: String,
    pub provider_kind: String,
    pub authentication_kind: String,
    pub model_access: gateway_core::account::AccountModelAccess,
    pub model_mappings: gateway_core::account::AccountModelMappings,
    pub scheduling_role: gateway_core::account::AccountSchedulingRole,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotGroupMembershipData {
    pub group_id: AccountGroupId,
    pub account_id: String,
}

#[async_trait]
pub trait RuntimeSnapshotRepository: Send + Sync {
    async fn load_runtime_snapshot(&self) -> StoreResult<RuntimeSnapshotData>;
    async fn current_config_revision(&self) -> StoreResult<Revision>;
}

#[derive(Clone)]
pub struct PgRuntimeSnapshotRepository {
    pool: PgPool,
}

impl PgRuntimeSnapshotRepository {
    #[must_use]
    pub const fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl RuntimeSnapshotRepository for PgRuntimeSnapshotRepository {
    async fn load_runtime_snapshot(&self) -> StoreResult<RuntimeSnapshotData> {
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(|source| postgres_unavailable("begin runtime snapshot", source))?;
        sqlx::query("set transaction isolation level repeatable read read only")
            .execute(&mut *transaction)
            .await
            .map_err(|source| {
                postgres_unavailable("configure runtime snapshot transaction", source)
            })?;

        let (config_revision, settings) = load_settings(&mut transaction).await?;
        let client_api_keys = load_client_keys(&mut transaction).await?;
        let account_groups = load_account_groups(&mut transaction).await?;
        let provider_accounts = load_provider_accounts(&mut transaction).await?;
        let group_memberships = load_group_memberships(&mut transaction).await?;
        let (newapi_default, newapi_overrides) =
            load_newapi_affinity_snapshot(&mut transaction).await?;
        let newapi_permanent = load_newapi_permanent_accounts(&mut transaction).await?;
        transaction
            .commit()
            .await
            .map_err(|source| postgres_unavailable("commit runtime snapshot", source))?;

        let observed_current_revision =
            RuntimeSnapshotRepository::current_config_revision(self).await?;
        Ok(RuntimeSnapshotData {
            config_revision,
            observed_current_revision,
            settings,
            client_api_keys,
            account_groups,
            provider_accounts,
            group_memberships,
            newapi_default,
            newapi_overrides,
            newapi_permanent,
        })
    }

    async fn current_config_revision(&self) -> StoreResult<Revision> {
        let revision = sqlx::query_scalar::<_, i64>(
            "select config_revision from runtime_settings where id = 1",
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(|source| postgres_unavailable("read current config revision", source))?
        .ok_or_else(|| StoreError::NotFound {
            source: None,
            entity: "runtime settings",
            id: "1".to_owned(),
        })?;
        revision_from_i64(revision)
    }
}

async fn load_newapi_permanent_accounts(
    transaction: &mut Transaction<'_, Postgres>,
) -> StoreResult<BTreeMap<gateway_core::policy::NewApiTokenIdentity, ProviderAccountId>> {
    // 停用或删除账号不撤销绑定，实时资格由请求当前的授权范围和选号器判断
    let rows = sqlx::query_as::<_, (String, String, String, String)>(
        "select source_id, user_id, token_id, account_id from newapi_token_account_bindings",
    )
    .fetch_all(&mut **transaction)
    .await
    .map_err(|e| postgres_unavailable("load New API permanent bindings", e))?;
    let mut accounts = BTreeMap::new();
    for (source_id, user_id, token_id, account_id) in rows {
        let identity = gateway_core::policy::NewApiTokenIdentity {
            source_id,
            user_id,
            token_id,
        };
        if !identity.is_valid() {
            return Err(invalid("invalid New API identity"));
        }
        accounts.insert(
            identity,
            ProviderAccountId::new(account_id).map_err(|_| invalid("invalid permanent account"))?,
        );
    }
    Ok(accounts)
}

async fn load_newapi_affinity_snapshot(
    transaction: &mut Transaction<'_, Postgres>,
) -> StoreResult<(
    gateway_core::policy::NewApiTokenAffinityConfig,
    BTreeMap<
        gateway_core::policy::NewApiTokenIdentity,
        gateway_core::policy::NewApiTokenAffinityConfig,
    >,
)> {
    use gateway_core::policy::{NewApiTokenAffinityConfig, NewApiTokenIdentity};
    let default: (bool, i64, Option<String>, Option<String>, bool) = sqlx::query_as("select enabled, request_limit, initial_account, target_account, allow_failure_fallback from newapi_token_affinity_default where singleton")
        .fetch_one(&mut **transaction).await.map_err(|e| postgres_unavailable("load New API default", e))?;
    let convert = |(
        enabled,
        request_limit,
        initial_account,
        target_account,
        allow_failure_fallback,
    ): (bool, i64, Option<String>, Option<String>, bool)| {
        let config = NewApiTokenAffinityConfig {
            enabled,
            request_limit: u32::try_from(request_limit)
                .map_err(|_| invalid("invalid New API request limit"))?,
            initial_account,
            target_account,
            allow_failure_fallback,
        };
        if !config.is_valid() {
            return Err(invalid("invalid New API affinity config"));
        }
        Ok(config)
    };
    let default = convert(default)?;
    let rows = sqlx::query_as("select source_id, user_id, token_id, enabled, request_limit, initial_account, target_account, allow_failure_fallback from newapi_token_affinity_overrides")
        .fetch_all(&mut **transaction).await.map_err(|e| postgres_unavailable("load New API overrides", e))?;
    let mut overrides = BTreeMap::new();
    for (
        source_id,
        user_id,
        token_id,
        enabled,
        request_limit,
        initial_account,
        target_account,
        allow_failure_fallback,
    ) in rows
    {
        let identity = NewApiTokenIdentity {
            source_id,
            user_id,
            token_id,
        };
        if !identity.is_valid() {
            return Err(invalid("invalid New API identity"));
        }
        overrides.insert(
            identity,
            convert((
                enabled,
                request_limit,
                initial_account,
                target_account,
                allow_failure_fallback,
            ))?,
        );
    }
    Ok((default, overrides))
}

impl SnapshotStorePort for PgRuntimeSnapshotRepository {
    fn load_snapshot_facts(
        &self,
    ) -> futures::future::BoxFuture<'_, Result<SnapshotFacts, SnapshotStoreError>> {
        Box::pin(async move {
            let data = self
                .load_runtime_snapshot()
                .await
                .map_err(|_| SnapshotStoreError::unavailable())?;
            let config_revision = core_revision(data.config_revision)?;
            let observed_current_revision = core_revision(data.observed_current_revision)?;
            let settings = data.settings;
            let client_policies = data
                .client_api_keys
                .into_iter()
                .map(|key| {
                    SnapshotClientPolicyFacts::new(
                        key.id,
                        key.plaintext_key,
                        key.group_ids,
                        key.limits,
                    )
                    .with_portable_history(key.portable_history)
                    .with_name_snapshot(key.name_snapshot)
                    .with_request_profiles(key.request_profiles)
                    .with_identity_policy(key.identity_policy)
                })
                .collect();
            let account_groups = data
                .account_groups
                .into_iter()
                .map(|group| {
                    SnapshotAccountGroupFacts::new(group.id, group.name, group.enabled)
                        .with_image_generation(group.allow_image_generation)
                        .with_subagents(group.allow_subagents)
                        .with_model_access(group.model_access)
                })
                .collect();
            let provider_accounts = data
                .provider_accounts
                .into_iter()
                .map(|account| {
                    ProviderAccountId::new(account.id)
                        .map(|id| {
                            let direct_account = account.authentication_kind == "oauth";
                            SnapshotProviderAccountFacts::new(id, account.provider_kind)
                                .with_direct_account(direct_account)
                                .with_scheduling_role(account.scheduling_role)
                                .with_model_access(account.model_access)
                                .with_fast_mode(account.fast_mode)
                                .with_model_mappings(account.model_mappings)
                        })
                        .map_err(|_| SnapshotStoreError::unavailable())
                })
                .collect::<Result<Vec<_>, _>>()?;
            let group_memberships = data
                .group_memberships
                .into_iter()
                .map(|membership| {
                    ProviderAccountId::new(membership.account_id)
                        .map(|account_id| {
                            SnapshotAccountGroupMemberFacts::new(membership.group_id, account_id)
                        })
                        .map_err(|_| SnapshotStoreError::unavailable())
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(SnapshotFacts::new(
                config_revision,
                observed_current_revision,
                settings,
                client_policies,
                account_groups,
                provider_accounts,
                group_memberships,
            )
            .with_newapi_token_affinity(data.newapi_default, data.newapi_overrides)
            .with_newapi_permanent_accounts(data.newapi_permanent))
        })
    }

    fn current_config_revision(
        &self,
    ) -> futures::future::BoxFuture<'_, Result<ConfigRevision, SnapshotStoreError>> {
        Box::pin(async move {
            RuntimeSnapshotRepository::current_config_revision(self)
                .await
                .map_err(|_| SnapshotStoreError::unavailable())
                .and_then(core_revision)
        })
    }
}

fn core_revision(revision: Revision) -> Result<ConfigRevision, SnapshotStoreError> {
    ConfigRevision::new(revision.get()).map_err(|_| SnapshotStoreError::unavailable())
}

#[derive(sqlx::FromRow)]
struct SnapshotSettingsRow {
    pricing_synced_json: sqlx::types::Json<gateway_core::metering::PricingOverrides>,
    pricing_overrides_json: sqlx::types::Json<gateway_core::metering::PricingOverrides>,
    config_revision: i64,
    account_error_protection_revision: i64,
    account_error_protection_json: sqlx::types::Json<gateway_core::account::AccountErrorProtection>,
    max_concurrent_per_account: i64,
    smart_scheduling_json: sqlx::types::Json<gateway_core::account::SmartSchedulingConfig>,
    quota_reset_window_weights_json: sqlx::types::Json<gateway_core::account::ResetWindowWeights>,
    rotation_strategy: String,
    model_mappings_json: sqlx::types::Json<BTreeMap<String, String>>,
    min_codex_desktop_version: Option<String>,
    min_codex_cli_version: Option<String>,
    max_waiting_per_key: i64,
    max_waiting_per_account: i64,
    concurrency_wait_timeout_seconds: i64,
    max_retry_after_seconds: i64,
    overload_wait_action: String,
    overload_retry_delays_seconds: Vec<i64>,
    openai_guardian_reserved_concurrency: i64,
    openai_oauth_guardian_review_model: bool,
    openai_request_country_json: sqlx::types::Json<gateway_core::account::OpenAiRequestCountry>,
    openai_request_settings_json:
        Option<sqlx::types::Json<gateway_core::settings::OpenAiRequestSettings>>,
    openai_websocket_pool_json:
        Option<sqlx::types::Json<gateway_core::settings::OpenAiWebSocketPoolSettings>>,
    openai_account_affinity: String,
    max_account_rotations: i64,
    recovery_attempts: i64,
    prompt_rewrite_rules_json:
        sqlx::types::Json<Vec<gateway_core::settings::prompt_rewrite::PromptRewriteRule>>,
    recovery_rotation_attempts: i64,
    api_key_session_reset_recovery: bool,
    openai_session_affinity_ttl_hours: i64,
    request_location_json: sqlx::types::Json<gateway_core::account::RequestLocation>,
    codex_privacy_policy_json:
        sqlx::types::Json<gateway_core::settings::privacy::CodexPrivacyPolicy>,
    request_location_enabled: bool,
    responses_max_decompressed_body_bytes: i64,
    provider_request_profiles_json:
        sqlx::types::Json<BTreeMap<String, serde_json::Map<String, serde_json::Value>>>,
}

async fn load_settings(
    transaction: &mut Transaction<'_, Postgres>,
) -> StoreResult<(Revision, SettingsValues)> {
    let row = sqlx::query_as::<_, SnapshotSettingsRow>(
        "select config_revision, account_error_protection_revision, account_error_protection_json, max_concurrent_per_account, rotation_strategy, smart_scheduling_json, quota_reset_window_weights_json, model_mappings_json, min_codex_desktop_version, min_codex_cli_version, max_waiting_per_key, max_waiting_per_account, concurrency_wait_timeout_seconds, max_retry_after_seconds, overload_wait_action, overload_retry_delays_seconds, openai_guardian_reserved_concurrency, openai_oauth_guardian_review_model, openai_request_country_json, openai_request_settings_json, openai_websocket_pool_json, openai_account_affinity, max_account_rotations, recovery_attempts, recovery_rotation_attempts, api_key_session_reset_recovery, prompt_rewrite_rules_json, openai_session_affinity_ttl_hours, request_location_json, request_location_enabled, codex_privacy_policy_json, responses_max_decompressed_body_bytes, provider_request_profiles_json, pricing_overrides_json, pricing_synced_json from runtime_settings where id = 1",
    )
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|source| postgres_unavailable("load snapshot settings", source))?
    .ok_or_else(|| StoreError::NotFound {
        source: None,
        entity: "runtime settings",
        id: "1".to_owned(),
    })?;
    Ok((
        revision_from_i64(row.config_revision)?,
        SettingsValues::new(
            to_u32(row.max_concurrent_per_account)?,
            row.rotation_strategy,
            row.model_mappings_json.0,
            row.min_codex_desktop_version,
            row.min_codex_cli_version,
        )
        .with_responses_max_decompressed_body_bytes(to_u64(
            row.responses_max_decompressed_body_bytes,
        )?)
        .with_openai_guardian_reserved_concurrency(to_u32(
            row.openai_guardian_reserved_concurrency,
        )?)
        .with_openai_oauth_guardian_review_model(row.openai_oauth_guardian_review_model)
        .with_openai_request_country(row.openai_request_country_json.0)
        .with_openai_transport_settings(
            row.openai_request_settings_json
                .map_or_else(Default::default, |value| value.0),
            row.openai_websocket_pool_json
                .map_or_else(Default::default, |value| value.0),
        )
        .with_openai_account_affinity(
            gateway_core::account::AccountAffinity::parse(&row.openai_account_affinity)
                .ok_or_else(|| invalid("invalid account affinity"))?,
        )
        .with_max_account_rotations(to_u32(row.max_account_rotations)?)
        .with_prompt_rewrite_rules(row.prompt_rewrite_rules_json.0)
        .with_recovery_attempts(to_u32(row.recovery_attempts)?)
        .with_recovery_rotation_attempts(to_u32(row.recovery_rotation_attempts)?)
        .with_api_key_session_reset_recovery(row.api_key_session_reset_recovery)
        .with_max_retry_after_seconds(to_u32(row.max_retry_after_seconds)?)
        .with_overload_retry(
            gateway_core::settings::OverloadWaitAction::parse(&row.overload_wait_action)
                .ok_or_else(|| invalid("invalid overload wait action"))?,
            row.overload_retry_delays_seconds
                .into_iter()
                .map(to_u32)
                .collect::<StoreResult<_>>()?,
        )
        .with_openai_session_affinity_ttl_hours(to_u32(row.openai_session_affinity_ttl_hours)?)
        .with_smart_scheduling(row.smart_scheduling_json.0)
        .with_quota_reset_window_weights(row.quota_reset_window_weights_json.0)
        .with_request_profiles(decode_request_profiles(
            row.provider_request_profiles_json.0,
        )?)
        .with_pricing({
            super::pricing::validate_pricing(&row.pricing_synced_json.0)?;
            super::pricing::validate_pricing(&row.pricing_overrides_json.0)?;
            gateway_core::metering::merge_pricing(
                row.pricing_synced_json.0,
                &row.pricing_overrides_json.0,
            )
        })
        .with_request_location(row.request_location_json.0, row.request_location_enabled)
        .with_codex_privacy_policy(row.codex_privacy_policy_json.0)
        .with_account_error_protection(row.account_error_protection_json.0)
        .with_account_error_protection_revision(to_u64(row.account_error_protection_revision)?)
        .with_concurrency_queues(
            to_u32(row.max_waiting_per_key)?,
            to_u32(row.max_waiting_per_account)?,
            to_u32(row.concurrency_wait_timeout_seconds)?,
        ),
    ))
}

async fn load_client_keys(
    transaction: &mut Transaction<'_, Postgres>,
) -> StoreResult<Vec<ClientApiKeySnapshot>> {
    let rows = sqlx::query_as::<
        _,
        (
            String,
            String,
            Vec<String>,
            i64,
            i64,
            sqlx::types::Json<BTreeMap<String, serde_json::Map<String, serde_json::Value>>>,
            String,
            bool,
            sqlx::types::Json<gateway_core::policy::CallerIdentityPolicy>,
        ),
    >(
        "select k.id, k.key,
                coalesce(array_agg(kg.account_group_id order by kg.account_group_id)
                  filter (where kg.account_group_id is not null), '{}') as group_ids,
                k.max_concurrency, k.requests_per_minute, k.provider_request_profiles_json, k.name, k.portable_history, k.identity_policy_json
         from client_api_keys k
         left join client_api_key_groups kg on kg.client_api_key_id = k.id
         where k.enabled and (k.identity_source_id is null or exists(select 1 from caller_identity_sources s where s.id=k.identity_source_id and s.enabled))
         group by k.id
         order by k.id",
    )
    .fetch_all(&mut **transaction)
    .await
    .map_err(|source| postgres_unavailable("load snapshot client policies", source))?;
    rows.into_iter()
        .map(|row| {
            let mut key = ClientApiKeySnapshot::from_persisted(row.0, row.1, row.2, row.3, row.4)?;
            key.portable_history = row.7;
            key.request_profiles = decode_request_profiles(row.5.0)?;
            key.name_snapshot = Some(row.6);
            key.identity_policy = row.8.0;
            Ok(key)
        })
        .collect()
}

async fn load_account_groups(
    transaction: &mut Transaction<'_, Postgres>,
) -> StoreResult<Vec<SnapshotAccountGroupData>> {
    let rows = sqlx::query_as::<
        _,
        (
            String,
            String,
            bool,
            bool,
            bool,
            sqlx::types::Json<AccountModelAccess>,
        ),
    >(
        "select id, name, enabled, allow_image_generation, allow_subagents, model_access_json from account_groups order by id",
    )
    .fetch_all(&mut **transaction)
    .await
    .map_err(|source| postgres_unavailable("load snapshot account groups", source))?;
    rows.into_iter()
        .map(
            |(id, name, enabled, allow_image_generation, allow_subagents, model_access)| {
                Ok(SnapshotAccountGroupData {
                    allow_image_generation,
                    allow_subagents,
                    model_access: model_access.0,
                    id: AccountGroupId::new(id).map_err(|source| {
                        invalid("invalid account group id").with_source(source)
                    })?,
                    name,
                    enabled,
                })
            },
        )
        .collect()
}

async fn load_provider_accounts(
    transaction: &mut Transaction<'_, Postgres>,
) -> StoreResult<Vec<SnapshotProviderAccountData>> {
    let rows = sqlx::query_as::<
        _,
        (
            String,
            String,
            String,
            sqlx::types::Json<gateway_core::account::AccountModelAccess>,
            sqlx::types::Json<gateway_core::account::AccountModelMappings>,
            String,
            String,
        ),
    >(
        "select id, provider_kind, authentication_kind, model_access_json, model_mappings_json, scheduling_role, fast_mode from provider_accounts order by id",
    )
    .fetch_all(&mut **transaction)
    .await
    .map_err(|source| postgres_unavailable("load snapshot provider accounts", source))?;
    rows.into_iter()
        .map(
            |(
                id,
                provider_kind,
                authentication_kind,
                model_access,
                model_mappings,
                role,
                fast_mode,
            )| {
                let scheduling_role = gateway_core::account::AccountSchedulingRole::parse(&role)
                    .ok_or_else(|| invalid("invalid scheduling_role"))?;
                Ok(SnapshotProviderAccountData {
                    id,
                    provider_kind,
                    authentication_kind,
                    model_access: model_access.0,
                    fast_mode: FastMode::parse(&fast_mode)
                        .ok_or_else(|| invalid("invalid fast_mode"))?,
                    model_mappings: model_mappings.0,
                    scheduling_role,
                })
            },
        )
        .collect()
}

async fn load_group_memberships(
    transaction: &mut Transaction<'_, Postgres>,
) -> StoreResult<Vec<SnapshotGroupMembershipData>> {
    let rows = sqlx::query_as::<_, (String, String)>(
        "select account_group_id, provider_account_id
         from account_group_accounts order by account_group_id, provider_account_id",
    )
    .fetch_all(&mut **transaction)
    .await
    .map_err(|source| postgres_unavailable("load snapshot group memberships", source))?;
    rows.into_iter()
        .map(|(group_id, account_id)| {
            Ok(SnapshotGroupMembershipData {
                group_id: AccountGroupId::new(group_id)
                    .map_err(|source| invalid("invalid membership group id").with_source(source))?,
                account_id,
            })
        })
        .collect()
}

fn revision_from_i64(value: i64) -> StoreResult<Revision> {
    Revision::new(to_u64(value)?)
}

fn to_u64(value: i64) -> StoreResult<u64> {
    u64::try_from(value)
        .map_err(|source| invalid("numeric snapshot field is negative").with_source(source))
}

fn to_u32(value: i64) -> StoreResult<u32> {
    u32::try_from(value)
        .map_err(|source| invalid("numeric snapshot field is outside u32").with_source(source))
}

fn invalid(message: &str) -> StoreError {
    StoreError::InvalidData {
        source: None,
        entity: "runtime snapshot",
        message: message.to_owned(),
    }
}

fn decode_request_profiles(
    profiles: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
) -> StoreResult<
    BTreeMap<gateway_core::routing::ProviderKind, gateway_core::account::OpaqueProviderData>,
> {
    profiles
        .into_iter()
        .map(|(kind, document)| {
            Ok((
                gateway_core::routing::ProviderKind::new(kind).map_err(|source| {
                    invalid("invalid request profile provider").with_source(source)
                })?,
                gateway_core::account::OpaqueProviderData::new(document),
            ))
        })
        .collect()
}
