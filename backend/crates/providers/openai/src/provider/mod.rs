//! Codex 的 `gateway-core` Provider adapter

use std::collections::BTreeSet;
use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt, future::BoxFuture};
use gateway_core::account::{
    AccountAffinity, AccountFeedbackStats, ProviderAccount, ProviderAccountId,
};
use gateway_core::engine::continuation::{ContinuationBinding, NativeContinuationScope};
use gateway_core::engine::middleware::MiddlewareHeader;
use gateway_core::engine::provider::{
    ContinuationRequestObservation, EventStream, Provider, ProviderCallMetadata, ProviderRequest,
    ProviderRequestObservation, ProviderSelectionObservation, ProviderStream,
};
use gateway_core::engine::upstream_adapter::UpstreamAdapterSelection;
use gateway_core::engine::{
    AttemptContext, AttemptTransport, ClientReplayTrigger, ContinuationAttempt,
};
use gateway_core::error::{
    ClientVisibleUpstreamError, ClientVisibleUpstreamResponse, ContinuationFailure,
    ContinuationRecoveryDisposition, OpaqueUpstreamValue, ProviderConnectionObservation,
    ProviderDiagnostic, ProviderError, ProviderErrorKind, RawUpstreamError,
};
use gateway_core::event::{
    FinishReason, GatewayEvent, ProtocolWireEvent, ProviderEvent, ProviderResponseHeader,
    ProviderResponseMetadata, ProviderResponseObservation, ProviderResponseTimings, ResponseMeta,
    UpstreamHttpVersion, WebSocketPoolKind,
};
use gateway_core::lifecycle::CancellationToken;
use gateway_core::operation::{
    CapabilityRequirements, GenerateRequest, ImageRequest, ImageRequestKind, Operation,
    OperationKind, ProviderSessionState, StandaloneSearchRequest,
};
use gateway_core::provider_ports::ProviderSessionAffinityKey;
use gateway_core::routing::{
    ModelCapabilities, ModelPresentation, ProviderCandidate, ProviderCatalogGeneration,
    ProviderKind, ProviderModelCapabilities, UpstreamModelId,
};
use gateway_core::task::{
    DaemonRestartPolicy, DaemonTask, ScheduledTask, WorkerContribution, WorkerCycleContext,
    WorkerDefinitionError, WorkerId, WorkerKind, WorkerLeaseRequest, WorkerRegistration,
    WorkerRunnable, WorkerSchedule, WorkerTaskError,
};
use gateway_core::upstream::{UpstreamSendState, UpstreamTransport};
use gateway_protocol::openai::events::rate_limits_to_header_pairs;
use gateway_protocol::openai::{CodexGuardianRole, OPENAI_PROTOCOL, codex_guardian_role};
use reqwest::{Client, header::HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;

use crate::credential::{
    CodexAccountFailure, CodexCredentialCatalogError, CodexCredentialCatalogService,
    CodexCredentialLease, CodexCredentialQuotaService, CodexCredentialRefreshOutcome,
    CodexCredentialRefreshService, CodexCredentialRepository, CodexCredentialSelector,
    CodexCyberPolicyScope, CodexQuotaRefreshPolicy, CodexSessionAffinity, CredentialSelectionError,
    RuntimeCodexCookie, SelectCodexCredential, SelectCodexProviderEndpointCredential,
    derive_codex_cyber_policy_session_key, derive_codex_endpoint_session_affinity,
    derive_codex_session_affinity, derive_codex_transport_key,
    derive_endpoint_affinity_with_headers, derive_live_session_affinity, derive_turn_alias,
};
use crate::request_identity::{account_session_with_headers, turn_id_with_headers};
use crate::session_reset::CodexSessionResetState;
use crate::session_transport::{CodexSessionTransportRecovery, SessionTransportScope};
use crate::transport::canonical::{
    CodexCanonicalDecoder, CodexCanonicalError, CodexCanonicalOutcome,
};
use crate::transport::catalog::{
    CodexCatalogCapabilityEvidence, CodexCatalogModel, CodexCatalogVisibility,
};
use crate::transport::diagnostics::{
    CodexFailureCategory, CodexUpstreamFailure, CodexUpstreamSendPhase,
};
use crate::transport::profile::{
    APPCAST_POLL_INTERVAL, CodexDesktopReleaseService, CodexWireProfileState,
};
use crate::transport::protocol::responses::{
    CodexResponsesRequest, PREVIOUS_RESPONSE_NOT_FOUND_CODE, PREVIOUS_RESPONSE_NOT_FOUND_MESSAGE,
    PreviousResponseScope, ResponseEventSignals, TransportRequirement, fast_policy_tier,
    transport_requirement,
};
use crate::transport::request::{
    CodexRequestEncodeError, RequestAccountScope, align_structured_location_fields,
    apply_codex_request_country, clear_request_turn_state, encode_generate_payload,
    scope_request_to_account,
};
use crate::transport::session::CodexSessionIdentity;
use crate::transport::usage::normalize_service_tier;
use crate::transport::websocket::{
    CodexWebSocketExchangeError, PreviousResponseUnavailableReason, WEBSOCKET_CLOSE_MESSAGE_TOO_BIG,
};
use crate::transport::{
    CODEX_ALPHA_SEARCH_PATH, CODEX_IMAGE_EDITS_PATH, CODEX_IMAGE_GENERATIONS_PATH,
    CODEX_REALTIME_CALLS_PATH, CODEX_RESPONSES_PATH, CodexAccountSelectionTelemetry,
    CodexBackendClient, CodexBackendStreamingResponse, CodexBackendTransport, CodexClientError,
    CodexRateLimitUpdates, CodexRequestContext, CodexResponseMetadata,
    CodexResponseMetadataUpdates, CodexTransportMetrics, CodexUpstreamDiagnostics,
    CodexWebSocketPool, endpoint_url, normalize_responses_api_search_effort,
    normalize_selected_codex_downstream_body, normalize_selected_responses_input_ids,
};

mod execution;
mod failure;
mod guardian;
mod images;
mod live;
mod messages;
mod observation;
mod portable_history;
mod resources;
mod upstream_adapter;
mod video;
mod workers;
use crate::transport::protocol::responses::HistoryProtocol;
pub(crate) use live::CodexLiveGateway;
use resources::ResourceBindings;
pub(crate) use workers::ClientReleaseServices;

use execution::*;
#[doc(hidden)]
pub use failure::openai_failure_affects_account_score;
use failure::*;
use observation::*;
pub(crate) use workers::worker_contributions;

const PROVIDER_NAME: &str = "openai";
const HTTP_SSE_TRANSPORT: &str = "http_sse";
const HTTP_JSON_TRANSPORT: &str = "http_json";
const WEBSOCKET_TRANSPORT: &str = "websocket";
const MAX_COOKIE_HEADER_BYTES: usize = 16 * 1024;
// 额度拒绝后的 usage 补查自身执行时长上限；结算等待的随机延迟见 jitter 模块
const QUOTA_FAILURE_REFRESH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexProviderTransport {
    HttpOnly,
    PreferWebSocket,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CodexProviderConfigError {
    #[error("Codex provider URL is invalid")]
    InvalidBaseUrl,
}

#[derive(Clone)]
pub struct CodexProvider {
    selector: Arc<CodexCredentialSelector>,
    catalog: Arc<CodexCredentialCatalogService>,
    quota: Arc<CodexCredentialQuotaService>,
    account_feedback: Arc<AccountFeedbackStats>,
    client: CodexBackendClient,
    responses_url: Url,
    image_generations_url: Url,
    image_edits_url: Url,
    search_url: Url,
    live_calls_url: Url,
    session_identity: Option<CodexSessionIdentity>,
    session_transport_recovery: CodexSessionTransportRecovery,
    session_reset_state: CodexSessionResetState,
    guardian_routing: guardian::GuardianRouting,
    stream_max_retries: u32,
    history_exclusions: Arc<dyn gateway_core::provider_ports::ProviderHistoryExclusionPort>,
    resources: ResourceBindings,
    live_gateway: Option<Arc<CodexLiveGateway>>,
}

struct PreparedGenerateRequest {
    upstream: CodexResponsesRequest,
    previous_session: Option<OpenAiSessionState>,
    continuation_requested: bool,
    session_affinity: Option<CodexSessionAffinity>,
    cyber_policy_session_key: Option<ProviderSessionAffinityKey>,
}

impl PreparedGenerateRequest {
    fn check_model_continuation(
        &self,
        context: &AttemptContext,
        account: &ProviderAccountId,
        target: &str,
    ) -> Result<(), ProviderError> {
        // 原生增量状态不能随账号映射改变模型，旧状态未记录目标时要求完整历史重放
        if self.continuation_requested
            && (context.account_model_override(account).is_some()
                || self
                    .previous_session
                    .as_ref()
                    .is_some_and(|state| state.account_model_mapping))
            && self
                .previous_session
                .as_ref()
                .and_then(|state| state.upstream_model.as_deref())
                .map_or_else(
                    || context.account_model_override(account).is_some(),
                    |previous| previous != target,
                )
        {
            return Err(continuation_replay_required_error("model_changed"));
        }
        Ok(())
    }

    fn checked_native_continuation_scope(
        &self,
        context: &AttemptContext,
        direct_model: bool,
    ) -> Result<PreviousResponseScope, ProviderError> {
        if self.continuation_requested
            && !guardian::continuation_model_matches(
                self.previous_session
                    .as_ref()
                    .and_then(|state| state.reviewer_model.as_deref()),
                self.upstream.model(),
                direct_model,
            )
        {
            return Err(continuation_replay_required_error("review_model_changed"));
        }
        let pin = context.continuation().and_then(ContinuationBinding::pinned);
        let scope = match self
            .previous_session
            .as_ref()
            .map(|state| state.continuation_scope)
        {
            Some(OpenAiContinuationScope::Persisted) => PreviousResponseScope::Persisted,
            Some(OpenAiContinuationScope::ConnectionLocal) => {
                PreviousResponseScope::ConnectionLocal
            }
            Some(OpenAiContinuationScope::ReplayRequired) => PreviousResponseScope::ExternalUnknown,
            None => match pin.map(|pin| pin.scope()) {
                Some(NativeContinuationScope::Persisted) => PreviousResponseScope::Persisted,
                Some(NativeContinuationScope::ConnectionLocal) => {
                    PreviousResponseScope::ConnectionLocal
                }
                None => PreviousResponseScope::ExternalUnknown,
            },
        };
        // 已知不能脱离原连接的重放必须在选号前拒绝，避免失败请求先改写共享绑定
        // Native 仍交给连接池核对原连接；此处不推测连接是否存活或上游状态是否可用
        if pin.is_some()
            && matches!(
                context.continuation_attempt(),
                ContinuationAttempt::ReplayOwner | ContinuationAttempt::ReplayAny
            )
            && scope == PreviousResponseScope::ConnectionLocal
        {
            tracing::warn!(
                request_id = context.request_id().as_str(),
                attempt_index = context.attempt_index().get(),
                continuation_scope = "connection_local",
                continuation_attempt = context.continuation_attempt().as_str(),
                continuation_recovery_disposition = "client_replay_required",
                continuation_recovery_action = "stop_proxy_recovery",
                "OpenAI connection-local continuation replay was rejected before send"
            );
            return Err(continuation_replay_required_error("scope_unavailable"));
        }
        Ok(scope)
    }
}

struct SelectedGenerate {
    lease: CodexCredentialLease,
    account_selection_wait_ms: u64,
    frozen_requirements: CapabilityRequirements,
    direct_model: bool,
}

impl CodexProvider {
    fn prepare_generate_request(
        &self,
        generate: &GenerateRequest,
        mut upstream: CodexResponsesRequest,
        context: &AttemptContext,
    ) -> PreparedGenerateRequest {
        let previous_session = decode_openai_session_state(generate);
        let continuation_requested = generate.native_continuation_requested();
        if let Some(conversation_id) = previous_session
            .as_ref()
            .and_then(|state| state.conversation_id.as_ref())
        {
            upstream.local_conversation_id = Some(conversation_id.clone());
        }
        if let Some(identity) = &self.session_identity {
            identity.prepare_local_conversation(&mut upstream);
        }
        if let Some(previous_session) = previous_session.as_ref() {
            if same_client_turn(
                previous_session.client_turn_id.as_deref(),
                upstream.client_turn_id.as_deref(),
            ) {
                upstream.turn_state = upstream
                    .turn_state
                    .take()
                    .or_else(|| previous_session.turn_state.clone());
            } else {
                clear_request_turn_state(&mut upstream);
            }
        }
        let session_affinity =
            derive_codex_session_affinity(&upstream, &context.session_namespace());
        let cyber_policy_session_key =
            derive_codex_cyber_policy_session_key(&upstream, &context.session_namespace());
        PreparedGenerateRequest {
            upstream,
            previous_session,
            continuation_requested,
            session_affinity,
            cyber_policy_session_key,
        }
    }

    async fn remember_generate_turn(
        &self,
        generate: &GenerateRequest,
        headers: &[MiddlewareHeader],
        context: &AttemptContext,
        affinity: Option<&CodexSessionAffinity>,
    ) -> Result<(), ProviderError> {
        if context.is_diagnostic_required_account() || context.caller_identity().is_unidentified() {
            return Ok(());
        }
        if let Some(affinity) = affinity
            && let Some(turn) = turn_id_with_headers(
                generate.protocol_payload().body(),
                generate.protocol_payload().context(),
                headers,
            )
            .and_then(|turn| derive_turn_alias(&turn, &context.session_namespace()))
        {
            self.selector
                .remember_turn(
                    &turn,
                    affinity,
                    context
                        .account_selection_policy()
                        .openai_session_affinity_ttl(),
                )
                .await
                .map_err(map_selection_error)?;
        }
        Ok(())
    }

    fn client_for_request(
        &self,
        context: &AttemptContext,
    ) -> Result<CodexBackendClient, ProviderError> {
        let mut client = self.client.clone();
        let settings = context.openai_request_settings();
        if let Some(profile) = context.request_profile() {
            let profile =
                serde_json::from_value(Value::Object(profile.expose_to_provider().clone()))
                    .map_err(|error: serde_json::Error| {
                        let diagnostic = ProviderDiagnostic::new(format!(
                            "OpenAI request profile decoding failed: {:?}, line={}, column={}",
                            error.classify(),
                            error.line(),
                            error.column(),
                        ))
                        .with_classification("prepare", "request_profile_decode_failed");
                        provider_error(ProviderErrorKind::Protocol, UpstreamSendState::NotSent)
                            .with_diagnostic(diagnostic)
                    })?;
            client = client.with_request_profile(profile);
        }
        if settings.residency.is_some() || settings.account_routing_override.is_some() {
            let mut profile = client.profile_state().snapshot();
            if let Some(residency) = &settings.residency {
                profile.residency.clone_from(residency);
            }
            if let Some(override_value) = &settings.account_routing_override {
                profile.account_routing_override.clone_from(override_value);
            }
            client = client.with_request_profile(profile);
        }
        Ok(client.with_pool_settings(context.openai_websocket_pool()))
    }

    // Provider 构造集中装配独立领域服务和透明传输依赖，拆分参数会模糊所有权
    #[expect(clippy::too_many_arguments)]
    pub fn new(
        selector: Arc<CodexCredentialSelector>,
        catalog: Arc<CodexCredentialCatalogService>,
        quota: Arc<CodexCredentialQuotaService>,
        account_feedback: Arc<AccountFeedbackStats>,
        http: Client,
        profile: CodexWireProfileState,
        base_url: String,
        websocket_pool: Arc<CodexWebSocketPool>,
        stream_max_retries: u32,
    ) -> Result<Self, CodexProviderConfigError> {
        let responses_url = Url::parse(&endpoint_url(&base_url, CODEX_RESPONSES_PATH))
            .map_err(|_| CodexProviderConfigError::InvalidBaseUrl)?;
        let image_generations_url =
            Url::parse(&endpoint_url(&base_url, CODEX_IMAGE_GENERATIONS_PATH))
                .map_err(|_| CodexProviderConfigError::InvalidBaseUrl)?;
        let image_edits_url = Url::parse(&endpoint_url(&base_url, CODEX_IMAGE_EDITS_PATH))
            .map_err(|_| CodexProviderConfigError::InvalidBaseUrl)?;
        let search_url = Url::parse(&endpoint_url(&base_url, CODEX_ALPHA_SEARCH_PATH))
            .map_err(|_| CodexProviderConfigError::InvalidBaseUrl)?;
        let live_calls_url = Url::parse(&endpoint_url(&base_url, CODEX_REALTIME_CALLS_PATH))
            .map_err(|_| CodexProviderConfigError::InvalidBaseUrl)?;
        let client =
            CodexBackendClient::new(http, base_url, profile).with_websocket_pool(websocket_pool);
        Ok(Self {
            history_exclusions: Arc::new(
                gateway_core::provider_ports::NoopProviderHistoryExclusions,
            ),
            resources: ResourceBindings::new(&selector),
            selector,
            catalog,
            quota,
            account_feedback,
            client,
            responses_url,
            image_generations_url,
            image_edits_url,
            search_url,
            live_calls_url,
            session_identity: None,
            session_transport_recovery: CodexSessionTransportRecovery::default(),
            session_reset_state: CodexSessionResetState::default(),
            guardian_routing: guardian::GuardianRouting::default(),
            stream_max_retries,
            live_gateway: None,
        })
    }

    #[must_use]
    pub fn with_history_exclusions(
        mut self,
        cache: Arc<dyn gateway_core::provider_ports::ProviderHistoryExclusionPort>,
    ) -> Self {
        self.history_exclusions = cache;
        self
    }

    #[must_use]
    pub(crate) fn with_timezone(
        mut self,
        timezone: gateway_core::time::DeploymentTimeZone,
    ) -> Self {
        self.client = self.client.with_timezone(timezone);
        self
    }

    pub(crate) fn with_session_identity(mut self, identity: CodexSessionIdentity) -> Self {
        self.session_identity = Some(identity);
        self
    }

    pub(crate) fn with_session_transport_recovery(
        mut self,
        recovery: CodexSessionTransportRecovery,
    ) -> Self {
        self.session_transport_recovery = recovery;
        self
    }

    pub(crate) fn with_session_reset_state(mut self, state: CodexSessionResetState) -> Self {
        self.session_reset_state = state;
        self
    }

    /// 绑定 Live 语音的共享归属与账号级 sideband 网关
    /// 需要凭据仓库句柄；未绑定时不暴露 sideband 与 hangup 能力。
    pub(crate) fn with_live_support(mut self, repository: CodexCredentialRepository) -> Self {
        let gateway = Arc::new(CodexLiveGateway::new(
            self.resources.clone(),
            repository,
            self.client.clone(),
        ));
        self.live_gateway = Some(gateway);
        self
    }
}

impl fmt::Debug for CodexProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CodexProvider")
            .field("selector", &"<account-selector>")
            .field("catalog", &"<ttl-catalog>")
            .finish()
    }
}

