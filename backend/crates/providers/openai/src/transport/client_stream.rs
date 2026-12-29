//! Codex Responses 流式传输编排、HTTP SSE 解码与 WebSocket 连接复用

use gateway_core::diagnostics::{StreamCapture, TraceContext, diagnostic_json};
use gateway_core::engine::response_control::InFlightInterruptPolicy;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use futures::{StreamExt, TryStreamExt};
use gateway_protocol::openai::{
    CodexGuardianRole, X_OPENAI_MEMGEN_REQUEST_HEADER,
    events::{self, retry_after_seconds_from_body},
    sse::{SseEventDecoder, SseFrame},
};
use reqwest::{
    Response as ReqwestResponse,
    header::{CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderValue, TRANSFER_ENCODING},
};
use tokio_tungstenite::tungstenite::handshake::client::generate_key;

use crate::transport::{
    diagnostics::CodexUpstreamSendPhase,
    endpoints::endpoint_url,
    headers::{core_http_response_headers, websocket_header_pairs},
    protocol::{
        responses::{
            CodexResponsesRequest, HistoryProtocol, TransportRequirement,
            is_replaceable_response_prelude, transport_requirement,
        },
        websocket::{
            websocket_audit_artifact_from_attempt, websocket_connection_limit_failure,
            websocket_payload_audit_snapshot, websocket_response_create_payload_text_with_capacity,
        },
    },
    response_meta,
    response_stream::{ResponseChunk, ResponseStream},
    websocket::{
        CodexWebSocketConnection, CodexWebSocketExchangeError, CodexWebSocketPool,
        CodexWebSocketPoolKey, DEFAULT_FAST_PATH_BUDGET_MS, PreviousResponseUnavailableReason,
        WebSocketFastPath, execute_prepared_response_create_request_stream, post_send_ambiguous,
        prepare_response_create_request_with_pool, websocket_audit_dir,
        write_websocket_audit_artifact_from_env,
    },
};

use super::client::*;
use super::projection::{BodyProjection, WebSocketProjection};

