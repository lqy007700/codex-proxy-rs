//! 冻结账号事实后返回惰性出站流，等待 Core 完成范围检查再发送

use super::{AntigravityProvider, candidates::Project};
use crate::transport::unsent;
use futures::StreamExt;
use gateway_core::{
    account::AccountHistorySnapshot,
    engine::{
        AttemptContext,
        execution::ClientTransport,
        provider::{
            ProviderCallMetadata, ProviderRequest, ProviderSelectionObservation, ProviderStream,
        },
    },
    error::{ProviderError, ProviderErrorKind as Kind},
    event::GatewayEvent,
    operation::Operation,
    upstream::{UpstreamSendState, UpstreamTransport},
};
use gateway_protocol::genai::GENAI_PROTOCOL;
use std::{sync::Arc, time::Instant};

impl AntigravityProvider {
    pub(super) async fn execute_native(
        self: Arc<Self>,
        request: ProviderRequest,
        ctx: AttemptContext,
    ) -> Result<ProviderStream, ProviderError> {
        if !matches!(
            request.operation().protocol(),
            GENAI_PROTOCOL
                | "token-count"
                | gateway_protocol::openai::OPENAI_PROTOCOL
                | gateway_protocol::anthropic::ANTHROPIC_PROTOCOL
        ) {
            return Err(unsent(Kind::Unsupported));
        }
        super::translation::validate_request_mode(request.operation())?;
        let model = request
            .candidate()
            .upstream_model()
            .cloned()
            .ok_or_else(|| unsent(Kind::InvalidRequest))?;
        let started = Instant::now();
        let affinity =
            super::affinity::session_key(request.operation(), ctx.client_api_key_ref(), &model);
        // 保留 Responses 强制搜索在固定诊断和目录缺失时的原有错误路径
        let required_search = request.operation().requires_web_search();
        let search = request.candidate().uses_dedicated_web_search() || required_search;
        let selected = self
            .select_account(&model, &ctx, affinity.as_ref(), search)
            .await?;
        let selection = ProviderSelectionObservation::new(
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            selected.capacity,
        );
        let profile = ctx
            .request_profile()
            .map(crate::profile::ClientProfile::from_frozen)
            .transpose()
            .map_err(|e| unsent(Kind::ProviderInfrastructureUnavailable).with_source(e))?
            .unwrap_or_else(|| crate::profile::default_profile(&self.release));
        let resource = self
            .clients
            .client(&self.origin, &selected.account, &profile)?;
        let mut snapshot = AccountHistorySnapshot::from_account(&selected.account);
        snapshot.plan_type_display_snapshot = self.quota.plan_type_display(&selected.account).await;
        let metadata = ProviderCallMetadata::new(
            self.kind.clone(),
            model.clone(),
            selected.account.id().clone(),
            UpstreamTransport::new("http")
                .map_err(|_| unsent(Kind::ProviderInfrastructureUnavailable))?,
        )
        .with_credential_revision(selected.account.revision())
        .with_selection_observation(selection)
        .with_account_snapshot(Some(snapshot));
        let cancellation = ctx.cancellation().clone();
        let deadline = ctx.deadline();
        let started_at = ctx.timing_started_at();
        let records_account_feedback = ctx
            .account_eligibility()
            .allows_account_state_mutation(selected.account.enabled());
        let stats = records_account_feedback.then(|| self.feedback.clone());
        let feedback = self.clone();
        let pricing = crate::billing::effective_pricing(
            model.as_str(),
            ctx.pricing()
                .get(self.kind.as_str())
                .and_then(|models| models.get(model.as_str())),
        );
        let reconnect_websocket = ctx.client_transport() == ClientTransport::WebSocket
            && request.operation().protocol() == gateway_protocol::openai::OPENAI_PROTOCOL;
        let terminal_context = ctx.clone();
        ctx.execute_middleware(
            request.operation().clone(),
            self.kind.clone(),
            Some(model.as_str().to_owned()),
            selected.account.id().clone(),
            Box::new(move |operation, headers| Box::pin(async move {
                let search_preserved = if search && !required_search {
                    operation.is_native_web_search()
                } else {
                    operation.requires_web_search() == required_search
                };
                if !search_preserved {
                    return Err(ProviderError::invalid_request("Middleware changed the required web search after model selection."));
                }
                let (mut operation, translator) = super::translation::prepare(operation)?;
                if let Operation::CountTokens(count) = &operation {
                    let mut body: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(count.payload().body())
                        .map_err(|_| unsent(Kind::InvalidRequest))?;
                    if terminal_context.rewrite_count_prompt(GENAI_PROTOCOL, &mut body) {
                        let context = count.payload().context().clone();
                        let bytes = serde_json::to_vec(&body).map_err(|_| unsent(Kind::InvalidRequest))?;
                        operation = operation.replace_protocol_wire(Some(bytes.into()), context)
                            .map_err(|_| unsent(Kind::InvalidRequest))?;
                    }
                }
                let headers = crate::transport::request_headers(&operation, headers, selected.account_switch);
                if operation.protocol() != GENAI_PROTOCOL {
                    return Err(unsent(Kind::Unsupported));
                }
                let (counted, stream, pricing) = match &operation {
                    Operation::Generate(generate) => {
                        let payload = generate.protocol_payload();
                        (false, payload.context().get("stream").and_then(serde_json::Value::as_bool).unwrap_or(false),
                            pricing.filter(|_| crate::billing::supports_pricing_fields(payload.body())))
                    }
                    Operation::CountTokens(_) => (true, false, None),
                    _ => return Err(unsent(Kind::Unsupported)),
                };
                let body = operation.middleware_body().map_err(|_| unsent(Kind::InvalidRequest))?;
                let events = async_stream::try_stream! {
                    if cancellation.is_cancelled() {
                        Err(unsent(Kind::Cancelled))?;
                    }
                    if deadline.is_elapsed() {
                        Err(unsent(Kind::Timeout))?;
                    }
                    let record_failure = async |error| {
                        feedback.record_failure(&selected.account, &model, records_account_feedback, error).await
                    };
                    let response = tokio::select! {
                        biased;
                        _ = cancellation.cancelled() => Err(ProviderError::new(Kind::Cancelled, UpstreamSendState::Ambiguous)),
                        _ = deadline.wait() => Err(ProviderError::new(Kind::Timeout, UpstreamSendState::Ambiguous)),
                        response = async {
                            let token = &selected.material.access_token;
                            if counted {
                                return resource.count_tokens(token, &body, &headers).await;
                            }
                            let project = match selected.project {
                                Project::Catalog(project) => project,
                                // 固定探测使用该账号实际授权的项目，包括尚无公开目录的停用账号
                                Project::Discover => resource.account_info(token).await?.project,
                            };
                            let mode = if search { crate::transport::GenerateMode::WebSearch } else { crate::transport::GenerateMode::from(stream) };
                            resource.generate_with_credits(&project, model.as_str(), token, &body, mode, &headers, selected.account.allow_credits()).await
                        } => response,
                    };
                    let response = match response {
                        Ok(response) => response,
                        Err(error) => Err(record_failure(error).await)?,
                    };
                    let context = crate::transport::ResponseContext {
                            stream, model: model.clone(), deadline, cancel: cancellation,
                            token: selected.material.access_token, pricing, started_at,
                        };
                    let mut events: gateway_core::engine::provider::EventStream = if counted {
                        Box::pin(crate::transport::count_events(response, context))
                    } else {
                        Box::pin(crate::transport::events(response, context))
                    };
                    while let Some(event) = events.next().await {
                        let mut event = match event {
                            Ok(event) => event,
                            Err(error) => Err(record_failure(error).await)?,
                        };
                        if reconnect_websocket && event.canonical_facts().iter().any(|fact| matches!(fact, GatewayEvent::Completed(_))) {
                            event.request_websocket_reconnect();
                        }
                        yield event;
                    }
                };
                let stream = ProviderStream::new(metadata, Box::pin(events), selected.lease);
                let stream = match translator {
                    Some(translator) => stream.with_native_response_translator(translator),
                    None => stream,
                };
                Ok(match stats {
                    Some(stats) => stream.with_account_feedback(stats),
                    None => stream,
                })
            })),
        ).await
    }
}