#[async_trait]
impl Provider for CodexProvider {
    fn direct_account_model(
        &self,
        model: &gateway_core::routing::PublicModelId,
        operation: &Operation,
        previous: Option<&ProviderSessionState>,
        settings: &gateway_core::settings::SettingsValues,
    ) -> Option<UpstreamModelId> {
        guardian::review_model(
            settings.openai_oauth_guardian_review_model(),
            model,
            operation,
            previous,
        )
    }

    async fn allows_direct_model_scope(
        &self,
        operation: &Operation,
        caller: &gateway_core::policy::CallerIdentity,
        scope: &gateway_core::routing::FrozenAccountScope,
        policy: gateway_core::account::AccountSelectionPolicy,
    ) -> Result<bool, ProviderError> {
        let Operation::Generate(generate) = operation else {
            return Ok(true);
        };
        let payload = generate.protocol_payload();
        if policy.openai_account_affinity() != AccountAffinity::Strict
            || !crate::request_identity::follows_session_with_headers(
                payload.body(),
                payload.context(),
                &[],
            )
        {
            return Ok(true);
        }
        let session = account_session_with_headers(payload.body(), payload.context(), &[]);
        let Some(affinity) = crate::credential::root_session_affinity(
            session.as_deref(),
            &caller.session_namespace(),
        ) else {
            return Ok(true);
        };
        let binding = self
            .selector
            .lookup_session_affinity(affinity.key())
            .await
            .map_err(map_selection_error)?;
        Ok(binding.is_none_or(|binding| scope.allows(binding.account_id())))
    }