impl CodexBackendClient {
    /// 发送 Responses SSE 请求并返回 live SSE 流（HTTP SSE fallback）
    pub(crate) async fn create_response_stream_http_sse(
        &self,
        upstream_request: &mut CodexResponsesRequest,
        context: CodexRequestContext<'_>,
    ) -> CodexClientResult<CodexBackendStreamingResponse> {
        if let (Some(pool), Some(connection_id)) = (
            &self.websocket_pool,
            upstream_request
                .downstream_websocket_connection_id
                .as_deref(),
        ) {
            pool.release_downstream_connections(connection_id).await;
        }
        let profile = self.profile.snapshot();
        let mut headers = self.request_headers_for_http_response(
            &profile,
            upstream_request,
            context.with_request(upstream_request),
        )?;
        let endpoint = endpoint_url(&self.base_url, self.protocol.responses_path());
        if let Some(affinity) = &self.routing_affinity {
            affinity.apply(&endpoint, &mut headers);
        }
        // Guardian 专用 HTTP 客户端使用默认 ResponsesOptions，普通 OAuth 及主审流使用 zstd
        let compress = self.protocol == OpenAiUpstreamProtocol::Codex
            && !upstream_request
                .oauth_guardian_role(&self.middleware_headers)
                .is_some_and(CodexGuardianRole::uses_sampler_transport);
        if compress {
            headers.insert(CONTENT_ENCODING, HeaderValue::from_static("zstd"));
        }
        // 在异步压缩与发送前归还借用字段，重试只读取原始请求
        let (body, trace) = {
            let mut projection = BodyProjection::new(upstream_request);
            // 下游非流式响应由 API 层收集，Codex 上游始终要求 SSE
            projection.body["stream"] = serde_json::Value::Bool(true);
            profile.apply_response_identity(&mut projection.body);
            let scope = projection
                .original
                .correlation_scope
                .as_deref()
                .or(context.installation_id);
            super::correlation::scope_request(
                &mut projection.body,
                &mut headers,
                scope,
                context.session_epoch,
                projection.original.account_switch.is_some(),
                (self.protocol == OpenAiUpstreamProtocol::Codex)
                    .then_some(projection.original.guardian_role)
                    .flatten(),
            );
            self.apply_privacy(
                &mut projection.body,
                &mut headers,
                Some(&mut projection.restore_privacy),
            )?;
            // 上下文和隐私规则可能移除再写入同名头，在最后一次改写后恢复 Core 顺序
            if self.uses_core_response_header_order(&profile) {
                headers = core_http_response_headers(&headers);
            }
            if self.protocol == OpenAiUpstreamProtocol::Codex
                && let Some(body) = projection.body.as_object_mut()
            {
                crate::transport::downstream::normalize_codex_outbound_input(
                    body,
                    &mut projection.input_edits,
                );
            }
            let trace = context
                .trace
                .cloned()
                .unwrap_or_default()
                .exchange("http_sse");
            let capacity = projection.body.as_object().map_or(0, |body| {
                super::diagnostics::evidence::record_outbound(
                    &trace,
                    if self.outbound_middleware.is_some() {
                        "provider.request.native"
                    } else {
                        "provider.request.outbound"
                    },
                    body,
                    "http_sse",
                    &headers,
                    projection.original.input_evidence.as_deref(),
                )
            });
            let encoded = encode_json_body(&projection.body, capacity)
                .map_err(CodexClientError::RequestBodyEncode)?;
            (encoded, trace)
        };
        let body = if compress {
            zstd::stream::encode_all(std::io::Cursor::new(body), 3)
                .map_err(CodexClientError::RequestCompression)?
        } else {
            body
        };
        let outbound = self
            .prepare_http_request(endpoint, headers, body.into())
            .await?;
        trace.headers(
            "upstream.request.headers",
            serde_json::json!({"method": outbound.method().as_str(), "transport": "http_sse"}),
            outbound
                .headers()
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_bytes())),
        );
        super::diagnostics::request::capture_body(&trace, &outbound).await;
        let client = self.http_opening_client()?;
        let headers_started_at = Instant::now();
        // 成功响应头结束建立期限，不能让 reqwest 的总超时截断持续输出的 SSE
        let deadline = tokio::time::Instant::now() + UPSTREAM_STREAM_IDLE_TIMEOUT;
        let response =
            tokio::time::timeout_at(deadline, super::encoding::execute(&client, outbound))
                .await
                .map_err(|source| CodexClientError::StreamSetupTimeout {
                    timeout: UPSTREAM_STREAM_IDLE_TIMEOUT,
                    source,
                    headers: None,
                })??;
        let upstream_headers_ms = elapsed_duration_millis(headers_started_at.elapsed());
        let http_version = http_version_name(response.version()).to_string();
        let status = response.status();
        trace.headers(
            "upstream.response.headers",
            serde_json::json!({
                "status": status.as_u16(), "httpVersion": http_version,
                "headersMs": upstream_headers_ms,
            }),
            response
                .headers()
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_bytes())),
        );
        let diagnostics = response_meta::diagnostics(Some(status.as_u16()), response.headers())
            .with_response_origin(Some(response.url().clone()));
        let turn_state = response_meta::turn_state(response.headers());
        let set_cookie_headers = response_meta::set_cookie_headers(response.headers());
        let rate_limit_headers = response_meta::rate_limit_headers(response.headers());
        let response_metadata = response_meta::response_metadata(response.headers());
        let retry_after_seconds = retry_after_seconds(response.headers(), None);
        let transport_metrics = CodexTransportMetrics {
            upstream_headers_ms: Some(upstream_headers_ms),
            http_version: Some(http_version),
            ..CodexTransportMetrics::default()
        };

        if !status.is_success() {
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .map(|value| value.as_bytes().to_vec());
            let raw_body =
                match tokio::time::timeout_at(deadline, read_error_response_body(response)).await {
                    Ok(Ok(body)) => body,
                    Ok(Err(source)) => {
                        return Err(CodexClientError::ErrorBodyRead {
                            source,
                            status,
                            diagnostics: Box::new(diagnostics),
                            transport: CodexBackendTransport::HttpSse,
                            transport_metrics: Box::new(transport_metrics),
                        });
                    }
                    Err(source) => {
                        return Err(CodexClientError::StreamSetupTimeout {
                            timeout: UPSTREAM_STREAM_IDLE_TIMEOUT,
                            source,
                            headers: Some(Box::new(CodexStreamSetupHeaders {
                                diagnostics,
                                response_metadata,
                                transport_metrics,
                            })),
                        });
                    }
                };
            trace.capture("upstream.error.body", &raw_body);
            let body = String::from_utf8_lossy(&raw_body).into_owned();
            let retry_after_seconds =
                retry_after_seconds.or_else(|| retry_after_seconds_from_body(&body));
            return Err(CodexClientError::Upstream {
                status,
                body,
                client_response: Some(Box::new(CodexClientVisibleUpstreamResponse::new(
                    status,
                    content_type,
                    response_metadata.client_headers,
                    raw_body,
                ))),
                retry_after_seconds,
                diagnostics: Box::new(diagnostics),
                set_cookie_headers,
                rate_limit_headers,
                transport: CodexBackendTransport::HttpSse,
                transport_metrics: Box::new(transport_metrics),
                send_phase: CodexUpstreamSendPhase::AfterPayload,
            });
        }

        let rate_limit_updates = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let final_chunk = response
            .headers()
            .get(TRANSFER_ENCODING)
            .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"chunked"))
            .then(HttpFinalChunk::default);
        Ok(CodexBackendStreamingResponse {
            automatic_continuation: false,
            routing_affinity: None,
            body: observe_http_sse_rate_limits(
                http_sse_stream(response, trace, final_chunk.clone()),
                Arc::clone(&rate_limit_updates),
            ),
            final_chunk,
            transport: CodexBackendTransport::HttpSse,
            websocket_connection_id: None,
            turn_state,
            set_cookie_headers,
            rate_limit_headers,
            rate_limit_updates: Some(rate_limit_updates),
            response_metadata_updates: None,
            websocket_pool_decision: None,
            diagnostics,
            response_metadata,
            transport_metrics,
            connection_local_continuation: false,
        })
    }

    pub async fn create_response_stream_with_pool_account(
        &self,
        request: &mut CodexResponsesRequest,
        context: CodexRequestContext<'_>,
        pool_account_id: Option<&str>,
    ) -> CodexClientResult<CodexBackendStreamingResponse> {
        let prepared = self
            .prepare_response_transport_with_pool_account(request, context, pool_account_id)
            .await?;
        self.create_response_stream_with_prepared(request, context, prepared)
            .await
    }

    /// 在发送 payload 前完成 transport 选择和可取消的 WebSocket opening
    #[doc(hidden)]
    pub(crate) async fn prepare_response_transport_with_pool_account(
        &self,
        request: &mut CodexResponsesRequest,
        context: CodexRequestContext<'_>,
        pool_account_id: Option<&str>,
    ) -> CodexClientResult<PreparedResponseTransport> {
        let requirement = transport_requirement(request);
        context.trace.cloned().unwrap_or_default().record(
            "transport.preparing",
            serde_json::json!({
                "requirement": requirement.as_str(),
            }),
        );
        if requirement == TransportRequirement::HttpRequired {
            return Ok(PreparedResponseTransport {
                requirement,
                route: PreparedResponseRoute::Http,
                metrics: CodexTransportMetrics {
                    decision: Some(CodexTransportDecision::HttpRequired),
                    ..CodexTransportMetrics::default()
                },
            });
        }

        let initial_start_ms = now_unix_timestamp_millis().to_string();
        let WebSocketProjection {
            projection,
            frame: websocket_request,
        } = &mut WebSocketProjection::new(request);
        let request = &*projection.original;
        let context = context.with_request(request);
        project_websocket_request(websocket_request, &initial_start_ms);
        let profile = self.profile.snapshot();
        let mut headers =
            self.request_headers_for_websocket_response(&profile, websocket_request, context)?;
        if let Some(affinity) = &self.routing_affinity {
            affinity.apply(
                &endpoint_url(&self.base_url, self.protocol.responses_path()),
                &mut headers,
            );
        }
        let mut body = serde_json::Value::Object(std::mem::take(websocket_request.body_mut()));
        profile.apply_response_identity(&mut body);
        let privacy_digest = self
            .privacy
            .as_ref()
            .and_then(|(policy, _, _)| policy.websocket_history_configuration_digest());
        let can_reduce_history = self.protocol == OpenAiUpstreamProtocol::Codex
            && self.outbound_middleware.is_none()
            && (self.privacy.is_none() || privacy_digest.is_some())
            && requirement == TransportRequirement::NewChain
            && (request.stream() || request.history_protocol == HistoryProtocol::Chat)
            && request.client_api_key_id.is_some()
            && !request.websocket_frame
            && request.downstream_websocket_connection_id.is_none();
        let switched = request.account_switch.as_ref();
        let keep_git_history = can_reduce_history
            && switched.is_some()
            && context.installation_id.is_some()
            && super::correlation::has_git_context(&body);
        let scope = request
            .correlation_scope
            .as_deref()
            .or(context.installation_id);
        super::correlation::scope_request(
            &mut body,
            &mut headers,
            scope,
            context.session_epoch,
            switched.is_some() && !keep_git_history,
            (self.protocol == OpenAiUpstreamProtocol::Codex)
                .then_some(request.guardian_role)
                .flatten(),
        );
        let original_headers = self.privacy.as_ref().map(|_| headers.clone());
        let mut match_headers = None;
        if let (Some(switch), Some(installation_id)) = (switched, scope)
            && can_reduce_history
            && !switch.turn_ids.is_empty()
        {
            let mut local = headers.clone();
            super::correlation::restore_turn_ids(
                &mut local,
                switch,
                installation_id,
                context.session_epoch,
            );
            match_headers = Some(local);
        }
        let needs_projection =
            keep_git_history || (match_headers.is_some() && self.privacy.is_some());
        let mut history = needs_projection.then(|| body.clone());
        if keep_git_history {
            super::correlation::omit_git_session_ids(&mut body);
        }
        let privacy_result = self.apply_privacy(
            &mut body,
            &mut headers,
            Some(&mut projection.restore_privacy),
        );
        if privacy_result.is_ok()
            && let (Some(history_body), Some(original)) = (&mut history, original_headers.as_ref())
        {
            // 保留实际出站的清理顺序；其他改写不一致时放弃记录，避免误用匹配结果
            let local = match_headers.get_or_insert_with(|| original.clone());
            let applied = self.apply_privacy(history_body, local, None);
            let compatible = applied.is_ok()
                && local.iter().chain(headers.iter()).all(|(name, _)| {
                    name == "x-codex-turn-metadata" || local.get_all(name) == headers.get_all(name)
                })
                && if keep_git_history {
                    let mut wire = history_body.clone();
                    super::correlation::omit_git_session_ids(&mut wire);
                    wire == body
                } else {
                    *history_body == body
                };
            if !compatible {
                history = None;
                match_headers = None;
            }
        }
        // 即使拒绝请求，也先归还借用的正文供投影撤销改写
        let serde_json::Value::Object(fields) = body else {
            if let Some(restore) = projection.restore_privacy.take() {
                restore(&mut body);
                if let serde_json::Value::Object(fields) = body {
                    *websocket_request.body_mut() = fields;
                }
            }
            privacy_result?;
            return Err(CodexClientError::Privacy(
                gateway_core::settings::privacy::PrivacyError {
                    rule_index: 0,
                    reason: "WS 请求正文必须是对象",
                },
            ));
        };
        *websocket_request.body_mut() = fields;
        privacy_result?;
        let trace = context.trace.cloned().unwrap_or_default();
        let record_body = |stage, request: &CodexResponsesRequest| {
            super::diagnostics::evidence::record_outbound(
                &trace,
                stage,
                request.body(),
                "websocket",
                &headers,
                request.input_evidence.as_deref(),
            )
        };
        let mut prepare_input = |frame: &mut CodexResponsesRequest| {
            if self.protocol == OpenAiUpstreamProtocol::Codex {
                crate::transport::downstream::normalize_codex_outbound_input(
                    frame.body_mut(),
                    &mut projection.input_edits,
                );
            }
        };
        if self.outbound_middleware.is_some() {
            prepare_input(websocket_request);
            let _ = record_body("provider.request.native", websocket_request);
        }
        let mut opening = CodexWebSocketConnection::response_create_opening_for_path(
            &self.base_url,
            self.protocol.responses_path(),
            &generate_key(),
            websocket_header_pairs(&headers, self.uses_core_response_header_order(&profile)),
            websocket_request,
        );
        opening.connection.outbound_proxy = self.outbound_proxy.clone();
        opening.connection.connection_budget = self.connection_budget.clone();
        let (plugin_payload, outbound_profile) = self
            .prepare_websocket_request(&mut opening.connection, websocket_request)
            .await?;
        context.trace.cloned().unwrap_or_default().headers(
            "upstream.request.headers",
            serde_json::json!({"transport": "websocket", "phase": "prepared_opening"}),
            opening
                .connection
                .headers()
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_bytes())),
        );
        let mut connection_profile = websocket_connection_profile(
            &headers,
            &self.middleware_headers,
            original_headers.as_ref(),
            can_reduce_history,
        );
        if can_reduce_history && let Some(digest) = privacy_digest {
            connection_profile.push('\0');
            connection_profile.push_str(&hex::encode(digest));
        }
        if can_reduce_history {
            use sha2::Digest;
            for value in match_headers
                .as_ref()
                .unwrap_or(&headers)
                .get_all("x-codex-turn-metadata")
            {
                connection_profile.push('\0');
                let metadata = super::correlation::turn_metadata_profile(value);
                let value = metadata
                    .as_ref()
                    .map_or_else(|| value.as_bytes(), |metadata| metadata.as_bytes());
                connection_profile.push_str(&hex::encode(sha2::Sha256::digest(value)));
            }
        }
        if let Some(profile) = outbound_profile {
            connection_profile.push('\0');
            connection_profile.push_str(&profile);
        }
        let pool_key = self.websocket_pool_key(
            request,
            context,
            pool_account_id,
            &connection_profile,
            opening.connection.headers(),
        );
        let pool_log_context = pool_key.as_ref().map(WebSocketPoolLogContext::from_key);
        let downstream_cancellation = context.response_control.and_then(
            gateway_core::engine::response_control::ResponseControl::connection_cancellation,
        );
        if pool_key.is_none()
            && let (Some(pool), Some(connection_id)) = (
                &self.websocket_pool,
                request.downstream_websocket_connection_id.as_deref(),
            )
        {
            pool.release_downstream_connections(connection_id).await;
        }
        let pool = self
            .websocket_pool
            .as_deref()
            .map(|pool| (pool, pool_key, downstream_cancellation));
        let fast_path_budget = match requirement {
            TransportRequirement::PersistedContinuation | TransportRequirement::NewChain => {
                Some(self.websocket_pool.as_deref().map_or(
                    Duration::from_millis(DEFAULT_FAST_PATH_BUDGET_MS),
                    CodexWebSocketPool::fast_path_budget,
                ))
            }
            TransportRequirement::ExplicitWebSocketWarmup
            | TransportRequirement::WebSocketNewChain
            | TransportRequirement::ExactWebSocketContinuation
            | TransportRequirement::ExternalUnknown => None,
            TransportRequirement::HttpRequired => None,
        };
        let prepare_started_at = Instant::now();
        let opening_origin_key = self.outbound_middleware.as_ref().map(|_| {
            format!(
                "{}\0{}",
                websocket_origin_key(
                    &opening
                        .connection
                        .endpoint()
                        .replacen("wss://", "https://", 1)
                        .replacen("ws://", "http://", 1)
                ),
                self.egress_key
            )
        });
        let mut prepared = prepare_response_create_request_with_pool(
            &opening,
            pool,
            &self.websocket_origin_breaker,
            opening_origin_key
                .as_deref()
                .unwrap_or(&self.websocket_origin_key),
            fast_path_budget,
            requirement.requires_websocket(),
            (can_reduce_history && switched.is_none()).then_some(&*websocket_request),
        )
        .await;
        if let Ok(WebSocketFastPath::Ready(socket)) = &mut prepared {
            if let Some(switched) = switched.filter(|_| can_reduce_history) {
                // 换号首包始终全量重放，即使目标账号已有同会话的空闲连接
                socket.prepare_http_history(None, &mut projection.prefix);
                if !needs_projection || history.is_some() {
                    let wire_body = history.and_then(|body| match body {
                        serde_json::Value::Object(body) => {
                            Some(std::mem::replace(websocket_request.body_mut(), body))
                        }
                        _ => None,
                    });
                    websocket_request
                        .client_session_id
                        .clone_from(&switched.session_id);
                    websocket_request
                        .client_thread_id
                        .clone_from(&switched.thread_id);
                    socket.prepare_http_history(Some(websocket_request), &mut projection.prefix);
                    websocket_request.client_session_id = None;
                    websocket_request.client_thread_id = None;
                    if let Some(wire_body) = wire_body {
                        *websocket_request.body_mut() = wire_body;
                    }
                }
            } else {
                socket.prepare_http_history(
                    can_reduce_history.then_some(websocket_request),
                    &mut projection.prefix,
                );
            }
        }
        if self.outbound_middleware.is_none() {
            prepare_input(websocket_request);
        }
        // 审计未启用时跳过 artifact 构造：payload 快照会深拷贝整个请求 body，
        // 且位于首字节前的关键路径上
        if websocket_audit_dir().is_some() {
            let artifact = websocket_audit_artifact_from_attempt(
                request,
                opening.connection.opening_audit_snapshot(),
                // 插件准备后只由受控 wire capture 记录实际正文，不把原生 JSON 冒充最终帧
                self.outbound_middleware
                    .is_none()
                    .then(|| websocket_payload_audit_snapshot(websocket_request)),
            );
            if let Err(error) =
                write_websocket_audit_artifact_from_env(&artifact, self.timezone).await
            {
                tracing::warn!(error = %error, "Failed to write Codex WebSocket audit artifact");
            }
        }
        let prepared = match prepared {
            Ok(WebSocketFastPath::Ready(prepared)) => prepared,
            Ok(WebSocketFastPath::Missed) => {
                let decision = CodexTransportDecision::Http2WebSocketBudgetExhausted;
                let wait_ms = elapsed_duration_millis(prepare_started_at.elapsed());
                context.trace.cloned().unwrap_or_default().record(
                    "transport.fallback",
                    serde_json::json!({
                        "to": "http_sse", "reason": "websocket_fast_path_budget",
                        "requirement": requirement.as_str(), "decision": decision.as_str(),
                        "waitMs": wait_ms, "preconnectContinues": pool_log_context.is_some(),
                    }),
                );
                return Ok(PreparedResponseTransport {
                    requirement,
                    route: PreparedResponseRoute::Http,
                    metrics: CodexTransportMetrics {
                        decision: Some(decision),
                        ws_connect_ms: None,
                        transport_decision_wait_ms: Some(wait_ms),
                        ..CodexTransportMetrics::default()
                    },
                });
            }
            Err(error)
                if requirement.allows_pre_send_http_fallback()
                    && let Some(decision) = local_http_fallback_decision(&error) =>
            {
                let wait_ms = elapsed_duration_millis(prepare_started_at.elapsed());
                context.trace.cloned().unwrap_or_default().record(
                    "transport.fallback", serde_json::json!({
                        "to": "http_sse", "reason": "websocket_pre_send_failure",
                        "requirement": requirement.as_str(), "decision": decision.as_str(),
                        "waitMs": wait_ms,
                        "detail": diagnostic_json(&serde_json::json!({"message": error.to_string()})),
                    }),
                );
                return Ok(PreparedResponseTransport {
                    requirement,
                    route: PreparedResponseRoute::Http,
                    metrics: CodexTransportMetrics {
                        decision: Some(decision),
                        ws_connect_ms: None,
                        transport_decision_wait_ms: Some(wait_ms),
                        ..CodexTransportMetrics::default()
                    },
                });
            }
            Err(error) => return Err(websocket_exchange_error_to_client_error(error)),
        };
        let payload = match plugin_payload {
            Some(payload) => payload,
            None => {
                // 握手或租用完成后才标记发送时间。隐私规则移除或改写过的字段保持其最终值
                if let Some(stamp) = websocket_request
                    .body_mut()
                    .get_mut("client_metadata")
                    .and_then(|metadata| {
                        metadata.get_mut(X_CODEX_WS_STREAM_REQUEST_START_MS_CLIENT_METADATA_KEY)
                    })
                    && stamp.as_str() == Some(initial_start_ms.as_str())
                {
                    *stamp = serde_json::Value::String(now_unix_timestamp_millis().to_string());
                }
                let capacity = record_body("provider.request.outbound", websocket_request);
                match websocket_response_create_payload_text_with_capacity(
                    websocket_request,
                    capacity,
                ) {
                    Ok(payload) => payload.into(),
                    Err(error) => {
                        prepared.discard().await;
                        return Err(CodexClientError::WebSocketEncode(error));
                    }
                }
            }
        };
        let websocket_create = opening.with_payload(payload);
        // 按最终出站帧的 UTF-8 字节数判断，握手上限只属于当前物理连接
        if let Some(limit) = prepared.max_message_bytes()
            && websocket_create.payload_text().len() > limit
        {
            let metrics = CodexTransportMetrics {
                decision: Some(CodexTransportDecision::Http2WebSocketMessageTooLarge),
                ws_connect_ms: prepared.connect_elapsed().map(elapsed_duration_millis),
                transport_decision_wait_ms: Some(elapsed_duration_millis(
                    prepared.decision_wait_elapsed(),
                )),
                ..CodexTransportMetrics::default()
            };
            prepared.discard().await;
            check_oversized_websocket_fallback(
                requirement,
                CodexWebSocketExchangeError::MessageTooLarge,
            )?;
            context.trace.cloned().unwrap_or_default().record(
                "transport.fallback",
                serde_json::json!({
                    "to": "http_sse", "reason": "websocket_message_too_large",
                    "requirement": requirement.as_str(), "limitBytes": limit,
                    "payloadBytes": websocket_create.payload_text().len(),
                }),
            );
            return Ok(PreparedResponseTransport {
                requirement,
                route: PreparedResponseRoute::Http,
                metrics,
            });
        }
        let decision = websocket_success_decision(requirement, &prepared);
        context.trace.cloned().unwrap_or_default().record(
            "transport.prepared",
            serde_json::json!({
                "decision": decision.as_str(),
                "requirement": requirement.as_str(),
                "connectMs": prepared.connect_elapsed().map(elapsed_duration_millis),
                "waitMs": elapsed_duration_millis(prepared.decision_wait_elapsed()),
            }),
        );
        let metrics = CodexTransportMetrics {
            decision: Some(decision),
            ws_connect_ms: prepared.connect_elapsed().map(elapsed_duration_millis),
            transport_decision_wait_ms: Some(elapsed_duration_millis(
                prepared.decision_wait_elapsed(),
            )),
            upstream_headers_ms: prepared.connect_elapsed().map(elapsed_duration_millis),
            first_event_ms: None,
            http_version: Some("HTTP/1.1".to_string()),
        };
        log_websocket_pool_decision(
            context,
            pool_account_id,
            pool_log_context.as_ref(),
            prepared.pool_decision(),
        );
        let automatic_continuation = projection.original.previous_response_id().is_none()
            && websocket_request.previous_response_id().is_some();
        Ok(PreparedResponseTransport {
            requirement,
            route: PreparedResponseRoute::WebSocket(Box::new(PreparedWebSocketRoute {
                automatic_continuation,
                request: websocket_create,
                prepared,
            })),
            metrics,
        })
    }

    async fn http_stream_with_metrics(
        &self,
        request: &mut CodexResponsesRequest,
        context: CodexRequestContext<'_>,
        metrics: CodexTransportMetrics,
    ) -> CodexClientResult<CodexBackendStreamingResponse> {
        let mut response = self
            .create_response_stream_http_sse(request, context)
            .await?;
        merge_preparation_metrics(&mut response.transport_metrics, metrics);
        Ok(response)
    }

    #[doc(hidden)]
    pub(crate) async fn create_response_stream_with_prepared(
        &self,
        request: &mut CodexResponsesRequest,
        context: CodexRequestContext<'_>,
        prepared: PreparedResponseTransport,
    ) -> CodexClientResult<CodexBackendStreamingResponse> {
        let PreparedResponseTransport {
            requirement,
            route,
            metrics,
        } = prepared;
        context.trace.cloned().unwrap_or_default().record(
            "transport.selected",
            serde_json::json!({
                "decision": metrics.decision.map(|decision| decision.as_str()),
                "requirement": requirement.as_str(), "waitMs": metrics.transport_decision_wait_ms,
            }),
        );
        match route {
            PreparedResponseRoute::Http => {
                self.http_stream_with_metrics(request, context, metrics)
                    .await
            }
            PreparedResponseRoute::WebSocket(route) => {
                let PreparedWebSocketRoute {
                    automatic_continuation,
                    request: websocket_request,
                    prepared,
                } = *route;
                let control = context.response_control.map(|control| {
                    let policy = match self.protocol {
                        OpenAiUpstreamProtocol::ResponsesApi => {
                            crate::transport::downstream::responses_api_interrupt_policy(
                                websocket_request.connection().endpoint(),
                            )
                        }
                        _ => InFlightInterruptPolicy::Forward,
                    };
                    (control, policy)
                });
                let payload_bytes = websocket_request.payload_text().len();
                let exchange = execute_prepared_response_create_request_stream(
                    websocket_request,
                    request.generate(),
                    prepared,
                    requirement.allows_pre_send_http_fallback(),
                    control,
                    context
                        .trace
                        .cloned()
                        .unwrap_or_default()
                        .exchange("websocket"),
                )
                .await;
                let exchange = match exchange {
                    Err(error) if error.message_too_big_close() => {
                        // 上游已回复本次上传，HTTP 恢复不再占用发送前的建连窗口
                        if let Some(budget) = &self.connection_budget {
                            budget.complete();
                        }
                        check_oversized_websocket_fallback(requirement, error)?;
                        context.trace.cloned().unwrap_or_default().record(
                            "transport.fallback", serde_json::json!({
                                "to": "http_sse", "reason": "websocket_message_too_large", "closeCode": 1009,
                                "requirement": requirement.as_str(), "payloadBytes": payload_bytes,
                            }),
                        );
                        let mut metrics = metrics;
                        metrics.decision =
                            Some(CodexTransportDecision::Http2WebSocketMessageTooLarge);
                        return self
                            .http_stream_with_metrics(request, context, metrics)
                            .await;
                    }
                    Err(error)
                        if error.is_empty_close()
                            && requirement.allows_pre_send_http_fallback() =>
                    {
                        // 分片大包上传中途收到上游无码 Close，跳过重复 WS 重试直接转 HTTP SSE
                        if let Some(budget) = &self.connection_budget {
                            budget.complete();
                        }
                        context.trace.cloned().unwrap_or_default().record(
                            "transport.fallback",
                            serde_json::json!({
                                "to": "http_sse",
                                "reason": "websocket_upload_interrupted_close",
                                "closeCode": serde_json::Value::Null,
                                "requirement": requirement.as_str(),
                                "payloadBytes": payload_bytes,
                            }),
                        );
                        let mut metrics = metrics;
                        metrics.decision =
                            Some(CodexTransportDecision::Http2WebSocketMessageTooLarge);
                        return self
                            .http_stream_with_metrics(request, context, metrics)
                            .await;
                    }
                    result => result.map_err(websocket_exchange_error_to_client_error)?,
                };
                // 只在帧离开有界队列后恢复大帧 JSON，寿命判定与后续计费共用解析结果
                let mut boundary_reached = !requirement.allows_connection_restart();
                let body = exchange.body.into_chunks().map(move |frame| {
                    let mut frame = frame?;
                    frame.restore_large_json();
                    if !boundary_reached {
                        let ResponseChunk::WebSocket(raw, Some(value)) = &frame else {
                            boundary_reached = true;
                            return Ok(frame);
                        };
                        boundary_reached = !value
                            .get("type")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|kind| is_replaceable_response_prelude(kind, value));
                        if boundary_reached
                            && let Some(failure) = websocket_connection_limit_failure(raw, value)
                        {
                            return Err(CodexWebSocketExchangeError::ConnectionLimitReached(
                                Box::new(failure),
                            ));
                        }
                    }
                    Ok(frame)
                });
                Ok(CodexBackendStreamingResponse {
                    automatic_continuation,
                    final_chunk: None,
                    routing_affinity: (self.protocol == OpenAiUpstreamProtocol::Codex)
                        .then_some(exchange.routing_affinity)
                        .flatten(),
                    body: ResponseStream::new(
                        body.map_err(|error| match error {
                            error @ CodexWebSocketExchangeError::ConnectionLimitReached(_) => error,
                            error => post_send_ambiguous(error),
                        })
                        .map_err(websocket_exchange_error_to_client_error),
                    ),
                    transport: CodexBackendTransport::WebSocket,
                    websocket_connection_id: Some(exchange.websocket_connection_id),
                    turn_state: exchange.turn_state,
                    set_cookie_headers: exchange.set_cookie_headers,
                    rate_limit_headers: exchange.rate_limit_headers,
                    rate_limit_updates: Some(exchange.rate_limit_updates),
                    response_metadata_updates: Some(exchange.response_metadata_updates),
                    websocket_pool_decision: exchange.pool_decision,
                    diagnostics: exchange.diagnostics,
                    response_metadata: exchange.response_metadata,
                    transport_metrics: metrics,
                    connection_local_continuation: exchange.connection_local_continuation,
                })
            }
        }
    }

    fn websocket_pool_key(
        &self,
        request: &CodexResponsesRequest,
        context: CodexRequestContext<'_>,
        pool_account_id: Option<&str>,
        connection_profile: &str,
        opening_headers: &[(String, String)],
    ) -> Option<CodexWebSocketPoolKey> {
        let account_id = pool_account_id.or(context.account_id)?;
        let conversation_id = request
            .local_conversation_id
            .as_deref()
            .or(request.previous_response_id())?;
        // 重置会话代次后必须隔离 WS 连接池键，避免复用绑定旧会话的上游连接
        let scoped_conversation = if context.session_epoch > 0 {
            std::borrow::Cow::Owned(format!("{conversation_id}:epoch:{}", context.session_epoch))
        } else {
            std::borrow::Cow::Borrowed(conversation_id)
        };
        let mut key =
            CodexWebSocketPoolKey::new(&self.base_url, account_id, scoped_conversation.as_ref())
                .with_egress_key(&self.egress_key)
                .with_outbound_proxy(self.outbound_proxy.as_ref())
                .with_connection_profile(connection_profile)
                .with_fedramp_routing(self.fedramp_routing)
                .with_response_exclusions(opening_headers)
                .with_installation_id(context.installation_id);
        key = key.with_routing_affinity(self.routing_affinity.as_ref().map(|pin| pin.id()));
        if let Some(connection_id) = request.downstream_websocket_connection_id.as_deref() {
            key = key.with_downstream_connection_id(connection_id);
        }
        Some(key)
    }
}

