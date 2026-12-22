//! 下游客户端对 Codex Core/Desktop 请求协议的兼容处理
//! 账号身份保护、会话规范化和 HTTP 传输规则由对应职责模块维护

mod body;
mod grok;
mod headers;
mod interrupt;
mod search_history;
mod search_tools;

use gateway_core::engine::middleware::MiddlewareHeader;
use serde_json::{Map, Value};

use super::protocol::responses::CodexResponsesRequest;

pub(crate) use body::{has_plaintext_reasoning_shape, normalize_responses_api_search_effort};
pub(super) use body::{normalize_codex_outbound_input, normalize_codex_request_body};
pub(super) use interrupt::responses_api_interrupt_policy;
pub(super) use search_tools::declares_hosted_search;

pub(crate) fn normalize_selected_codex_downstream_body(
    request: &mut CodexResponsesRequest,
    context: &Map<String, Value>,
    middleware_headers: &[MiddlewareHeader],
    request_id: &str,
) {
    let body = request.body_mut();
    body::normalize_non_codex_request_body(body);
    grok::normalize_request_body(body, context);
    search_history::normalize_search_history(request, middleware_headers, request_id);
}

pub(crate) fn normalize_selected_responses_input_ids(request: &mut CodexResponsesRequest) {
    body::normalize_replayed_responses_input_ids(request.body_mut());
}

pub(super) fn is_non_codex_request_header(name: &str) -> bool {
    headers::is_non_codex_request_header(name) || grok::is_client_header(name)
}
