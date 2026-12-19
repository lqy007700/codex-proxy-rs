//! 请求可覆盖的运行设置值，以及共享配置的不可变构造接口

use std::{collections::BTreeMap, sync::Arc};

use crate::identity::ProviderKind;

/// Provider 明确支持的过载等待超限处理方式
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverloadWaitAction {
    ReturnError,
    SwitchAccount,
    RetrySameAccount,
}

impl OverloadWaitAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReturnError => "return_error",
            Self::SwitchAccount => "switch_account",
            Self::RetrySameAccount => "retry_same_account",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "return_error" => Some(Self::ReturnError),
            "switch_account" => Some(Self::SwitchAccount),
            "retry_same_account" => Some(Self::RetrySameAccount),
            _ => None,
        }
    }
}

/// 请求可覆盖的运行设置事实；编译产物不能反向改写本值
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsValues {
    #[serde(default)]
    pub(crate) prompt_rewrite_rules: Arc<[super::prompt_rewrite::PromptRewriteRule]>,
    #[serde(default)]
    pub(crate) account_error_protection: crate::account::AccountErrorProtection,
    #[serde(skip, default = "initial_protection_revision")]
    pub(crate) account_error_protection_revision: u64,
    pub(crate) pricing: Arc<crate::metering::PricingOverrides>,
    pub(crate) request_profiles: Arc<BTreeMap<ProviderKind, crate::account::OpaqueProviderData>>,
    #[serde(default = "default_openai_oauth_guardian_review_model")]
    pub(crate) openai_oauth_guardian_review_model: bool,
    #[serde(default)]
    pub(crate) openai_request_country: crate::account::OpenAiRequestCountry,
    #[serde(default)]
    pub(crate) openai_request_settings: crate::settings::OpenAiRequestSettings,
    #[serde(default)]
    pub(crate) openai_websocket_pool: crate::settings::OpenAiWebSocketPoolSettings,
    pub(crate) codex_privacy_policy: super::privacy::CodexPrivacyPolicy,
    pub(crate) request_location_enabled: bool,
    pub(crate) request_location: crate::account::RequestLocation,
    pub(crate) max_concurrent_per_account: u32,
    pub(crate) max_waiting_per_key: u32,
    pub(crate) max_waiting_per_account: u32,
    pub(crate) concurrency_wait_timeout_seconds: u32,
    pub(crate) max_retry_after_seconds: u32,
    pub(crate) overload_wait_action: OverloadWaitAction,
    pub(crate) overload_retry_delays_seconds: Arc<[u32]>,
    pub(crate) openai_guardian_reserved_concurrency: u32,
    pub(crate) openai_account_affinity: crate::account::AccountAffinity,
    pub(crate) max_account_rotations: u32,
    #[serde(default = "crate::account::default_recovery_attempts")]
    pub(crate) recovery_attempts: u32,
    #[serde(default = "crate::account::default_recovery_rotation_attempts")]
    pub(crate) recovery_rotation_attempts: u32,
    #[serde(default)]
    pub(crate) api_key_session_reset_recovery: bool,
    pub(crate) openai_session_affinity_ttl_hours: u32,
    pub(crate) responses_max_decompressed_body_bytes: u64,
    pub(crate) smart_scheduling: crate::account::SmartSchedulingConfig,
    #[serde(default)]
    pub(crate) quota_reset_window_weights: crate::account::ResetWindowWeights,
    pub(crate) rotation_strategy: String,
    pub(crate) model_mappings: Arc<BTreeMap<String, String>>,
    pub(crate) min_codex_desktop_version: Option<String>,
    pub(crate) min_codex_cli_version: Option<String>,
}

fn initial_protection_revision() -> u64 {
    1
}

const fn default_openai_oauth_guardian_review_model() -> bool {
    true
}

impl SettingsValues {
    #[must_use]
    pub fn with_openai_transport_settings(
        mut self,
        request: crate::settings::OpenAiRequestSettings,
        pool: crate::settings::OpenAiWebSocketPoolSettings,
    ) -> Self {
        self.openai_request_settings = request;
        self.openai_websocket_pool = pool;
        self
    }

    #[must_use]
    pub fn with_prompt_rewrite_rules(
        mut self,
        rules: Vec<super::prompt_rewrite::PromptRewriteRule>,
    ) -> Self {
        self.prompt_rewrite_rules = rules.into();
        self
    }

    #[must_use]
    pub const fn with_openai_oauth_guardian_review_model(mut self, enabled: bool) -> Self {
        self.openai_oauth_guardian_review_model = enabled;
        self
    }

    #[must_use]
    pub const fn openai_oauth_guardian_review_model(&self) -> bool {
        self.openai_oauth_guardian_review_model
    }

    #[must_use]
    pub fn with_openai_request_country(
        mut self,
        country: crate::account::OpenAiRequestCountry,
    ) -> Self {
        self.openai_request_country = country;
        self
    }