fn check_oversized_websocket_fallback(
    requirement: TransportRequirement,
    cause: CodexWebSocketExchangeError,
) -> CodexClientResult<()> {
    let error = match requirement {
        TransportRequirement::ExactWebSocketContinuation => {
            CodexWebSocketExchangeError::ContinuationUnavailable {
                reason: PreviousResponseUnavailableReason::PayloadTooLarge,
                source: cause.message_too_big_close().then(|| Box::new(cause)),
            }
        }
        TransportRequirement::ExplicitWebSocketWarmup => cause,
        TransportRequirement::HttpRequired
        | TransportRequirement::WebSocketNewChain
        | TransportRequirement::PersistedContinuation
        | TransportRequirement::ExternalUnknown
        | TransportRequirement::NewChain => return Ok(()),
    };
    Err(websocket_exchange_error_to_client_error(error))
}

fn websocket_connection_profile(
    headers: &HeaderMap,
    middleware_headers: &[gateway_core::engine::middleware::MiddlewareHeader],
    original_headers: Option<&HeaderMap>,
    profile_turn_metadata_separately: bool,
) -> String {
    let mut profile = [
        "originator",
        "user-agent",
        "version",
        X_OPENAI_MEMGEN_REQUEST_HEADER,
        "x-codex-guardian",
        "x-openai-internal-codex-residency",
        "x-openai-fedramp",
        "x-openai-account-routing-override",
    ]
    .map(|name| {
        // 空字符串也是显式配置，必须与未发送的请求头区分
        headers
            .get_all(name)
            .iter()
            .map(|value| format!("{name}:{}", hex::encode(value.as_bytes())))
            .collect::<Vec<_>>()
            .join("\0")
    })
    .join("\0");
    if !middleware_headers.is_empty() {
        use sha2::{Digest, Sha256};

        let mut digest = Sha256::new();
        for header in middleware_headers {
            digest.update(header.name().len().to_le_bytes());
            digest.update(header.name().as_bytes());
            digest.update(header.value().len().to_le_bytes());
            digest.update(header.value());
        }
        profile.push('\0');
        profile.push_str(&hex::encode(digest.finalize()));
    }
    if let Some(original) = original_headers {
        use sha2::{Digest, Sha256};
        let names: std::collections::BTreeSet<_> = original
            .keys()
            .chain(headers.keys())
            .map(|name| name.as_str())
            .collect();
        let mut digest = Sha256::new();
        let mut changed = false;
        for name in names {
            if profile_turn_metadata_separately && name == "x-codex-turn-metadata" {
                continue;
            }
            if original
                .get_all(name)
                .iter()
                .eq(headers.get_all(name).iter())
            {
                continue;
            }
            changed = true;
            digest.update(name.len().to_le_bytes());
            digest.update(name.as_bytes());
            digest.update(headers.get_all(name).iter().count().to_le_bytes());
            for value in headers.get_all(name) {
                digest.update(value.len().to_le_bytes());
                digest.update(value.as_bytes());
            }
        }
        // 改写后的握手头必须参与池身份，避免复用仍携带旧隐私值的连接
        if changed {
            profile.push('\0');
            profile.push_str(&hex::encode(digest.finalize()));
        }
    }
    profile
}