    fn compile_privacy_policy(
        &self,
        policy: &gateway_core::settings::privacy::CodexPrivacyPolicy,
    ) -> Result<
        Arc<dyn gateway_core::settings::privacy::CompiledPrivacyPolicy>,
        gateway_core::settings::privacy::PrivacyError,
    > {
        crate::transport::privacy::compile(policy)
    }

    fn resolve_request_profile(
        &self,
        configuration: &gateway_core::account::OpaqueProviderData,
    ) -> Result<gateway_core::account::OpaqueProviderData, ProviderError> {
        let selection =
            crate::transport::profile::identity::RequestProfileSelection::parse(configuration)
                .map_err(|error| {
                    provider_error(
                        ProviderErrorKind::InvalidRequest,
                        UpstreamSendState::NotSent,
                    )
                    .with_diagnostic(profile_diagnostic(&error))
                })?;
        let profile = selection
            .resolve(self.client.profile_state())
            .map_err(|error| {
                provider_error(ProviderErrorKind::Unavailable, UpstreamSendState::NotSent)
                    .with_diagnostic(profile_diagnostic(&error))
            })?;
        crate::transport::profile::selection::object(&profile).map_err(|error| {
            provider_error(ProviderErrorKind::Protocol, UpstreamSendState::NotSent)
                .with_diagnostic(profile_diagnostic(&error))
        })
    }

