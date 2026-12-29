//! Codex HTTP/SSE/WebSocket 与 Messages HTTP/SSE 上游 transport

mod automatic_context;
pub mod canonical;
pub mod catalog;
pub mod client;
mod client_catalog;
mod client_json;
mod client_live;
mod client_messages;
mod client_stream;
mod client_transcription;
mod client_video;
pub(crate) mod connection;
mod correlation;
mod encoding;
pub(crate) use correlation::{
    replace_body_fragment, response_scope, scope_file_thread, scope_mcp_metadata,
};
pub mod diagnostics;
mod downstream;
mod edits;
pub mod endpoints;
pub mod headers;
mod outbound;
pub mod profile;
pub mod profile_avatar;
pub mod profile_statistics;
mod projection;
pub mod protocol;
pub mod request;
pub mod reset_credits;
mod response_meta;
mod response_stream;
pub(crate) use response_meta::ModelRefreshHint;
pub(crate) use response_stream::ResponseChunk;
pub(crate) mod routing_affinity;
pub(crate) mod session;
pub mod subscription;
pub(crate) use downstream::{
    has_plaintext_reasoning_shape, normalize_responses_api_search_effort,
    normalize_selected_codex_downstream_body, normalize_selected_responses_input_ids,
};
pub(crate) use endpoints::{TRANSCRIBE_PATH, parse_upstream_base_url};
pub mod tls;
pub mod usage;
pub mod websocket;

pub use self::{
    canonical::{CodexCanonicalDecoder, CodexCanonicalError},
    catalog::{
        CodexCatalogCapabilities, CodexCatalogCapabilityEvidence, CodexCatalogLimits,
        CodexCatalogMetadata, CodexCatalogModel, CodexCatalogVisibility, CodexModelCatalogError,
        CodexModelCatalogSnapshot, parse_codex_model_catalog,
    },
    client::{
        CodexAccountSelectionTelemetry, CodexBackendClient, CodexBackendSseStream,
        CodexBackendStreamingResponse, CodexBackendTransport, CodexClientError, CodexClientResult,
        CodexRateLimitUpdates, CodexRequestContext, CodexResponseMetadataUpdates,
        CodexTransportDecision, CodexTransportMetrics, build_reqwest_client,
    },
    client_live::CodexLiveCallResponse,
    diagnostics::{CodexUpstreamDiagnostics, CodexUpstreamSendPhase},
    endpoints::{
        CODEX_ALPHA_SEARCH_PATH, CODEX_IMAGE_EDITS_PATH, CODEX_IMAGE_GENERATIONS_PATH,
        CODEX_REALTIME_CALLS_PATH, CODEX_RESPONSES_PATH, endpoint_url, usage_endpoint_url,
    },
    headers::build_codex_model_headers,
    profile_avatar::{
        CodexProfileAvatar, CodexProfileAvatarFetchError, CodexProfileAvatarStreamError,
    },
    profile_statistics::{
        CodexProfileActivityInsights, CodexProfileDailyUsage, CodexProfileInvocation,
        CodexProfileStatistics, CodexProfileStatisticsSummary,
        MAX_CODEX_PROFILE_STATISTICS_BODY_BYTES,
    },
    request::{CodexRequestEncodeError, encode_generate_request},
    reset_credits::{
        CodexRateLimitResetCredit, CodexRateLimitResetCredits,
        CodexRateLimitResetCreditsConsumeResult, MAX_CODEX_RESET_CREDITS_BODY_BYTES,
    },
    response_meta::{CodexRateLimitObservation, CodexResponseMetadata},
    usage::{
        MAX_CODEX_USAGE_BODY_BYTES, OpenAiBillingUsage, openai_billing_breakdown,
        openai_billing_breakdown_with_override,
    },
    websocket::{
        CodexWebSocketPool, CodexWebSocketPoolConfig, CodexWebSocketPoolKey, WebSocketPoolDecision,
    },
};

pub mod privacy;