    #[must_use]
    pub const fn openai_request_country(&self) -> &crate::account::OpenAiRequestCountry {
        &self.openai_request_country
    }
    #[must_use]
    pub const fn with_account_error_protection_revision(mut self, revision: u64) -> Self {
        self.account_error_protection_revision = revision;
        self
    }

    #[must_use]
    pub const fn account_error_protection_revision(&self) -> u64 {
        self.account_error_protection_revision
    }

    #[must_use]
    pub fn with_account_error_protection(
        mut self,
        policy: crate::account::AccountErrorProtection,
    ) -> Self {
        self.account_error_protection = policy;
        self
    }

    #[must_use]
    pub const fn account_error_protection(&self) -> &crate::account::AccountErrorProtection {
        &self.account_error_protection
    }

    #[must_use]
    pub fn with_codex_privacy_policy(mut self, policy: super::privacy::CodexPrivacyPolicy) -> Self {
        self.codex_privacy_policy = policy;
        self
    }

    #[must_use]
    pub const fn with_openai_session_affinity_ttl_hours(mut self, hours: u32) -> Self {
        self.openai_session_affinity_ttl_hours = hours;
        self
    }

    #[must_use]
    pub const fn with_openai_account_affinity(
        mut self,
        affinity: crate::account::AccountAffinity,
    ) -> Self {
        self.openai_account_affinity = affinity;
        self
    }

    #[must_use]
    pub fn with_overload_retry(
        mut self,
        action: OverloadWaitAction,
        delays_seconds: Vec<u32>,
    ) -> Self {
        self.overload_wait_action = action;
        self.overload_retry_delays_seconds = delays_seconds.into();
        self
    }

    /// 网关接受的单次服务器建议等待上限
    #[must_use]
    pub const fn with_max_retry_after_seconds(mut self, seconds: u32) -> Self {
        self.max_retry_after_seconds = seconds;
        self
    }

    #[must_use]
    pub const fn with_max_account_rotations(mut self, rotations: u32) -> Self {
        self.max_account_rotations = rotations;
        self
    }

    #[must_use]
    pub const fn with_recovery_attempts(mut self, attempts: u32) -> Self {
        self.recovery_attempts = attempts;
        self
    }

    #[must_use]
    pub const fn with_recovery_rotation_attempts(mut self, attempts: u32) -> Self {
        self.recovery_rotation_attempts = attempts;
        self
    }

    #[must_use]
    pub const fn with_api_key_session_reset_recovery(mut self, enabled: bool) -> Self {
        self.api_key_session_reset_recovery = enabled;
        self
    }

    #[must_use]
    pub const fn api_key_session_reset_recovery(&self) -> bool {
        self.api_key_session_reset_recovery
    }

    #[must_use]
    pub const fn with_openai_guardian_reserved_concurrency(mut self, reserved: u32) -> Self {
        self.openai_guardian_reserved_concurrency = reserved;
        self
    }

    #[must_use]
    pub fn request_profiles(&self) -> &BTreeMap<ProviderKind, crate::account::OpaqueProviderData> {
        &self.request_profiles
    }

    #[must_use]
    pub const fn with_quota_reset_window_weights(
        mut self,
        weights: crate::account::ResetWindowWeights,
    ) -> Self {
        self.quota_reset_window_weights = weights;
        self
    }

    #[must_use]
    pub const fn with_smart_scheduling(
        mut self,
        config: crate::account::SmartSchedulingConfig,
    ) -> Self {
        self.smart_scheduling = config;
        self
    }

    #[must_use]
    pub fn with_pricing(
        mut self,
        pricing: impl Into<Arc<crate::metering::PricingOverrides>>,
    ) -> Self {
        self.pricing = pricing.into();
        self
    }

    #[must_use]
    pub fn with_request_profiles(
        mut self,
        profiles: BTreeMap<ProviderKind, crate::account::OpaqueProviderData>,
    ) -> Self {
        self.request_profiles = Arc::new(profiles);
        self
    }

    #[must_use]
    pub const fn with_responses_max_decompressed_body_bytes(mut self, bytes: u64) -> Self {
        self.responses_max_decompressed_body_bytes = bytes;
        self
    }

    #[must_use]
    pub fn with_request_location(
        mut self,
        location: crate::account::RequestLocation,
        enabled: bool,
    ) -> Self {
        self.request_location_enabled = enabled;
        self.request_location = location;
        self
    }

    #[must_use]
    pub const fn with_concurrency_queues(
        mut self,
        max_waiting_per_key: u32,
        max_waiting_per_account: u32,
        timeout_seconds: u32,
    ) -> Self {
        self.max_waiting_per_key = max_waiting_per_key;
        self.max_waiting_per_account = max_waiting_per_account;
        self.concurrency_wait_timeout_seconds = timeout_seconds;
        self
    }