/// HTTP 正文共用逐块空闲上限；抓取与协议观测由各自调用方执行
pub(super) fn is_event_stream(value: &str) -> bool {
    value
        .split(';')
        .next()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("text/event-stream"))
}
pub(super) fn http_response_stream(response: ReqwestResponse) -> CodexBackendSseStream {
    let stream: CodexBackendSseStream =
        Box::pin(response.bytes_stream().map_err(CodexClientError::Http));
    Box::pin(futures::stream::unfold(Some(stream), |stream| async move {
        let mut stream = stream?;
        match tokio::time::timeout(UPSTREAM_STREAM_IDLE_TIMEOUT, stream.next()).await {
            Ok(Some(chunk)) => Some((chunk, Some(stream))),
            Ok(None) => None,
            Err(_) => Some((
                Err(CodexClientError::StreamIdleTimeout {
                    timeout: UPSTREAM_STREAM_IDLE_TIMEOUT,
                }),
                None,
            )),
        }
    }))
}

/// 收到成功终态后才允许补读，取消和失败仍直接丢弃响应体
#[derive(Clone, Default)]
pub(crate) struct HttpFinalChunk(Arc<AtomicBool>);

impl HttpFinalChunk {
    // 完成事件可能早于 HTTP 结束块，交付事件前就要交还响应体，以免依赖下游继续轮询
    pub(crate) fn finish(&self, body: &mut ResponseStream<CodexClientError>) {
        self.0.store(true, Ordering::Relaxed);
        *body = ResponseStream::new(futures::stream::empty());
    }
}