    fn name(&self) -> &'static str {
        PROVIDER_NAME
    }

    fn live_gateway(&self) -> Option<Arc<dyn gateway_core::live::LiveGateway>> {
        self.live_gateway
            .clone()
            .map(|gateway| gateway as Arc<dyn gateway_core::live::LiveGateway>)
    }

    fn catalog_generation(&self) -> ProviderCatalogGeneration {
        self.catalog.catalog_generation()
    }

    fn request_observation(
        &self,
        operation: &Operation,
        key: &gateway_core::policy::ClientApiKeyId,
    ) -> ProviderRequestObservation {
        self.request_observation_for_caller(
            operation,
            key,
            &gateway_core::policy::CallerIdentity::direct(key),
        )
    }
    fn request_observation_for_caller(
        &self,
        operation: &Operation,
        _client_api_key_id: &gateway_core::policy::ClientApiKeyId,
        caller: &gateway_core::policy::CallerIdentity,
    ) -> ProviderRequestObservation {
        let namespace = caller.session_namespace();
        let client_api_key_id = namespace.as_str();
        let Operation::Generate(request) = operation else {
            let affinity = match operation {
                Operation::Search(request) => derive_codex_endpoint_session_affinity(
                    request.payload(),
                    client_api_key_id,
                    "id",
                ),
                Operation::GenerateImage(request) => derive_codex_endpoint_session_affinity(
                    request.payload(),
                    client_api_key_id,
                    "session_id",
                ),
                _ => None,
            };
            return ProviderRequestObservation {
                requested_model: match operation {
                    Operation::Search(request) => {
                        observation::endpoint_requested_model(request.payload())
                    }
                    Operation::GenerateImage(request) => {
                        observation::endpoint_requested_model(request.payload())
                    }
                    Operation::CountTokens(request) => {
                        observation::endpoint_requested_model(request.payload())
                    }
                    _ => None,
                },
                continuation: ContinuationRequestObservation {
                    affinity_hash: affinity.map(|affinity| affinity.persistence_hash().to_owned()),
                    ..Default::default()
                },
                ..Default::default()
            };
        };
        let payload = request.protocol_payload();
        if payload.protocol() == gateway_protocol::anthropic::ANTHROPIC_PROTOCOL {
            return ProviderRequestObservation {
                reasoning_effort: gateway_protocol::anthropic::messages_request_effort(
                    payload.body(),
                )
                .map(str::to_owned),
                ..Default::default()
            };
        }
        let Ok(encoded) = encode_generate_payload(request, "observability") else {
            return ProviderRequestObservation::default();
        };
        let previous_session = decode_openai_session_state(request);
        let semantics = encoded.semantics(
            previous_session
                .as_ref()
                .and_then(|state| state.reasoning_effort_override.as_deref()),
        );
        let reasoning_effort = semantics.reasoning_effort.clone();
        let previous_response_id = encoded.previous_response_id();
        let continuation = ContinuationRequestObservation {
            affinity_hash: derive_codex_session_affinity(&encoded, client_api_key_id)
                .map(|affinity| affinity.persistence_hash().to_owned()),
            turn_hash: gateway_protocol::openai::codex_turn_id(
                request.protocol_payload().body(),
                request.protocol_payload().context(),
            )
            .and_then(|turn| derive_turn_alias(&turn, client_api_key_id))
            .map(|key| key.expose_to_store().to_owned()),
            previous_response_id_hash: previous_response_id.map(|response_id| {
                gateway_core::diagnostics::response_id_hash(
                    response_id.as_bytes(),
                    client_api_key_id,
                )
            }),
            requested: previous_response_id.is_some(),
        };
        ProviderRequestObservation {
            requested_model: None,
            reasoning_effort,
            reasoning_preset: semantics.reasoning_preset.map(str::to_owned),
            request_kind: semantics.request_kind,
            subagent_kind: semantics.subagent_kind,
            compact: semantics.compact,
            continuation,
        }
    }

    fn model_catalog_is_exhaustive(&self) -> bool {
        false
    }

    async fn query_model_capabilities(
        &self,
    ) -> Result<Vec<ProviderModelCapabilities>, ProviderError> {
        // 请求只消费已发布目录，缺失或失效目录由后台任务重建
        let snapshot = self
            .catalog
            .cached()
            .map_err(|_| {
                provider_error(ProviderErrorKind::Unavailable, UpstreamSendState::NotSent)
            })?
            .ok_or_else(|| {
                provider_error(ProviderErrorKind::Unavailable, UpstreamSendState::NotSent)
            })?;
        let mut accounts = snapshot.model_catalog_accounts();
        Ok(snapshot
            .models()
            .iter()
            .map(|model| {
                compile_model_capabilities(model).with_catalog_accounts(
                    accounts
                        .remove(model.request_model().as_str())
                        .unwrap_or_default(),
                )
            })
            .collect())
    }

    async fn query_client_model_catalog(
        &self,
        _client_api_key_id: &gateway_core::policy::ClientApiKeyId,
        scope: &gateway_core::account::scope::FrozenAccountScope,
        protocol: &str,
        _client_version: &str,
    ) -> Result<
        Option<Vec<gateway_core::routing::ProviderModelDescriptor>>,
        gateway_core::routing::ProviderCatalogUnavailable,
    > {
        if protocol != "codex" {
            return Ok(None);
        }
        self.catalog
            .client_model_catalog(scope)
            .await
            .map(Some)
            .map_err(|_| gateway_core::routing::ProviderCatalogUnavailable)
    }

    async fn execute(
        self: Arc<Self>,
        request: ProviderRequest,
        context: AttemptContext,
    ) -> Result<ProviderStream, ProviderError> {
        if request.candidate().provider().as_str() != PROVIDER_NAME {
            return Err(provider_error(
                ProviderErrorKind::InvalidRequest,
                UpstreamSendState::NotSent,
            ));
        }
        let candidate = request.candidate();
        if context.cancellation().is_cancelled() {
            return Err(provider_error(
                ProviderErrorKind::Cancelled,
                UpstreamSendState::NotSent,
            ));
        }
        if context.deadline().is_elapsed() {
            return Err(provider_error(
                ProviderErrorKind::Timeout,
                UpstreamSendState::NotSent,
            ));
        }
        if let Operation::GenerateImage(image) = request.operation() {
            return self.execute_image(image, candidate, context).await;
        }
        if let Operation::Search(search) = request.operation() {
            return self.execute_search(search, candidate, context).await;
        }
        if let Operation::CountTokens(count) = request.operation() {
            return self.execute_count_tokens(count, candidate, context).await;
        }
        if let Operation::ProviderHttp(request) = request.operation() {
            if request.endpoint() == "transcribe" {
                return self.execute_transcription(request, context).await;
            }
            if matches!(
                request.endpoint(),
                "video-files" | "video-uploaded" | "video-mcp"
            ) {
                return self.execute_video(request, context).await;
            }
            return self
                .execute_live_call(request.clone(), candidate.upstream_model(), context)
                .await;
        }
        let Operation::Generate(generate) = request.operation() else {
            return Err(provider_error(
                ProviderErrorKind::Unsupported,
                UpstreamSendState::NotSent,
            ));
        };
        let pinned_candidate = context
            .required_account()
            .or_else(|| {
                context
                    .continuation()
                    .and_then(ContinuationBinding::pinned)
                    .map(|pin| pin.account())
            })
            .map(|account| candidate.for_account(account));
        let candidate = pinned_candidate.as_ref().unwrap_or(candidate);
        let Some(upstream_model) = candidate.upstream_model() else {
            return Err(provider_error(
                ProviderErrorKind::Protocol,
                UpstreamSendState::NotSent,
            ));
        };
        let adapter = context.upstream_adapter(candidate.provider(), upstream_model)?;
        let adapted = matches!(adapter, UpstreamAdapterSelection::Adapter(_));
        if !adapted
            && generate
                .provider_session_state(PROVIDER_NAME)
                .is_some_and(|state| state.extension_owner().is_some())
        {
            return Err(continuation_replay_required_error("scope_unavailable"));
        }
        // Messages 跨协议转换在选号后执行，Chat 在 API 入口已转为 Responses
        let upstream = (generate.protocol_payload().protocol() == OPENAI_PROTOCOL)
            .then(|| encode_generate_payload(generate, upstream_model.as_str()))
            .transpose()
            .map_err(map_request_error)?;
        // 固定调度约束：Guardian 分类先于选号，不能随原生/适配器发送路径改变
        // 复用编码器的权威 metadata 解析，但只为原生路径准备续接与传输状态
        let guardian = upstream
            .as_ref()
            .is_some_and(CodexResponsesRequest::is_guardian);
        let adapter_affinity = upstream.as_ref().filter(|_| adapted).map(|request| {
            (
                derive_codex_session_affinity(request, &context.session_namespace()),
                derive_codex_cyber_policy_session_key(request, &context.session_namespace()),
                false,
            )
        });
        let direct_model = candidate.requires_direct_authentication();
        let preselection = upstream
            .filter(|_| !adapted)
            .map(|upstream| self.prepare_generate_request(generate, upstream, &context));
        if let Some(prepared) = preselection.as_ref() {
            prepared.checked_native_continuation_scope(&context, direct_model)?;
            if let Some(account) = context.required_account().or_else(|| {
                context
                    .continuation()
                    .and_then(ContinuationBinding::pinned)
                    .map(|pin| pin.account())
            }) {
                prepared.check_model_continuation(&context, account, upstream_model.as_str())?;
            }
        }
        // 扩展头只参与原生新请求选号，不进入轮次别名、续接和 WS 历史归属
        let header_preference = preselection
            .as_ref()
            .filter(|prepared| {
                prepared.session_affinity.is_none()
                    && prepared.previous_session.is_none()
                    && !guardian
                    && context.continuation_attempt() == ContinuationAttempt::None
                    && context.account_selection_policy().openai_account_affinity()
                        != AccountAffinity::Relaxed
            })
            .and_then(|prepared| {
                crate::credential::derive_header_preference(
                    &prepared.upstream,
                    &context.session_namespace(),
                )
            });
        let (selection_session_affinity, selection_cyber_policy_key, requires_websocket) =
            preselection.map_or(adapter_affinity.unwrap_or((None, None, false)), |prepared| {
                let requires_websocket =
                    transport_requirement(&prepared.upstream).requires_websocket()
                        || (context.continuation_attempt() == ContinuationAttempt::Native
                            && (prepared.previous_session.as_ref().is_some_and(|state| {
                                state.continuation_scope
                                    == OpenAiContinuationScope::ConnectionLocal
                            }) || matches!(context.continuation(), Some(ContinuationBinding::Pinned(binding))
                                    if binding.scope() == NativeContinuationScope::ConnectionLocal)));
                (
                    prepared.session_affinity,
                    prepared.cyber_policy_session_key,
                    requires_websocket,
                )
            });
        let messages_affinity = crate::credential::derive_messages_session_affinity(
            generate.protocol_payload(),
            &[],
            &context.session_namespace(),
        );
        let selection_session_affinity = selection_session_affinity.or(messages_affinity);
        if let ContinuationAttempt::RotateForClientReplay(trigger) = context.continuation_attempt()
            && (selection_session_affinity.is_none()
                || (trigger == ClientReplayTrigger::UpstreamCapacity
                    && context.account_selection_policy().openai_account_affinity()
                        == AccountAffinity::Relaxed))
        {
            // 容量拒绝依赖会话绑定迁移，宽松模式只能对本地排队超时检查即时空位
            return Err(provider_error(
                ProviderErrorKind::NoEligibleAccount,
                UpstreamSendState::NotSent,
            ));
        }
        let account_affinity = selection_session_affinity
            .as_ref()
            .or(header_preference.as_ref());
        let selection_started_at = Instant::now();
        let selection = async {
            self.selector
                .select_with_cyber_policy(
                    &SelectCodexCredential {
                        upstream_model: upstream_model.as_str(),
                        request_url: &self.responses_url,
                        attempt: &context,
                        session_affinity_key: account_affinity.map(CodexSessionAffinity::key),
                    },
                    selection_cyber_policy_key.as_ref(),
                    account_affinity,
                    requires_websocket,
                    guardian,
                    direct_model,
                )
                .await
                .map_err(|error| {
                    if context.continuation_attempt()
                        == ContinuationAttempt::RotateForClientReplay(
                            ClientReplayTrigger::AccountQueueTimeout,
                        )
                    {
                        return if matches!(error, CredentialSelectionError::ClientReplayAvailable) {
                            continuation_replay_required_error("account_rotated")
                        } else {
                            provider_error(
                                ProviderErrorKind::NoEligibleAccount,
                                UpstreamSendState::NotSent,
                            )
                        };
                    }
                    let can_request_replay = matches!(
                        error,
                        CredentialSelectionError::QueueRejected(
                            gateway_core::concurrency::QueueRejection::Timeout
                        )
                    ) && context.continuation_attempt()
                        == ContinuationAttempt::Native
                        && !adapted
                        && selection_session_affinity.is_some();
                    let error = map_selection_error(error);
                    if can_request_replay {
                        error.with_continuation_recovery_disposition(
                            ContinuationRecoveryDisposition::ClientReplayRequired,
                        )
                    } else {
                        error
                    }
                })
        };
        // 恢复期间排队也消耗启动窗口；只包住选账号，不限制业务响应时长
        let lease = if let Some(remaining) = context.connection_budget().startup_remaining() {
            tokio::time::timeout(remaining, selection)
                .await
                .map_err(|_| {
                    provider_error(ProviderErrorKind::Timeout, UpstreamSendState::NotSent)
                })??
        } else {
            selection.await?
        };
        let account_selection_wait_ms =
            u64::try_from(selection_started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        // 账号可能在快照编译后轮换认证方式；专用审核目标不能发给新换入的 API Key
        if direct_model
            && lease.account().authentication_kind()
                != crate::credential::CODEX_AUTHENTICATION_KIND_OAUTH
        {
            return Err(map_selection_error(
                CredentialSelectionError::NoEligibleCredential,
            ));
        }
        if matches!(
            context.continuation_attempt(),
            ContinuationAttempt::RotateForClientReplay(_)
        ) {
            // Core 已确认允许换号；选号器迁移共享绑定后，完整历史仍须由客户端提供
            // 不将旧账号的 previous_response_id 或增量输入发送给替代账号
            return Err(continuation_replay_required_error("account_rotated"));
        }
        let selected_candidate = candidate.for_account(lease.account_id());
        let upstream_model = selected_candidate.upstream_model().ok_or_else(|| {
            provider_error(ProviderErrorKind::Protocol, UpstreamSendState::NotSent)
        })?;
        let adapter = context.upstream_adapter_for_account(
            selected_candidate.provider(),
            upstream_model,
            lease.account_id(),
        )?;
        // 账号确定后再按账号级设置判断强制档位，避免借用其他账号的同名模型；attempt 可以继续改写正文
        let payload = generate.protocol_payload();
        let mut operation = Operation::Generate(generate.clone());
        if payload.protocol() == OPENAI_PROTOCOL
            && !(adapter.is_none()
                && matches!(
                    lease.authentication(),
                    crate::credential::CodexRuntimeAuthentication::OAuth(_)
                )
                && codex_guardian_role(payload.body(), payload.context())
                    == Some(CodexGuardianRole::Housekeeper))
            && let Some(tier) = fast_policy_tier(
                context.fast_mode_for_account(lease.account_id()),
                payload.body().get("service_tier").and_then(Value::as_str),
                |tier| {
                    self.catalog
                        .account_advertises_tier(lease.account(), upstream_model, tier)
                },
            )
        {
            let invalid = || {
                provider_error(
                    ProviderErrorKind::InvalidRequest,
                    UpstreamSendState::NotSent,
                )
            };
            let mut body = payload.body().clone();
            body.insert("service_tier".into(), Value::String(tier.into()));
            let wire = serde_json::to_vec(&body).map_err(|_| invalid())?;
            operation = operation
                .replace_middleware_wire(OPENAI_PROTOCOL, wire.into())
                .map_err(|_| invalid())?;
        }
        let Operation::Generate(generate) = &operation else {
            unreachable!("generate request")
        };
        if adapter.is_some() {
            // 适配器自行解释业务改写，宿主轮次关联只使用本次选号已确认的会话
            self.remember_generate_turn(
                generate,
                &[],
                &context,
                selection_session_affinity.as_ref(),
            )
            .await?;
        }
        let provider_kind = ProviderKind::new(PROVIDER_NAME)
            .map_err(|_| provider_error(ProviderErrorKind::Protocol, UpstreamSendState::NotSent))?;
        let account_id = lease.account_id().clone();
        let frozen_requirements = operation.capability_requirements();
        let provider = Arc::clone(&self);
        let terminal_context = context.clone();
        let terminal_model = upstream_model.clone();
        context
            .execute_middleware(
                operation,
                provider_kind,
                Some(upstream_model.as_str().to_owned()),
                account_id,
                Box::new(move |operation, middleware_headers| {
                    Box::pin(async move {
                        if let Some(adapter) = adapter {
                            return provider.execute_upstream_adapter(
                                operation,
                                middleware_headers,
                                terminal_model,
                                terminal_context,
                                lease,
                                account_selection_wait_ms,
                                frozen_requirements,
                                adapter,
                            );
                        }
                        provider
                            .execute_selected_protocol_generate(
                                operation,
                                middleware_headers,
                                terminal_model,
                                terminal_context,
                                SelectedGenerate {
                                    lease,
                                    account_selection_wait_ms,
                                    frozen_requirements,
                                    direct_model,
                                },
                            )
                            .await
                    })
                }),
            )
            .await
    }
}