    #[must_use]
    pub fn new(
        max_concurrent_per_account: u32,
        rotation_strategy: impl Into<String>,
        model_mappings: BTreeMap<String, String>,
        min_codex_desktop_version: Option<String>,
        min_codex_cli_version: Option<String>,
    ) -> Self {
        Self {
            prompt_rewrite_rules: Default::default(),
            account_error_protection: Default::default(),
            account_error_protection_revision: 1,
            request_profiles: Arc::default(),
            pricing: Arc::default(),
            openai_oauth_guardian_review_model: true,
            openai_request_country: crate::account::OpenAiRequestCountry::default(),
            openai_request_settings: Default::default(),
            openai_websocket_pool: Default::default(),
            codex_privacy_policy: Default::default(),
            request_location_enabled: false,
            request_location: crate::account::RequestLocation::default(),
            max_concurrent_per_account,
            max_waiting_per_key: 0,
            max_waiting_per_account: 0,
            concurrency_wait_timeout_seconds: 30,
            max_retry_after_seconds: 240,
            overload_wait_action: OverloadWaitAction::SwitchAccount,
            overload_retry_delays_seconds: Arc::from([30, 60, 120]),
            openai_guardian_reserved_concurrency: 0,
            openai_account_affinity: crate::account::AccountAffinity::default(),
            max_account_rotations: 3,
            recovery_attempts: crate::account::default_recovery_attempts(),
            recovery_rotation_attempts: crate::account::default_recovery_rotation_attempts(),
            api_key_session_reset_recovery: false,
            openai_session_affinity_ttl_hours: 24,
            responses_max_decompressed_body_bytes: 64 * 1024 * 1024,
            smart_scheduling: crate::account::SmartSchedulingConfig::default(),
            quota_reset_window_weights: crate::account::ResetWindowWeights::default(),
            rotation_strategy: rotation_strategy.into(),
            model_mappings: Arc::new(model_mappings),
            min_codex_desktop_version,
            min_codex_cli_version,
        }
    }

    #[must_use]
    pub fn with_model_mappings(mut self, mappings: BTreeMap<String, String>) -> Self {
        self.model_mappings = Arc::new(mappings);
        self
    }

    #[must_use]
    pub fn with_min_codex_client_versions(
        mut self,
        versions: crate::policy::CodexClientMinVersions,
    ) -> Self {
        self.min_codex_desktop_version = versions.desktop().map(ToString::to_string);
        self.min_codex_cli_version = versions.cli().map(ToString::to_string);
        self
    }
}

/// 请求排队与账号选择的数值约束；返回不合法的设置字段
pub fn validate_request_limits(
    max_waiting_per_key: u32,
    max_waiting_per_account: u32,
    timeout_seconds: u32,
    max_account_rotations: u32,
    recovery_attempts: u32,
    recovery_rotation_attempts: u32,
    affinity_ttl_hours: u32,
) -> Result<(), &'static str> {
    for (valid, field) in [
        (max_waiting_per_key <= 1_000, "max_waiting_per_key"),
        (max_waiting_per_account <= 1_000, "max_waiting_per_account"),
        (
            (1..=120).contains(&timeout_seconds),
            "concurrency_wait_timeout_seconds",
        ),
        (
            max_account_rotations <= crate::account::MAX_ACCOUNT_ROTATIONS,
            "max_account_rotations",
        ),
        (
            (1..=crate::account::MAX_RECOVERY_ATTEMPTS).contains(&recovery_attempts),
            "recovery_attempts",
        ),
        (
            recovery_rotation_attempts <= crate::account::MAX_RECOVERY_ATTEMPTS
                && recovery_attempts.saturating_add(recovery_rotation_attempts)
                    <= crate::account::MAX_RECOVERY_ATTEMPTS,
            "recovery_rotation_attempts",
        ),
        (
            (1..=crate::account::MAX_SESSION_AFFINITY_TTL_HOURS).contains(&affinity_ttl_hours),
            "openai_session_affinity_ttl_hours",
        ),
    ] {
        if !valid {
            return Err(field);
        }
    }
    Ok(())
}

/// 解压上限必须能作为非零缓冲区长度使用
pub fn response_body_limit(bytes: u64) -> Result<std::num::NonZeroUsize, &'static str> {
    isize::try_from(bytes)
        .ok()
        .and_then(|bytes| usize::try_from(bytes).ok())
        .and_then(std::num::NonZeroUsize::new)
        .ok_or("responses_max_decompressed_body_bytes")
}

/// 管理写入与请求覆盖共用客户端最低版本解析
pub fn client_min_versions(
    desktop: Option<&str>,
    cli: Option<&str>,
) -> Result<crate::policy::CodexClientMinVersions, &'static str> {
    use crate::policy::{CodexClientMinVersions, CodexClientVersion};
    Ok(CodexClientMinVersions::new(
        desktop
            .map(CodexClientVersion::parse)
            .transpose()
            .map_err(|_| "min_codex_desktop_version")?,
        cli.map(CodexClientVersion::parse)
            .transpose()
            .map_err(|_| "min_codex_cli_version")?,
    ))
}