struct HttpSseBody {
    stream: CodexBackendSseStream,
    final_chunk: Option<HttpFinalChunk>,
}

impl Drop for HttpSseBody {
    fn drop(&mut self) {
        if !self
            .final_chunk
            .as_ref()
            .is_some_and(|signal| signal.0.load(Ordering::Relaxed))
        {
            return;
        }
        // 只补读原始响应体，不把迟到的数据送入事件解析、额度更新和诊断采集
        let mut stream = std::mem::replace(&mut self.stream, Box::pin(futures::stream::empty()));
        let deadline = tokio::time::Instant::now() + Duration::from_millis(100);
        tokio::spawn(async move {
            let _ = tokio::time::timeout_at(deadline, async {
                // Codex 允许结束块前再出现一个 [DONE]，分片共享同一份字节预算
                let mut remaining = b"data: [DONE]\r\n\r\n".len();
                while let Some(Ok(bytes)) = stream.next().await {
                    if bytes.is_empty() || bytes.len() > remaining {
                        break;
                    }
                    remaining -= bytes.len();
                }
            })
            .await;
        });
    }
}

pub(super) fn http_sse_stream(
    response: ReqwestResponse,
    trace: TraceContext,
    final_chunk: Option<HttpFinalChunk>,
) -> CodexBackendSseStream {
    Box::pin(async_stream::stream! {
        let mut body = HttpSseBody {
            stream: Box::pin(response.bytes_stream().map_err(CodexClientError::Http)),
            final_chunk,
        };
        let mut capture = StreamCapture::new(trace.clone());
        loop {
            let chunk = match tokio::time::timeout(UPSTREAM_STREAM_IDLE_TIMEOUT, body.stream.next()).await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(_) => Err(CodexClientError::StreamIdleTimeout {
                    timeout: UPSTREAM_STREAM_IDLE_TIMEOUT,
                }),
            };
            match &chunk {
                Ok(bytes) => capture.push(bytes),
                Err(error) => trace.record("upstream.read.failed", diagnostic_json(&serde_json::json!({"error": error.to_string()}))),
            }
            let failed = chunk.is_err();
            yield chunk;
            if failed { return; }
        }
        capture.finish();
    })
}