impl CodexProvider {
    async fn execute_selected_generate(
        self: Arc<Self>,
        operation: Operation,
        middleware_headers: Vec<MiddlewareHeader>,
        upstream_model: UpstreamModelId,
        context: AttemptContext,
        selected: SelectedGenerate,
    ) -> Result<ProviderStream, ProviderError> {
        let SelectedGenerate {
            mut lease,
            account_selection_wait_ms,
            frozen_requirements,
            direct_model,
        } = selected;
        let Operation::Generate(generate) = operation else {
            return Err(provider_error(
                ProviderErrorKind::Protocol,
                UpstreamSendState::NotSent,
            ));
        };
        if generate.protocol_payload().protocol() != PROVIDER_NAME
            || generate.wire_capability_requirements() != frozen_requirements
        {
            return Err(provider_error(
                ProviderErrorKind::InvalidRequest,
                UpstreamSendState::NotSent,
            ));
        }
        let evidence =
            crate::transport::diagnostics::evidence::record_input(&context.trace(), &generate)
                .await;
        let mut upstream = encode_generate_payload(&generate, upstream_model.as_str())
            .map_err(map_request_error)?;
        upstream.fresh_http_history = context.history_unavailable();
        gateway_protocol::anthropic::strip_foreign_reasoning_for_responses(upstream.body_mut());
        if generate
            .protocol_payload()
            .context()
            .get("chat_completions")
            .and_then(Value::as_bool)
            == Some(true)
        {
            upstream.history_protocol = HistoryProtocol::Chat;
            upstream.apply_response_exclusion_defaults();
        }
        upstream.client_account_follow_only = crate::request_identity::follows_session_with_headers(
            generate.protocol_payload().body(),
            generate.protocol_payload().context(),
            &middleware_headers,
        );
        upstream.client_account_session_id = account_session_with_headers(
            generate.protocol_payload().body(),
            generate.protocol_payload().context(),
            &middleware_headers,
        );
        let processed = self.prepare_generate_request(&generate, upstream, &context);
        let native_scope = processed.checked_native_continuation_scope(&context, direct_model)?;
        processed.check_model_continuation(
            &context,
            lease.account_id(),
            upstream_model.as_str(),
        )?;
        let mut upstream_request = processed.upstream;
        upstream_request.input_evidence = evidence;
        // session-id 可能只是缓存路由键，历史归属必须沿用选号时解析的逻辑会话与调用方
        upstream_request.client_api_key_id = processed
            .session_affinity
            .as_ref()
            .map(|affinity| affinity.key().expose_to_store().to_owned());
        let session_transport_key =
            derive_codex_transport_key(&upstream_request, &context.session_namespace());
        let previous_session = processed.previous_session;
        let reviewer_model = (direct_model
            || guardian::is_reviewer(&generate)
            || previous_session
                .as_ref()
                .is_some_and(|state| state.reviewer_model.is_some()))
        .then(|| upstream_model.as_str().to_owned());
        let continuation_requested = processed.continuation_requested;
        if !context.is_diagnostic_required_account() {
            self.selector
                .validate_translated_selection(
                    &mut lease,
                    processed.session_affinity.as_ref(),
                    processed.cyber_policy_session_key.as_ref(),
                    context.account_selection_policy(),
                    &context,
                )
                .await
                .map_err(map_selection_error)?;
        }
        self.remember_generate_turn(
            &generate,
            &middleware_headers,
            &context,
            processed.session_affinity.as_ref(),
        )
        .await?;
        let lease = Arc::new(lease);
        if previous_session.as_ref().is_some_and(|state| {
            state
                .credential_revision
                .is_some_and(|revision| revision != lease.account().revision().get())
        }) {
            return Err(continuation_replay_required_error("scope_unavailable"));
        }
        let provider_kind = ProviderKind::new(PROVIDER_NAME)
            .map_err(|_| provider_error(ProviderErrorKind::Protocol, UpstreamSendState::NotSent))?;
        let oauth_identity = matches!(
            lease.authentication(),
            crate::credential::CodexRuntimeAuthentication::OAuth(_)
        )
        .then(|| crate::credential::oauth_identity_key(lease.account()));
        let native_owner = context.continuation().and_then(ContinuationBinding::pinned);
        let state_owner_cross_account = native_owner
            .is_some_and(|owner| !owner.matches(&provider_kind, lease.account_id()))
            || context
                .account_state_owner()
                .is_some_and(|owner| !owner.matches(&provider_kind, lease.account_id()))
            || previous_session.as_ref().is_some_and(|state| {
                state.account_id != lease.account_id().as_str()
                    || state
                        .oauth_identity
                        .as_ref()
                        .is_some_and(|identity| Some(identity) != oauth_identity.as_ref())
                    || (oauth_identity.is_some()
                        && state.oauth_identity.is_none()
                        && lease.oauth_identity_changed())
            })
            || (oauth_identity.is_some()
                && lease.oauth_identity_changed()
                && previous_session.is_none()
                && (native_owner.is_some() || context.account_state_owner().is_some()));
        let has_explicit_state_owner = context.account_state_owner().is_some()
            || previous_session.is_some()
            || native_owner.is_some();
        let account_scope =
            if state_owner_cross_account || (!has_explicit_state_owner && lease.account_switch()) {
                RequestAccountScope::Different
            } else if has_explicit_state_owner {
                RequestAccountScope::Same
            } else {
                RequestAccountScope::Unknown
            };
        if context.continuation_attempt() != ContinuationAttempt::None
            && let Some(continuation) = context.continuation()
        {
            match continuation {
                ContinuationBinding::Pinned(continuation) => {
                    let previous_response_scope = match context.continuation_attempt() {
                        ContinuationAttempt::Native => native_scope,
                        ContinuationAttempt::ReplayOwner | ContinuationAttempt::ReplayAny => {
                            PreviousResponseScope::ExternalUnknown
                        }
                        ContinuationAttempt::None
                        | ContinuationAttempt::RotateForClientReplay(_) => {
                            PreviousResponseScope::ExternalUnknown
                        }
                    };
                    upstream_request.set_previous_response_id(Some(
                        continuation.upstream_response_id().as_str().to_owned(),
                    ));
                    upstream_request.previous_response_scope = Some(previous_response_scope);
                }
                ContinuationBinding::External(previous_response_id) => {
                    upstream_request
                        .set_previous_response_id(Some(previous_response_id.as_str().to_owned()));
                    upstream_request.previous_response_scope =
                        Some(PreviousResponseScope::ExternalUnknown);
                }
            }
        }
        if upstream_request.previous_response_id().is_some()
            && !account_scope.can_reuse_account_state()
        {
            return Err(continuation_replay_required_error("scope_unavailable"));
        }
        if upstream_request.previous_response_id().is_some()
            && upstream_request.generate()
            && previous_session.as_ref().is_some_and(|state| {
                state.continuation_scope == OpenAiContinuationScope::ReplayRequired
            })
        {
            // 上一轮已确认需要重放，只有客户端持有完整历史
            return Err(continuation_replay_required_error("scope_unavailable"));
        }
        let trace = context.trace();
        let state_before = trace
            .is_enabled()
            .then(|| crate::transport::diagnostics::evidence::request_state(&upstream_request));
        let codex_oauth = oauth_identity.is_some();
        let guardian_role = codex_oauth
            .then(|| upstream_request.oauth_guardian_role(&middleware_headers))
            .flatten();
        let guardian_parent = (!state_owner_cross_account
            && matches!(
                guardian_role,
                Some(CodexGuardianRole::Reviewer | CodexGuardianRole::Classifier)
            ))
        .then(|| {
            upstream_request
                .client_metadata()?
                .get("parent_response_id")?
                .as_str()
        })
        .flatten()
        .and_then(|response_id| {
            self.guardian_routing
                .get(&context.session_namespace(), lease.account(), response_id)
                .map(|parent| (response_id.to_owned(), parent))
        });
        let client = self.client_for_request(&context)?;
        let installation_id = client.profile_state().effective_installation_id(
            context.client_api_key_ref(),
            lease.account_id(),
            lease.installation_id(),
        );
        upstream_request.correlation_scope = Some(crate::transport::response_scope(
            context.client_api_key_ref().as_str(),
            lease.account_id().as_str(),
            &installation_id,
        ));
        scope_request_to_account(&mut upstream_request, &installation_id, account_scope);
        // 父响应的可信关联只恢复此字段，不把首次 Guardian 请求的其他账号状态视为可信
        if guardian_role.is_some()
            && let Some(Value::Object(metadata)) =
                upstream_request.body_mut().get_mut("client_metadata")
        {
            metadata.remove("guardian_credits_requested");
            if let Some((response_id, _)) = &guardian_parent {
                metadata.insert(
                    "parent_response_id".to_owned(),
                    Value::String(response_id.clone()),
                );
            } else {
                metadata.remove("parent_response_id");
            }
        }
        if let Some(before) = state_before {
            trace.record_evidence("provider.request.account_scope", serde_json::json!({
                "scope": match account_scope {
                    RequestAccountScope::Same => "same",
                    RequestAccountScope::Different => "different",
                    RequestAccountScope::Unknown => "unknown",
                },
                "explicitStateOwner": has_explicit_state_owner,
                "ownerCrossAccount": state_owner_cross_account,
                "accountSwitch": lease.account_switch(),
                "accountStateReusable": account_scope.can_reuse_account_state(),
                "before": before,
                "after": crate::transport::diagnostics::evidence::request_state(&upstream_request),
            }));
        }
        let location = lease
            .account()
            .request_location()
            .or(context.request_location());
        if codex_oauth {
            if matches!(
                guardian_role,
                Some(CodexGuardianRole::Reviewer | CodexGuardianRole::Classifier)
            ) {
                upstream_request.body_mut().remove("service_tier");
            }
            normalize_selected_codex_downstream_body(
                &mut upstream_request,
                generate.protocol_payload().context(),
                &middleware_headers,
                context.request_id().as_str(),
            );
            apply_codex_request_country(
                upstream_request.body_mut(),
                location,
                context.openai_request_country(),
            );
        } else {
            normalize_responses_api_search_effort(upstream_request.body_mut());
        }
        normalize_selected_responses_input_ids(&mut upstream_request);
        align_structured_location_fields(upstream_request.body_mut(), location);
        let history_thread = crate::request_identity::account_thread_with_headers(
            generate.protocol_payload().body(),
            generate.protocol_payload().context(),
            &middleware_headers,
        );
        // 上游 409 会话失效按根会话标识绑定，优先复用 session-id 亲和键，
        // 避免同一窗口切换 thread-id 时丢失已提交的重置代次
        let session_reset_key = processed
            .session_affinity
            .as_ref()
            .map(CodexSessionAffinity::key)
            .or(session_transport_key.as_ref());
        let outbound_middleware = context.outbound_middleware(
            provider_kind.clone(),
            Some(upstream_model.as_str().to_owned()),
            lease.account_id().clone(),
        );
        let history_attempt = portable_history::HistoryAttempt::prepare(
            &mut upstream_request,
            &context,
            &lease,
            &self.responses_url,
            self.history_exclusions.as_ref(),
            &self.session_reset_state,
            session_reset_key,
            history_thread.as_deref(),
            outbound_middleware.is_some(),
        )
        .await?;
        let session_epoch = history_attempt
            .as_ref()
            .map_or(0, portable_history::HistoryAttempt::session_epoch);
        let requirement = transport_requirement(&upstream_request);
        let http_only = lease.transport() == crate::credential::ResponsesTransport::Http;
        if http_only && requirement.requires_websocket() {
            return Err(provider_error(
                ProviderErrorKind::Unsupported,
                UpstreamSendState::NotSent,
            ));
        }
        let requested_transport = if http_only {
            CodexProviderTransport::HttpOnly
        } else {
            selected_transport(&upstream_request, guardian_role)
        };
        let session_transport_scope = session_transport_key.as_ref().map(|key| {
            self.session_transport_recovery
                .scope(lease.account_id(), key)
        });
        let session_http_fallback = requested_transport == CodexProviderTransport::PreferWebSocket
            && requirement.allows_pre_send_http_fallback()
            && session_transport_scope.as_ref().is_some_and(|scope| {
                self.session_transport_recovery.uses_http(
                    scope,
                    context.attempt_index().get() == 1
                        && context.transport() == AttemptTransport::Default,
                )
            });
        let transport = if requirement.requires_websocket() {
            CodexProviderTransport::PreferWebSocket
        } else if context.transport() == AttemptTransport::Fallback || session_http_fallback {
            CodexProviderTransport::HttpOnly
        } else {
            requested_transport
        };
        if transport == CodexProviderTransport::PreferWebSocket
            && middleware_headers.iter().any(|header| {
                match HeaderValue::from_bytes(header.value()) {
                    Ok(value) => value.to_str().is_err(),
                    Err(_) => true,
                }
            })
        {
            return Err(provider_error(
                ProviderErrorKind::Protocol,
                UpstreamSendState::NotSent,
            ));
        }
        apply_transport(&mut upstream_request, transport);
        let metadata = ProviderCallMetadata::new(
            provider_kind,
            upstream_model.clone(),
            lease.account_id().clone(),
            UpstreamTransport::new(transport_name(transport)).map_err(|_| {
                provider_error(ProviderErrorKind::Protocol, UpstreamSendState::NotSent)
            })?,
        )
        .with_credential_revision(lease.account().revision())
        .with_account_snapshot(Some(
            gateway_core::account::AccountHistorySnapshot::from_account(lease.account()),
        ))
        .with_selection_observation(ProviderSelectionObservation::new(
            account_selection_wait_ms,
            lease.capacity_snapshot(),
        ));
        let response_store = upstream_request.store();
        let session_capture =
            (!continuation_requested || previous_session.is_some()).then(|| OpenAiSessionCapture {
                account_id: lease.account_id().as_str().to_owned(),
                reviewer_model,
                oauth_identity,
                upstream_model: upstream_model.as_str().to_owned(),
                account_model_mapping: context.account_model_override(lease.account_id()).is_some(),
                credential_revision: matches!(
                    lease.authentication(),
                    crate::credential::CodexRuntimeAuthentication::ApiKey(_)
                )
                .then_some(lease.account().revision().get()),
                conversation_id: upstream_request.local_conversation_id.clone(),
                turn_state: upstream_request.turn_state.clone(),
                client_turn_id: upstream_request.client_turn_id.clone(),
                reasoning_effort_override: upstream_request
                    .semantics(
                        previous_session
                            .as_ref()
                            .and_then(|state| state.reasoning_effort_override.as_deref()),
                    )
                    .reasoning_effort_override,
                response_store,
                oversized_http: false,
                continuation_scope: None,
            });
        let allows_account_state_mutation = lease.allows_account_state_mutation();
        let session_transport_key_hash = session_transport_key
            .as_ref()
            .map(|key| key.expose_to_store().chars().take(12).collect());
        let websocket_retry_count = match context.transport() {
            AttemptTransport::Retry(retry_index) => retry_index.get(),
            AttemptTransport::Default | AttemptTransport::Fallback => 0,
        };
        let history_context = context.clone();
        let events = cold_response_stream(ColdResponse {
            installation_id,
            session_epoch,
            client: lease
                .authentication()
                .model_client_for_account(&client, lease.account())
                .map_err(|error| map_client_error(error, UpstreamSendState::NotSent, None).error)?
                .with_routing_affinity(
                    guardian_parent
                        .filter(|_| guardian_role == Some(CodexGuardianRole::Reviewer))
                        .and_then(|(_, parent)| parent.affinity),
                )
                .with_connection_budget(context.connection_budget().clone())
                .with_middleware_headers(middleware_headers)
                .with_outbound_middleware(outbound_middleware)
                .with_account_privacy(
                    context.privacy(),
                    context.cancellation().clone(),
                    lease.account(),
                    processed
                        .session_affinity
                        .as_ref()
                        .map(|affinity| affinity.persistence_hash()),
                ),
            response_origin: self.responses_url.clone(),
            request: upstream_request,
            upstream_model,
            transport_policy: transport,
            context,
            selector: Arc::clone(&self.selector),
            quota: Arc::clone(&self.quota),
            catalog: Arc::clone(&self.catalog),
            lease: Arc::clone(&lease),
            session_transport_scope,
            session_transport_key_hash,
            session_transport_recovery: self.session_transport_recovery.clone(),
            guardian_routing: self.guardian_routing.clone(),
            websocket_retry_count,
            stream_max_retries: self.stream_max_retries,
            session_capture,
        });
        let events = match history_attempt {
            Some(history) => history.wrap(
                events,
                history_context,
                Arc::clone(&self.history_exclusions),
                self.session_reset_state.clone(),
            ),
            None => events,
        };
        let stream = ProviderStream::new(metadata, events, lease);
        Ok(if allows_account_state_mutation {
            stream.with_filtered_account_feedback(
                Arc::clone(&self.account_feedback),
                openai_failure_affects_account_score,
            )
        } else {
            stream
        })
    }
}
