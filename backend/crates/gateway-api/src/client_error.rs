//! 数据面与公共 HTTP 中间件共用的客户端错误合同和重试投影

use axum::{
    Json,
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use gateway_core::error::{GatewayError, GatewayErrorKind};
use serde::Serialize;
use serde_json::{Value, json};

/// 认证边界提供的稳定拒绝原因，不携带认证输入
#[derive(Clone)]
pub(crate) struct AccessRejection(pub &'static str);

/// 执行已交给 Core 观测，HTTP 入口只补充交付边界日志
#[derive(Clone)]
pub(crate) struct ExecutionObserved;

/// OpenAI 风格的协议错误 JSON
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProtocolErrorBody {
    /// 错误对象
    pub error: ProtocolError,
}

/// 不包含请求正文或 prompt 的错误对象
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProtocolError {
    /// OpenAI 错误类别
    #[serde(rename = "type")]
    pub kind: &'static str,
    /// 稳定机器码
    pub code: &'static str,
    /// 安全的可读信息
    pub message: String,
    /// 出错字段；不包含字段值
    #[serde(skip_serializing_if = "Option::is_none")]
    pub param: Option<String>,
}

impl ProtocolErrorBody {
    /// 序列化为 JSON value
    #[must_use]
    pub fn into_value(self) -> Value {
        serde_json::json!({ "error": self.error })
    }
}

/// OpenAI 风格错误响应
pub fn openai_error_response(
    status: StatusCode,
    message: &str,
    error_type: &str,
    code: &str,
) -> (StatusCode, Json<Value>) {
    let status = client_http_error_status(status, Some(code));
    let body = json!({
        "error": {"message": message, "type": error_type, "code": code}
    });
    match capacity_error_for_client(&body) {
        Some(body) => (StatusCode::SERVICE_UNAVAILABLE, Json(body)),
        None => (status, Json(body)),
    }
}

// 加密历史冲突独立于请求语法错误，供下游按冲突状态处理；不修改上游诊断事实
pub(crate) fn client_http_error_status(status: StatusCode, code: Option<&str>) -> StatusCode {
    match code {
        Some("invalid_encrypted_content") => StatusCode::CONFLICT,
        _ => status,
    }
}

/// 无重试提示的容量拒绝及旧版 Codex 限流错误需要可重试投影
/// 仅在交付边界转换，内部仍保留真实上游事实
pub(crate) fn client_error_code(code: &str) -> &str {
    match code {
        "server_is_overloaded" | "slow_down" => "server_error",
        _ => code,
    }
}

pub(crate) fn is_retry_after_header(name: &str) -> bool {
    gateway_protocol::openai::RETRY_AFTER_HEADERS
        .iter()
        .any(|header| name.eq_ignore_ascii_case(header))
}

/// 为 HTTP 错误或流内失败保留原有字段，仅投影客户端需要的重试信号
pub(crate) fn capacity_error_for_client(data: &Value) -> Option<Value> {
    const CODE_PATHS: [&str; 2] = ["/error/code", "/response/error/code"];
    let capacity_code = |value: &Value| {
        value
            .as_str()
            .is_some_and(|code| client_error_code(code) != code)
    };
    if !CODE_PATHS
        .iter()
        .any(|path| data.pointer(path).is_some_and(capacity_code))
    {
        return None;
    }
    let mut projected = data.clone();
    // 容量等待与换号已由网关执行；旧账号的等待提示不能再次阻塞客户端的新一轮路由
    for path in ["/headers", "/error/headers", "/response/error/headers"] {
        if let Some(Value::Object(headers)) = projected.pointer_mut(path) {
            headers.retain(|name, _| !is_retry_after_header(name));
        }
    }
    for path in CODE_PATHS {
        if let Some(code) = projected.pointer_mut(path)
            && capacity_code(code)
        {
            *code = Value::String("server_error".to_owned());
        }
    }
    // WS 包装错误按 HTTP 状态分类；保留 400/429 会使客户端终止重试
    for field in ["status", "status_code"] {
        if let Some(status) = projected.get_mut(field)
            && status.is_number()
        {
            *status = json!(503);
        }
    }
    Some(projected)
}

/// Gateway 错误的 OpenAI HTTP 表达
pub fn gateway_error_response(error: &GatewayError) -> Response {
    let (status, default_type, default_code) = gateway_error_contract(error.kind());
    let status = if error.kind() == GatewayErrorKind::InvalidRequest
        && error.client_error_code() == Some("request_too_large")
    {
        StatusCode::PAYLOAD_TOO_LARGE
    } else {
        status
    };
    let (status, Json(mut body)) = openai_error_response(
        status,
        error.client_message(),
        error.client_error_type().unwrap_or(default_type),
        error.client_error_code().unwrap_or(default_code),
    );
    if let Some(rejection) = error.client_version_rejection() {
        body["error"]["client"] = rejection.client.into();
        body["error"]["current_version"] = json!(rejection.current);
        body["error"]["min_version"] = json!(rejection.minimum);
    }
    let retry_after = apply_quota_retry_advice(error, &mut body["error"])
        .or_else(|| error.retry_after().map(retry_after_seconds));
    let mut response = (status, Json(body)).into_response();
    response.extensions_mut().insert(error.clone());
    if let Some(code) = error.client_access_code() {
        response.extensions_mut().insert(AccessRejection(code));
    }
    if let Some(seconds) = retry_after {
        response
            .headers_mut()
            .insert(axum::http::header::RETRY_AFTER, HeaderValue::from(seconds));
    }
    response
}

/// HTTP 和 WS 共用绝对重置时间及向上取整的剩余秒数
pub(crate) fn apply_quota_retry_advice(error: &GatewayError, detail: &mut Value) -> Option<u64> {
    use std::time::{SystemTime, UNIX_EPOCH};

    let at = error.quota_reset_at()?;
    let delay = at.duration_since(SystemTime::now()).ok()?;
    if delay.is_zero() {
        return None;
    }
    let seconds = retry_after_seconds(delay);
    detail["resets_at"] = at.duration_since(UNIX_EPOCH).ok()?.as_secs().into();
    detail["resets_in_seconds"] = seconds.into();
    Some(seconds)
}

fn retry_after_seconds(delay: std::time::Duration) -> u64 {
    delay
        .as_secs()
        .saturating_add(u64::from(delay.subsec_nanos() > 0))
        .max(1)
}

/// Gateway 错误稳定映射，供 HTTP、SSE 和 WebSocket 共用
#[must_use]
pub const fn gateway_error_contract(
    kind: GatewayErrorKind,
) -> (StatusCode, &'static str, &'static str) {
    match kind {
        GatewayErrorKind::InvalidRequest => (
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid_request",
        ),
        GatewayErrorKind::Unsupported => (
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "unsupported_capability",
        ),
        GatewayErrorKind::Unauthorized => (
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "invalid_api_key",
        ),
        GatewayErrorKind::PolicyDenied => (
            StatusCode::FORBIDDEN,
            "invalid_request_error",
            "policy_denied",
        ),
        GatewayErrorKind::ModelNotFound => (
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "model_not_found",
        ),
        GatewayErrorKind::NoAvailableProvider => (
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "no_available_provider",
        ),
        GatewayErrorKind::AccountCapacityUnavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "account_capacity_unavailable",
        ),
        GatewayErrorKind::ProviderInfrastructureUnavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "provider_infrastructure_unavailable",
        ),
        GatewayErrorKind::MiddlewareCapacityUnavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "middleware_capacity_unavailable",
        ),
        GatewayErrorKind::ConcurrencyQueueFull => (
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            "concurrency_queue_full",
        ),
        GatewayErrorKind::ConcurrencyQueueTimeout => (
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            "concurrency_queue_timeout",
        ),
        GatewayErrorKind::RateLimited => (
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            "rate_limit_exceeded",
        ),
        GatewayErrorKind::UpstreamUnavailable => (
            StatusCode::BAD_GATEWAY,
            "server_error",
            "upstream_unavailable",
        ),
        GatewayErrorKind::MessageTooBig => (
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalid_request_error",
            "message_too_big",
        ),
        GatewayErrorKind::Timeout => (
            StatusCode::GATEWAY_TIMEOUT,
            "server_error",
            "request_timeout",
        ),
        GatewayErrorKind::Cancelled => (
            StatusCode::REQUEST_TIMEOUT,
            "server_error",
            "request_cancelled",
        ),
        GatewayErrorKind::Internal => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "internal_error",
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "internal_error",
        ),
    }
}