fn observe_http_sse_rate_limits(
    mut stream: CodexBackendSseStream,
    updates: CodexRateLimitUpdates,
) -> ResponseStream<CodexClientError> {
    ResponseStream::new(async_stream::stream! {
        let mut decoder = SseEventDecoder::default();
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(bytes) => {
                    let frames = decoder.push_frames(&bytes);
                    append_http_sse_rate_limit_updates(&frames, &updates).await;
                    yield Ok(ResponseChunk::Http(bytes, frames));
                }
                Err(error) => yield Err(error),
            }
        }
        let tail = decoder.finish_frames();
        if !tail.is_empty() {
            append_http_sse_rate_limit_updates(&tail, &updates).await;
            yield Ok(ResponseChunk::HttpEnd(tail));
        }
    })
}

fn encode_json_body(
    body: &serde_json::Value,
    capacity: usize,
) -> Result<Vec<u8>, serde_json::Error> {
    if capacity <= 128 {
        return serde_json::to_vec(body);
    }
    let mut encoded = Vec::with_capacity(capacity);
    serde_json::to_writer(&mut encoded, body)?;
    Ok(encoded)
}

async fn append_http_sse_rate_limit_updates(frames: &[SseFrame], updates: &CodexRateLimitUpdates) {
    let mut observations = Vec::new();
    for frame in frames {
        for event in frame.events() {
            if event
                .event
                .as_deref()
                .is_some_and(|event| event != "codex.rate_limits")
            {
                continue;
            }
            let Some(rate_limits) = events::parse_rate_limits_event_raw(&event.data) else {
                continue;
            };
            observations.push(crate::transport::CodexRateLimitObservation {
                rate_limits,
                observed_at: std::time::SystemTime::now(),
            });
        }
    }
    if !observations.is_empty() {
        updates.lock().await.extend(observations);
    }
}
