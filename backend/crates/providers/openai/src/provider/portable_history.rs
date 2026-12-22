//! 历史推理拒绝后的同账号请求恢复与精确旧推理排除，不保存聊天正文

use std::collections::{BTreeMap, BTreeSet};

use gateway_core::provider_ports::{
    MAX_HISTORY_EXCLUSIONS, ProviderHistoryExclusionPort, ProviderSessionAffinityKey,
};
use gateway_core::upstream::{RequestRecoveryData, UpstreamFailureFields};
use sha2::{Digest, Sha256};

use crate::session_reset::{CodexSessionResetState, SessionResetScope};

use super::*;

const CACHE_TIMEOUT: Duration = Duration::from_millis(100);

#[derive(Clone)]
struct HistoryRecovery {
    target: ProviderSessionAffinityKey,
    account_id: String,
    fingerprints: BTreeSet<String>,
    missing_reasoning_id: Option<[u8; 32]>,
    session_epoch: Option<u64>,
    require_rebuild_eligibility: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LegacyItem {
    OrphanOutput,
    UnansweredCall,
    Compaction,
    MissingCallId { is_output: bool },
}

struct ReplayEligibility {
    // 只记录最后一条用户消息之前的历史项，当前轮工具边界不可丢弃
    legacy: BTreeMap<usize, (LegacyItem, String)>,
    portable: Result<(), &'static str>,
    session_reset: Result<(), &'static str>,
    rebuild: Result<(), &'static str>,
}

impl ReplayEligibility {
    fn encrypted(&self) -> Result<(), &'static str> {
        match self.portable {
            Err("tool_call_missing" | "tool_output_missing" | "tool_call_id_missing") => {
                self.session_reset
            }
            result => result,
        }
    }
}

pub(super) struct HistoryAttempt {
    recovery: HistoryRecovery,
    cache_scope: ProviderSessionAffinityKey,
    candidates: BTreeSet<String>,
    inline_ids: BTreeMap<[u8; 32], usize>,
    eligibility: ReplayEligibility,
    incremental: bool,
    portable_history_enabled: bool,
    session_reset_enabled: bool,
    session_reset_scope: Option<SessionResetScope>,
    session_reset_cache_scope: Option<ProviderSessionAffinityKey>,
    active_session_epoch: u64,
    pending_inline_commit: Option<(ProviderSessionAffinityKey, BTreeSet<String>)>,
    pending_history_commit: bool,
    pending_session_commit: bool,
    ttl: Duration,
}

fn portable_history_enabled(context: &AttemptContext) -> bool {
    !context.is_diagnostic_required_account()
        && context
            .account_scope()
            .is_some_and(|scope| scope.portable_history())
}

fn session_reset_enabled(context: &AttemptContext, lease: &CodexCredentialLease) -> bool {
    !context.is_diagnostic_required_account()
        && matches!(
            lease.authentication(),
            crate::credential::CodexRuntimeAuthentication::ApiKey(_)
        )
        && context
            .account_selection_policy()
            .api_key_session_reset_recovery()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ApiKeySessionResetRejection {
    SessionUnavailable,
    FirstOutputAttemptEnded,
    RebuildOutcomeUnknown,
}

impl ApiKeySessionResetRejection {
    const fn as_str(self) -> &'static str {
        match self {
            Self::SessionUnavailable => "session_unavailable",
            Self::FirstOutputAttemptEnded => "first_output_attempt_ended",
            Self::RebuildOutcomeUnknown => "rebuild_outcome_unknown",
        }
    }
}

fn classify_api_key_session_reset_rejection(
    error: &ProviderError,
) -> Option<ApiKeySessionResetRejection> {
    let fields = error.upstream_failure_fields()?;
    let type_matches = fields
        .error_type
        .as_deref()
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("invalid_request_error"));
    if !type_matches {
        return None;
    }
    let code = fields.code.as_deref()?.trim();
    if fields.status == Some(409) && code.eq_ignore_ascii_case("rebuild_outcome_unknown") {
        return Some(ApiKeySessionResetRejection::RebuildOutcomeUnknown);
    }
    if fields.status == Some(409) && code.eq_ignore_ascii_case("request_rejected") {
        let message = fields.message.as_deref().or_else(|| {
            error
                .client_visible_upstream_error()
                .map(ClientVisibleUpstreamError::message)
        });
        return message
            .is_some_and(contains_session_unavailable_signal)
            .then_some(ApiKeySessionResetRejection::SessionUnavailable);
    }
    if matches!(fields.status, None | Some(200 | 400))
        && code.eq_ignore_ascii_case("first_output_attempt_ended")
    {
        return Some(ApiKeySessionResetRejection::FirstOutputAttemptEnded);
    }
    None
}

fn contains_session_unavailable_signal(message: &str) -> bool {
    if message.contains("会话") {
        return true;
    }
    let lower = message.to_ascii_lowercase();
    lower.contains("session") || lower.contains("conversation")
}

struct DigestWriter(Sha256);

impl std::io::Write for DigestWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn digest_json(domain: &[u8], value: &impl Serialize) -> Option<String> {
    let mut writer = DigestWriter(Sha256::new());
    writer.0.update(domain);
    serde_json::to_writer(&mut writer, value).ok()?;
    Some(hex::encode(writer.0.finalize()))
}

fn fingerprint(item: &Value) -> Option<String> {
    if item.get("type").and_then(Value::as_str) != Some("reasoning") {
        return None;
    }
    let encrypted = item
        .get("encrypted_content")?
        .as_str()
        .filter(|value| !value.trim().is_empty())?;
    // 流式计算固定身份序列，不复制密文或整份历史
    digest_json(
        b"codex-history-item-v1\0",
        &(item.get("id").and_then(Value::as_str), encrypted),
    )
}

fn candidates(request: &CodexResponsesRequest) -> BTreeSet<String> {
    request
        .body()
        .get("input")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(fingerprint)
        .collect()
}

// 仅保存可独立回填的推理项 ID 摘要，重试时从重新编码的输入再次核对位置
fn inline_reasoning_ids(request: &CodexResponsesRequest) -> BTreeMap<[u8; 32], usize> {
    let mut ids = BTreeMap::new();
    let body = request.body();
    if request.store()
        || !request.generate()
        || body.get("background") == Some(&Value::Bool(true))
        || body.get("prompt").is_some_and(|v| !v.is_null())
    {
        return ids;
    }
    let mut seen = BTreeSet::new();
    for (index, item) in body
        .get("input")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| id.starts_with("rs_") && id.len() > 3)
        else {
            continue;
        };
        // 重复 ID 或引用不能唯一定位，保留原拒绝
        if !seen.insert(id) {
            return BTreeMap::new();
        }
        if item["type"] == "reasoning"
            && item["encrypted_content"].is_null()
            && item["summary"].is_array()
            && item
                .as_object()
                .is_some_and(crate::transport::has_plaintext_reasoning_shape)
        {
            ids.insert(Sha256::digest(id).into(), index);
        }
    }
    ids
}

fn missing_reasoning_id(error: &ProviderError) -> Option<[u8; 32]> {
    let fields = error.upstream_failure_fields()?;
    if error.kind() != ProviderErrorKind::InvalidRequest
        || fields.status != Some(404)
        || fields.error_type.as_deref() != Some("invalid_request_error")
        || fields.code.is_some()
        || error.send_state() != UpstreamSendState::Sent
    {
        return None;
    }
    let (id, reason) = fields
        .message
        .as_deref()?
        .strip_prefix("Item with id '")?
        .split_once("' not found. ")?;
    if !reason.starts_with("Items are not persisted when `store` is set to false.") {
        return None;
    }
    // 通用错误字段不含 param，只在命中特定拒绝后复核原错误对象
    let raw: Value = serde_json::from_str(error.raw_upstream_error()?.as_str()).ok()?;
    let detail = crate::transport::protocol::responses::upstream_error_object(&raw);
    (detail["param"] == "input").then(|| Sha256::digest(id).into())
}

async fn cached_exclusions(
    context: &AttemptContext,
    cache: &dyn ProviderHistoryExclusionPort,
    scope: &ProviderSessionAffinityKey,
    candidates: &BTreeSet<String>,
    ttl: Duration,
) -> Result<BTreeSet<String>, ProviderError> {
    let result = tokio::select! {
        biased;
        () = context.cancellation().cancelled() => return Err(provider_error(ProviderErrorKind::Cancelled, UpstreamSendState::NotSent)),
        result = tokio::time::timeout(CACHE_TIMEOUT, cache.matching(scope, candidates, ttl)) => result,
    };
    if let Ok(Ok(matching)) = result {
        return Ok(matching);
    }
    context.trace().record_evidence(
        "provider.history_cache",
        json!({"operation":"matching", "available":false}),
    );
    Ok(BTreeSet::new())
}

fn remove_inline_ids(
    request: &mut CodexResponsesRequest,
    indices: impl Iterator<Item = usize>,
) -> Result<(), ProviderError> {
    for index in indices {
        let item = request
            .body_mut()
            .get_mut("input")
            .and_then(|input| input.get_mut(index))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| unavailable("history_target_changed"))?;
        item.shift_remove("id");
    }
    Ok(())
}

// 重建结果未知时无法证明上游未执行，只接受必须由客户端接收调用后才能执行的工具
fn client_tools_only(tools: Option<&Value>) -> bool {
    let client_function =
        |tool: &Value| matches!(tool["type"].as_str(), Some("function" | "custom"));
    match tools {
        None | Some(Value::Null) => true,
        Some(Value::Array(tools)) => tools.iter().all(|tool| match tool["type"].as_str() {
            Some("namespace") => tool["tools"]
                .as_array()
                .is_some_and(|nested| nested.iter().all(client_function)),
            Some("tool_search") => tool["execution"] == "client",
            Some("local_shell") => true,
            _ => client_function(tool),
        }),
        _ => false,
    }
}

/// 单次遍历同时计算跨账号可移植历史与同账号 API Key 会话重置的准入资格
///
/// 同账号会话重置只轮换出站会话标识并剔除旧加密推理项，不改写客户端原有工具调用历史，
/// 因此允许保留客户端长会话中已存在的未配对工具项，仍拒绝增量引用与纯 ID 引用
fn replay_eligibility(
    request: &CodexResponsesRequest,
    context: &AttemptContext,
) -> ReplayEligibility {
    let both_err = |reason| ReplayEligibility {
        legacy: BTreeMap::new(),
        portable: Err(reason),
        session_reset: Err(reason),
        rebuild: Err(reason),
    };
    if request.previous_response_id().is_some() || context.continuation().is_some() {
        return both_err("incremental_history");
    }
    if request
        .body()
        .get("conversation")
        .is_some_and(|value| !value.is_null())
    {
        return both_err("conversation_reference");
    }
    let mut rebuild = if request.body().get("background") == Some(&Value::Bool(true))
        || request.body().get("prompt").is_some_and(|v| !v.is_null())
        || !request.generate()
    {
        Err("unsupported_rebuild_request")
    } else if !client_tools_only(request.body().get("tools")) {
        Err("server_or_unknown_tools")
    } else {
        Ok(())
    };
    if let Some(Value::String(text)) = request.body().get("input") {
        return if text.trim().is_empty() {
            both_err("readable_history_missing")
        } else {
            ReplayEligibility {
                legacy: BTreeMap::new(),
                portable: Ok(()),
                session_reset: Ok(()),
                rebuild,
            }
        };
    }
    let Some(input) = request.body().get("input").and_then(Value::as_array) else {
        return both_err("readable_history_missing");
    };
    let mut calls = BTreeMap::new();
    let mut legacy = BTreeMap::new();
    let mut last_user = 0;
    let mut tool_error = None;
    let mut message_seen = false;
    for (index, item) in input.iter().enumerate() {
        let Some(object) = item.as_object() else {
            return both_err("invalid_history_item");
        };
        let kind = item.get("type").and_then(Value::as_str);
        if matches!(kind, Some("additional_tools" | "tool_search_output"))
            && !client_tools_only(item.get("tools"))
        {
            rebuild = Err("server_or_unknown_tools");
        }
        if kind == Some("reasoning") {
            continue;
        }
        // 省略 type 的纯 ID 对象也是 Responses item 引用，不能冒充完整历史
        if kind == Some("item_reference")
            || (kind.is_none() && object.len() == 1 && object.contains_key("id"))
        {
            return both_err("item_reference");
        }
        match kind {
            Some("message") | None if item.get("role").and_then(Value::as_str).is_some() => {
                let readable = item.get("content").is_some_and(|content| match content {
                    Value::String(text) => !text.trim().is_empty(),
                    Value::Array(parts) => !parts.is_empty(),
                    _ => false,
                });
                message_seen |= readable;
                if readable && item["role"] == "user" {
                    last_user = index;
                }
            }
            Some("function_call" | "custom_tool_call" | "local_shell_call" | "computer_call") => {
                match item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                {
                    None => {
                        // 重复 call_id 比缺失更严重，不能被后续缺失项覆盖而放宽密文恢复准入
                        if tool_error != Some("tool_call_id_duplicate") {
                            tool_error = Some("tool_call_id_missing");
                        }
                        legacy.insert(index, LegacyItem::MissingCallId { is_output: false });
                    }
                    Some(id) if calls.insert(id, index).is_some() => {
                        tool_error = Some("tool_call_id_duplicate")
                    }
                    Some(_) => (),
                }
            }
            Some(
                "function_call_output"
                | "custom_tool_call_output"
                | "local_shell_call_output"
                | "computer_call_output",
            ) => {
                if let Some(id) = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                {
                    if calls.remove(id).is_none() {
                        tool_error.get_or_insert("tool_call_missing");
                        legacy.insert(index, LegacyItem::OrphanOutput);
                    }
                } else {
                    if tool_error != Some("tool_call_id_duplicate") {
                        tool_error = Some("tool_call_id_missing");
                    }
                    legacy.insert(index, LegacyItem::MissingCallId { is_output: true });
                }
            }
            Some("compaction")
                if item["encrypted_content"]
                    .as_str()
                    .is_some_and(|v| !v.is_empty()) =>
            {
                legacy.insert(index, LegacyItem::Compaction);
            }
            _ => (),
        }
    }
    for index in calls.into_values() {
        tool_error.get_or_insert("tool_output_missing");
        legacy.insert(index, LegacyItem::UnansweredCall);
    }
    let legacy = legacy
        .into_iter()
        .filter(|(index, _)| *index < last_user)
        .filter_map(|(index, kind)| {
            Some((
                index,
                (kind, digest_json(b"codex-legacy-item-v1\0", &input[index])?),
            ))
        })
        .collect();
    let session_reset = if message_seen {
        Ok(())
    } else {
        Err("readable_history_missing")
    };
    let portable = match tool_error {
        Some(reason) => Err(reason),
        None => session_reset,
    };
    ReplayEligibility {
        legacy,
        portable,
        session_reset,
        rebuild: session_reset.and(rebuild),
    }
}

impl HistoryAttempt {
    #[expect(clippy::too_many_arguments)]
    pub(super) async fn prepare(
        request: &mut CodexResponsesRequest,
        context: &AttemptContext,
        lease: &CodexCredentialLease,
        response_origin: &Url,
        cache: &dyn ProviderHistoryExclusionPort,
        session_reset: &CodexSessionResetState,
        session_key: Option<&ProviderSessionAffinityKey>,
        thread: Option<&str>,
        has_outbound_middleware: bool,
    ) -> Result<Option<Self>, ProviderError> {
        let portable_enabled = portable_history_enabled(context);
        let reset_enabled = session_reset_enabled(context, lease);
        if !portable_enabled && !reset_enabled {
            return Ok(None);
        }
        let initial_candidates = candidates(request);
        // 轮次元数据与 input 分开写回，其他改写不能据原始 ID 推断实际出站目标
        let mut inline_ids = if portable_enabled && lease.authentication().oauth().is_some() {
            let blocker = if has_outbound_middleware {
                Some("outbound_middleware")
            } else if context
                .privacy()
                .is_some_and(|policy| !policy.only_modifies_turn_metadata())
            {
                Some("privacy_may_rewrite_request")
            } else {
                None
            };
            if let Some(reason) = blocker {
                context.trace().record_evidence(
                    "provider.history_inline_id_skipped",
                    json!({"reason":reason}),
                );
                BTreeMap::new()
            } else {
                inline_reasoning_ids(request)
            }
        } else {
            BTreeMap::new()
        };
        let mut eligibility = replay_eligibility(request, context);
        // 出站插件可替换最终正文，原请求的工具检查不能证明实际发送内容适合末次重建
        if has_outbound_middleware {
            eligibility.rebuild = Err("outbound_middleware");
        }
        if !portable_enabled
            || has_outbound_middleware
            || eligibility.encrypted().is_err()
            || context
                .privacy()
                .is_some_and(|policy| !policy.only_modifies_turn_metadata())
        {
            eligibility.legacy.clear();
        }
        if !reset_enabled
            && initial_candidates.is_empty()
            && eligibility.legacy.is_empty()
            && inline_ids.is_empty()
            && context.request_recovery().is_none()
            && request.previous_response_id().is_none()
            && context.continuation().is_none()
        {
            return Ok(None);
        }
        let endpoint = lease
            .authentication()
            .responses_api_base_url()
            .unwrap_or(response_origin.as_str());
        let session_namespace = context.session_namespace();
        let thread = thread.or(request.client_account_session_id.as_deref());
        let account = lease.account();
        let scope_fields = (
            "codex-history-scope-v1",
            session_namespace.as_str(),
            PROVIDER_NAME,
            thread,
            lease.account_id().as_str(),
            account.revision().get(),
            endpoint,
        );
        let cache_scope = ProviderSessionAffinityKey::try_new(
            digest_json(b"codex-history-scope-v1\0", &scope_fields)
                .ok_or_else(|| unavailable("history_scope"))?,
        )
        .map_err(|_| unavailable("history_scope"))?;
        // 同一请求可跨越同身份的凭据版本更新，跨请求缓存仍按版本隔离
        let target = if lease.authentication().oauth().is_some()
            && account
                .upstream_user_id()
                .is_some_and(|id| !id.trim().is_empty())
            && account
                .upstream_account_id()
                .is_some_and(|id| !id.trim().is_empty())
        {
            let target_fields = (
                session_namespace.as_str(),
                PROVIDER_NAME,
                thread,
                crate::credential::oauth_identity_key(account),
                endpoint,
            );
            ProviderSessionAffinityKey::try_new(
                digest_json(b"codex-history-oauth-target-v1\0", &target_fields)
                    .ok_or_else(|| unavailable("history_scope"))?,
            )
            .map_err(|_| unavailable("history_scope"))?
        } else {
            cache_scope.clone()
        };
        let session_reset_cache_scope = reset_enabled
            .then(|| {
                let anchor = session_key
                    .map(ProviderSessionAffinityKey::expose_to_store)
                    .or(thread)?;
                let reset_fields = (
                    "codex-session-reset-scope-v1",
                    session_namespace.as_str(),
                    PROVIDER_NAME,
                    anchor,
                    lease.account_id().as_str(),
                    account.revision().get(),
                    endpoint,
                );
                ProviderSessionAffinityKey::try_new(digest_json(
                    b"codex-session-reset-scope-v1\0",
                    &reset_fields,
                )?)
                .ok()
            })
            .flatten();
        let session_reset_scope = session_reset_cache_scope
            .as_ref()
            .map(|key| session_reset.scope(lease.account_id(), key));
        if portable_enabled {
            context.trace().record_evidence(
                "provider.history_prepared",
                json!({"eligible":eligibility.encrypted().is_ok(), "reason":eligibility.encrypted().err(), "candidateItems":initial_candidates.len(), "requestRecovery":context.request_recovery().is_some()}),
            );
        }
        let ttl = context
            .account_selection_policy()
            .openai_session_affinity_ttl()
            .min(Duration::from_secs(24 * 60 * 60));
        let approved = context
            .request_recovery()
            .and_then(RequestRecoveryData::downcast_ref::<HistoryRecovery>)
            // 后续独立故障触发正常换号时，新账号仍按自身历史状态准备请求
            .filter(|data| {
                data.missing_reasoning_id.is_none()
                    || data.account_id == lease.account_id().as_str()
            });
        let final_attempt = context
            .request_recovery()
            .is_some_and(RequestRecoveryData::is_final_attempt);
        let mut excluded = BTreeSet::new();
        let mut pending_inline_commit = None;
        let mut pending_history_commit = false;
        let mut pending_session_commit = false;
        let active_session_epoch = if let Some(approved) = approved {
            if approved.account_id == lease.account_id().as_str() && approved.target != target {
                return Err(unavailable("history_target_changed"));
            }
            if final_attempt && approved.session_epoch.is_none() {
                if !portable_enabled
                    || approved.target != target
                    || approved.account_id != lease.account_id().as_str()
                    || !eligibility
                        .legacy
                        .values()
                        .any(|(_, id)| approved.fingerprints.contains(id))
                {
                    return Err(unavailable("history_target_changed"));
                }
                eligibility.encrypted().map_err(unavailable)?;
            } else if final_attempt {
                if !reset_enabled || approved.account_id != lease.account_id().as_str() {
                    return Err(unavailable("history_target_changed"));
                }
                if approved.require_rebuild_eligibility {
                    eligibility.rebuild.map_err(unavailable)?;
                } else {
                    eligibility.session_reset.map_err(unavailable)?;
                }
            } else if reset_enabled && approved.session_epoch.is_some() {
                eligibility.session_reset.map_err(unavailable)?;
            } else if approved.missing_reasoning_id.is_none() {
                eligibility.encrypted().map_err(unavailable)?;
            } else {
                eligibility.portable.map_err(unavailable)?;
            }
            // 转换归当前逻辑请求，合法换号后仍须沿用；成功缓存仍使用本次目标的作用域
            excluded.clone_from(&approved.fingerprints);
            pending_history_commit =
                approved.missing_reasoning_id.is_none() && !excluded.is_empty();
            if reset_enabled
                && let Some(epoch) = approved.session_epoch
                && epoch > 0
            {
                pending_session_commit = true;
                epoch
            } else {
                0
            }
        } else {
            let epoch = session_reset_scope
                .as_ref()
                .map_or(0, |scope| session_reset.current_epoch(scope));
            let mut lookup = std::borrow::Cow::Borrowed(&initial_candidates);
            if thread.is_some_and(|id| !id.trim().is_empty())
                && !eligibility.legacy.is_empty()
                && lookup.len() + eligibility.legacy.len() <= MAX_HISTORY_EXCLUSIONS
            {
                lookup
                    .to_mut()
                    .extend(eligibility.legacy.values().map(|(_, id)| id.clone()));
            }
            if !lookup.is_empty() && lookup.len() <= MAX_HISTORY_EXCLUSIONS {
                let mut scopes = Vec::with_capacity(2);
                if portable_enabled && eligibility.encrypted().is_ok() {
                    scopes.push(&cache_scope);
                }
                if epoch > 0
                    && eligibility.session_reset.is_ok()
                    && let Some(reset_cache_scope) = session_reset_cache_scope.as_ref()
                    && !scopes.contains(&reset_cache_scope)
                {
                    scopes.push(reset_cache_scope);
                }
                for scope in scopes {
                    let ids = if scope == &cache_scope {
                        lookup.as_ref()
                    } else {
                        &initial_candidates
                    };
                    if !ids.is_empty() {
                        excluded.extend(cached_exclusions(context, cache, scope, ids, ttl).await?);
                    }
                }
            }
            epoch
        };
        // 明文 ID 与密文排除集分开计容，没有稳定会话时只做请求内修复
        let inline_scope = || {
            thread.filter(|id| !id.trim().is_empty())?;
            ProviderSessionAffinityKey::try_new(digest_json(
                b"codex-history-inline-v1\0",
                &scope_fields,
            )?)
            .ok()
        };
        let mut removed_inline_ids = 0;
        if let Some(id) = approved.and_then(|data| data.missing_reasoning_id) {
            if !inline_ids.contains_key(&id) {
                return Err(unavailable("history_target_changed"));
            }
            // 上游逐个拒绝旧 ID，唯一一次同账号重试要同时处理可独立回填的明文项
            // 终态成功后整批缓存本轮实际剥离的明文 ID，超出单批上限时降级保留上游点名的 ID
            let commit_ids = if inline_ids.len() <= MAX_HISTORY_EXCLUSIONS {
                inline_ids.keys().map(hex::encode).collect()
            } else {
                BTreeSet::from([hex::encode(id)])
            };
            removed_inline_ids = inline_ids.len();
            pending_inline_commit = inline_scope().map(|scope| (scope, commit_ids));
            remove_inline_ids(request, inline_ids.values().copied())?;
            inline_ids.clear();
        } else if !inline_ids.is_empty()
            && inline_ids.len() <= MAX_HISTORY_EXCLUSIONS
            && eligibility.portable.is_ok()
            && let Some(scope) = inline_scope()
        {
            let ids = inline_ids.keys().map(hex::encode).collect();
            let known = cached_exclusions(context, cache, &scope, &ids, ttl).await?;
            if !known.is_empty() {
                // 必须在过滤整条密文记录之前按原始下标定位
                let indices: Vec<usize> = known
                    .iter()
                    .filter_map(|digest| {
                        let id = <[u8; 32] as hex::FromHex>::from_hex(digest).ok()?;
                        inline_ids.remove(&id)
                    })
                    .collect();
                removed_inline_ids = indices.len();
                remove_inline_ids(request, indices.into_iter())?;
            }
        }
        // 单次遍历同时剔除命中的旧项与加密推理项，并把保留旧项的下标重映射为实际出站下标
        let mut removed_legacy = 0;
        let mut removed = 0;
        if !excluded.is_empty()
            && let Some(input) = request
                .body_mut()
                .get_mut("input")
                .and_then(Value::as_array_mut)
        {
            let mut old_legacy = std::mem::take(&mut eligibility.legacy);
            let mut remapped_legacy = BTreeMap::new();
            let mut original_index = 0;
            let mut outbound_index = 0;
            input.retain(|item| {
                let current_original = original_index;
                original_index += 1;
                if let Some((kind, id)) = old_legacy.remove(&current_original) {
                    if excluded.contains(&id) {
                        removed_legacy += 1;
                        return false;
                    }
                    remapped_legacy.insert(outbound_index, (kind, id));
                    outbound_index += 1;
                    return true;
                }
                if fingerprint(item).is_some_and(|fp| excluded.contains(&fp)) {
                    removed += 1;
                    return false;
                }
                outbound_index += 1;
                true
            });
            eligibility.legacy = remapped_legacy;
            if removed_legacy > 0 {
                context.trace().record_evidence(
                    "provider.history_filtered",
                    json!({"removedLegacyItems":removed_legacy}),
                );
            }
        }
        if approved.is_some_and(|recovery| recovery.missing_reasoning_id.is_none()) {
            // 后续 attempt 仍从原始输入编码，必须同时重用已批准的排除集和新链边界
            clear_request_turn_state(request);
        }
        if removed > 0 || removed_inline_ids > 0 || removed_legacy > 0 {
            let inline_recovery =
                approved.is_some_and(|recovery| recovery.missing_reasoning_id.is_some());
            context.trace().record_evidence(
                "provider.request.portable_history",
                json!({
                    "removedReasoningItems": removed,
                    "removedInlineReasoningIds": removed_inline_ids,
                    "requestRecovery": pending_history_commit || inline_recovery,
                }),
            );
        }
        if active_session_epoch > 0 {
            context.trace().record_evidence(
                "provider.request.session_reset",
                json!({"epoch":active_session_epoch, "requestRecovery":pending_session_commit}),
            );
        }
        let candidates = initial_candidates.difference(&excluded).cloned().collect();
        Ok(Some(Self {
            recovery: HistoryRecovery {
                target,
                account_id: lease.account_id().as_str().to_owned(),
                fingerprints: excluded,
                missing_reasoning_id: None,
                session_epoch: None,
                require_rebuild_eligibility: false,
            },
            cache_scope,
            candidates,
            inline_ids,
            eligibility,
            incremental: request.previous_response_id().is_some()
                || context.continuation().is_some(),
            portable_history_enabled: portable_enabled,
            session_reset_enabled: reset_enabled,
            session_reset_scope,
            session_reset_cache_scope,
            active_session_epoch,
            pending_inline_commit,
            // 只有末次会话重建已在拒绝时记录排除集，旧项清理仍需在成功后写入
            pending_history_commit: pending_history_commit
                && !(final_attempt && pending_session_commit),
            pending_session_commit: pending_session_commit && !final_attempt,
            ttl,
        }))
    }

    pub(super) const fn session_epoch(&self) -> u64 {
        self.active_session_epoch
    }

    async fn map_error(
        &self,
        error: ProviderError,
        replay_closed: bool,
        context: &AttemptContext,
        session_reset: &CodexSessionResetState,
        cache: &dyn ProviderHistoryExclusionPort,
    ) -> ProviderError {
        if self.portable_history_enabled {
            if !replay_closed && let Some(data) = self.legacy_recovery(&error, context) {
                return error.with_approved_request_recovery(data);
            }
            if let Some(id) = missing_reasoning_id(&error) {
                let blocker = if replay_closed {
                    Some("output_delivered")
                } else if context.request_recovery().is_some() {
                    Some("recovery_already_attempted")
                } else if error.same_account_retry_blocked() {
                    Some("same_account_retry_blocked")
                } else if let Err(reason) = self.eligibility.portable {
                    Some(reason)
                } else if !self.inline_ids.contains_key(&id) {
                    Some("reasoning_id_unmatched")
                } else {
                    None
                };
                if let Some(reason) = blocker {
                    context.trace().record_evidence(
                        "provider.history_recovery",
                        json!({"eligible":false,"reason":reason,"action":"remove_missing_reasoning_id"}),
                    );
                    return error;
                }
                let mut recovery = self.recovery.clone();
                recovery.missing_reasoning_id = Some(id);
                context.trace().record_evidence(
                    "provider.history_recovery",
                    json!({"eligible":true,"action":"remove_missing_reasoning_id"}),
                );
                return error.with_approved_request_recovery(RequestRecoveryData::new(recovery));
            }
            let explicit_rejection = error.upstream_failure_fields().is_some_and(|fields| {
                fields.code.as_deref().is_some_and(|code| {
                    code.trim()
                        .eq_ignore_ascii_case("invalid_encrypted_content")
                }) && matches!(fields.status, None | Some(200 | 400 | 409 | 422))
            });
            if explicit_rejection {
                return self.map_history_rejection(error, replay_closed, context);
            }
        }
        if self.session_reset_enabled
            && let Some(rejection) = classify_api_key_session_reset_rejection(&error)
        {
            return self
                .map_session_unavailable(
                    error,
                    rejection,
                    replay_closed,
                    context,
                    session_reset,
                    cache,
                )
                .await;
        }
        error
    }

    // 仅在同账号已清理密文且再次收到明确的输入拒绝时，才允许丢弃对应类型的旧历史
    fn legacy_recovery(
        &self,
        error: &ProviderError,
        context: &AttemptContext,
    ) -> Option<RequestRecoveryData> {
        let previous = context.request_recovery()?;
        let approved = previous.downcast_ref::<HistoryRecovery>()?;
        if previous.is_final_attempt()
            || approved.session_epoch.is_some()
            || approved.missing_reasoning_id.is_some()
            || approved.target != self.recovery.target
            || approved.account_id != self.recovery.account_id
            || !self.pending_history_commit
            || self.eligibility.legacy.is_empty()
            || error.same_account_retry_blocked()
            || error.send_state() == UpstreamSendState::Ambiguous
            || context.cancellation().is_cancelled()
            || context.deadline().is_elapsed()
        {
            return None;
        }
        let fields = error.upstream_failure_fields()?;
        if !matches!(fields.status, None | Some(400 | 422))
            || fields.error_type.as_deref() != Some("invalid_request_error")
        {
            return None;
        }
        let message = fields.message.as_deref().unwrap_or_default();
        let rejected_call_id = rejected_call_id_index(error, fields);
        if let Some(index) = rejected_call_id
            && !matches!(
                self.eligibility.legacy.get(&index),
                Some((LegacyItem::MissingCallId { .. }, _))
            )
        {
            // 上游点名的下标不是可清理的旧缺失 call_id 项时，避免误删当前轮或其他旧项
            return None;
        }
        let matches_candidate = |candidate: LegacyItem| -> bool {
            if rejected_call_id.is_some() {
                return matches!(candidate, LegacyItem::MissingCallId { .. });
            }
            match fields.code.as_deref() {
                Some("invalid_encrypted_content") => candidate == LegacyItem::Compaction,
                Some("missing_tool_output" | "no_tool_output") => matches!(
                    candidate,
                    LegacyItem::UnansweredCall | LegacyItem::MissingCallId { is_output: false }
                ),
                Some("missing_tool_call" | "no_tool_call") => matches!(
                    candidate,
                    LegacyItem::OrphanOutput | LegacyItem::MissingCallId { is_output: true }
                ),
                None | Some("invalid_request_error")
                    if message.starts_with("No tool call found for function call output") =>
                {
                    matches!(
                        candidate,
                        LegacyItem::OrphanOutput | LegacyItem::MissingCallId { is_output: true }
                    )
                }
                None | Some("invalid_request_error")
                    if message.starts_with("No tool output found for function call") =>
                {
                    matches!(
                        candidate,
                        LegacyItem::UnansweredCall | LegacyItem::MissingCallId { is_output: false }
                    )
                }
                _ => false,
            }
        };
        let mut recovery = self.recovery.clone();
        let before = recovery.fingerprints.len();
        recovery.fingerprints.extend(
            self.eligibility
                .legacy
                .values()
                .filter(|(candidate, _)| matches_candidate(*candidate))
                .map(|(_, id)| id.clone()),
        );
        let removed = recovery.fingerprints.len() - before;
        if removed == 0 {
            return None;
        }
        context.trace().record_evidence("provider.history_recovery", json!({"eligible":true,"action":"remove_rejected_legacy_items","excludedItems":removed,"finalAttempt":true}));
        Some(RequestRecoveryData::new(recovery).into_final_attempt_after_prelude())
    }

    fn map_history_rejection(
        &self,
        error: ProviderError,
        replay_closed: bool,
        context: &AttemptContext,
    ) -> ProviderError {
        let blocker = [
            (replay_closed, "output_delivered"),
            (
                error.send_state() == UpstreamSendState::Ambiguous,
                "send_ambiguous",
            ),
            (error.retry_is_prohibited(), "retry_prohibited"),
            (context.cancellation().is_cancelled(), "cancelled"),
            (context.deadline().is_elapsed(), "deadline_elapsed"),
        ]
        .into_iter()
        .find_map(|(blocked, reason)| blocked.then_some(reason));
        if let Some(reason) = blocker {
            context.trace().record_evidence(
                "provider.history_recovery",
                json!({"eligible":false,"reason":reason}),
            );
            return error;
        }
        if self.incremental {
            context.trace().record_evidence("provider.history_recovery", json!({"eligible":false,"reason":"incremental_history","action":"client_full_replay"}));
            return project_continuation_replay_error(
                error,
                "encrypted_history_requires_full_input",
            );
        }
        if let Err(reason) = self.eligibility.encrypted() {
            context.trace().record_evidence(
                "provider.history_recovery",
                json!({"eligible":false,"reason":reason}),
            );
            return error;
        }
        if self.candidates.is_empty() || context.request_recovery().is_some() {
            let reason = if context.request_recovery().is_some() {
                "recovery_already_attempted"
            } else {
                "encrypted_reasoning_missing"
            };
            context.trace().record_evidence(
                "provider.history_recovery",
                json!({"eligible":false,"reason":reason}),
            );
            return error;
        }
        let mut recovery = self.recovery.clone();
        recovery
            .fingerprints
            .extend(self.candidates.iter().cloned());
        context.trace().record_evidence("provider.history_recovery", json!({"eligible":true,"action":"same_account_recovery","excludedItems":recovery.fingerprints.len()}));
        error.with_request_recovery(RequestRecoveryData::new(recovery))
    }

    async fn burn_session_epoch(
        &self,
        context: &AttemptContext,
        session_reset: &CodexSessionResetState,
        cache: &dyn ProviderHistoryExclusionPort,
    ) {
        let Some(scope) = self.session_reset_scope.as_ref() else {
            return;
        };
        let next_epoch = self.active_session_epoch.saturating_add(1);
        let stored = session_reset.commit_epoch(scope, next_epoch, self.ttl);
        context.trace().record_evidence(
            "provider.session_reset_cache",
            json!({"operation":"burn_advance", "stored":stored, "fromEpoch":self.active_session_epoch, "epoch":next_epoch}),
        );
        // 同步记住当前已剥离与待剥离的旧加密推理项，避免下一笔跳到新代次时把旧密文再次发往上游
        let mut burned_fingerprints = self.recovery.fingerprints.clone();
        burned_fingerprints.extend(self.candidates.iter().cloned());
        if !burned_fingerprints.is_empty()
            && let Some(target_scope) = self.session_reset_cache_scope.as_ref()
        {
            let result = tokio::select! {
                biased;
                () = context.cancellation().cancelled() => None,
                result = tokio::time::timeout(CACHE_TIMEOUT, cache.merge(target_scope, &burned_fingerprints, self.ttl)) => Some(result),
            };
            let stored = matches!(result, Some(Ok(Ok(true))));
            context.trace().record_evidence(
                "provider.history_cache",
                json!({"operation":"merge", "stored":stored, "excludedItems":burned_fingerprints.len()}),
            );
        }
    }

    async fn map_session_unavailable(
        &self,
        error: ProviderError,
        rejection: ApiKeySessionResetRejection,
        replay_closed: bool,
        context: &AttemptContext,
        session_reset: &CodexSessionResetState,
        cache: &dyn ProviderHistoryExclusionPort,
    ) -> ProviderError {
        let rebuild = rejection == ApiKeySessionResetRejection::RebuildOutcomeUnknown;
        // 历史项清理的末次重试没有切换会话代次，失败时不能作废现有会话
        let final_attempt = context.request_recovery().is_some_and(|data| {
            data.is_final_attempt()
                && data
                    .downcast_ref::<HistoryRecovery>()
                    .is_some_and(|recovery| recovery.session_epoch.is_some())
        });
        // 常规会话重置后再次收到明确会话不可用或重建结果未知时，作废该代次并允许在原账号做最后 1 次新会话尝试
        let followup_final_reset = context.request_recovery().is_some()
            && !final_attempt
            && self.pending_session_commit
            && matches!(
                rejection,
                ApiKeySessionResetRejection::SessionUnavailable
                    | ApiKeySessionResetRejection::RebuildOutcomeUnknown
            );
        let already_attempted = context.request_recovery().is_some() && !followup_final_reset;
        let blocker = [
            (replay_closed, "output_delivered"),
            (
                error.send_state() == UpstreamSendState::Ambiguous,
                "send_ambiguous",
            ),
            (context.cancellation().is_cancelled(), "cancelled"),
            (context.deadline().is_elapsed(), "deadline_elapsed"),
            (already_attempted, "recovery_already_attempted"),
            (self.session_reset_scope.is_none(), "session_scope_missing"),
        ]
        .into_iter()
        .find_map(|(blocked, reason)| blocked.then_some(reason));
        let blocker = if rebuild {
            blocker.or(self.eligibility.rebuild.err())
        } else {
            blocker
        };
        if let Some(reason) = blocker {
            // 末次重建再次被拒绝时也跳过该代次，但不再发送当前请求
            if (rejection == ApiKeySessionResetRejection::FirstOutputAttemptEnded
                && reason != "session_scope_missing")
                || (final_attempt && reason == "recovery_already_attempted")
            {
                self.burn_session_epoch(context, session_reset, cache).await;
            }
            context.trace().record_evidence(
                "provider.session_reset",
                json!({"eligible":false,"reason":reason,"trigger":rejection.as_str()}),
            );
            return error;
        }
        if self.incremental {
            if rejection == ApiKeySessionResetRejection::FirstOutputAttemptEnded {
                self.burn_session_epoch(context, session_reset, cache).await;
            }
            context.trace().record_evidence("provider.session_reset", json!({"eligible":false,"reason":"incremental_history","action":"client_full_replay","trigger":rejection.as_str()}));
            return project_continuation_replay_error(
                error,
                "upstream_session_unavailable_requires_full_input",
            );
        }
        if let Err(reason) = self.eligibility.session_reset {
            context.trace().record_evidence(
                "provider.session_reset",
                json!({"eligible":false,"reason":reason,"trigger":rejection.as_str()}),
            );
            return error;
        }
        let next_epoch = self.active_session_epoch.saturating_add(1);
        let mut recovery = self.recovery.clone();
        recovery.session_epoch = Some(next_epoch);
        recovery.require_rebuild_eligibility = rebuild;
        // 切换新会话代次时同步剔除旧加密推理项，避免二次撞上跨会话密文拒收
        recovery
            .fingerprints
            .extend(self.candidates.iter().cloned());
        let excluded_items = recovery.fingerprints.len();
        let enter_final_attempt = rebuild || followup_final_reset;
        let mut data = RequestRecoveryData::new(recovery);
        if enter_final_attempt {
            // 先作废已拒绝或结果未知的会话代次，避免后续请求反复命中同一损坏代次
            self.burn_session_epoch(context, session_reset, cache).await;
            data = data.into_final_attempt();
        }
        context.trace().record_evidence(
            "provider.session_reset",
            json!({
                "eligible":true, "action":"same_account_session_reset", "trigger":rejection.as_str(),
                "fromEpoch":self.active_session_epoch, "toEpoch":next_epoch,
                "excludedItems":excluded_items, "finalAttempt":enter_final_attempt,
            }),
        );
        error.with_approved_request_recovery(data)
    }

    pub(super) fn wrap(
        self,
        mut events: EventStream,
        context: AttemptContext,
        cache: Arc<dyn ProviderHistoryExclusionPort>,
        session_reset: CodexSessionResetState,
    ) -> EventStream {
        Box::pin(async_stream::try_stream! {
            let mut state = self;
            let mut replay_closed = false;
            while let Some(event) = events.next().await {
                let event = match event {
                    Ok(event) => event,
                    Err(error) => {
                        let error = state
                            .map_error(error, replay_closed, &context, &session_reset, cache.as_ref())
                            .await;
                        Err(error)?;
                        unreachable!()
                    }
                };
                let semantic_output = event.wire_event().is_some_and(|wire| {
                    crate::transport::protocol::responses::response_event_signals(wire.event_type(), wire.data()).semantic_output
                }) || event.canonical_facts().iter().any(|fact| matches!(fact,
                    GatewayEvent::TextDelta(_) | GatewayEvent::ReasoningDelta(_) | GatewayEvent::ToolCallDelta(_)));
                let completed = event.canonical_facts().iter().any(|fact| matches!(fact, GatewayEvent::Completed(_)))
                    || event.wire_event().is_some_and(|wire| wire.event_type() == Some("response.completed")
                        && wire.data().pointer("/response/id").and_then(Value::as_str).is_some_and(|id| !id.is_empty())
                        && wire.data().pointer("/response/status").and_then(Value::as_str) == Some("completed"));
                replay_closed |= event.has_client_event() && !event.is_replayable_prelude();
                // 仅成功终态确认恢复，整批缓存本次重试实际移除的明文推理 ID
                if completed && let Some((scope, ids)) = state.pending_inline_commit.take() {
                    let excluded_items = ids.len();
                    let result = tokio::select! {
                        biased;
                        () = context.cancellation().cancelled() => None,
                        result = tokio::time::timeout(CACHE_TIMEOUT, cache.merge(&scope, &ids, state.ttl)) => Some(result),
                    };
                    let stored = matches!(result, Some(Ok(Ok(true))));
                    context.trace().record_evidence("provider.history_cache", json!({"operation":"merge_inline", "stored":stored, "excludedItems":excluded_items}));
                }
                if semantic_output || completed {
                    // 即使事件未直接投递客户端，已观察到正文、工具调用或成功终态也不能再次重建
                    state.inline_ids.clear();
                    state.eligibility.rebuild = Err("execution_observed");
                    let committed_session = state.pending_session_commit;
                    if state.pending_session_commit {
                        state.pending_session_commit = false;
                        if let Some(scope) = state.session_reset_scope.as_ref() {
                            let stored = session_reset.commit_epoch(scope, state.active_session_epoch, state.ttl);
                            context.trace().record_evidence("provider.session_reset_cache", json!({"operation":"commit", "stored":stored, "epoch":state.active_session_epoch}));
                        }
                    }
                    if state.pending_history_commit {
                        state.pending_history_commit = false;
                        // 会话重置剔除的旧密文跟随会话代次作用域，确保同 session-id 切换 thread-id 时也能命中排除
                        let target_scope = if committed_session {
                            state
                                .session_reset_cache_scope
                                .as_ref()
                                .unwrap_or(&state.cache_scope)
                        } else {
                            &state.cache_scope
                        };
                        let result = tokio::select! {
                            biased;
                            () = context.cancellation().cancelled() => None,
                            result = tokio::time::timeout(CACHE_TIMEOUT, cache.merge(target_scope, &state.recovery.fingerprints, state.ttl)) => Some(result),
                        };
                        let stored = matches!(result, Some(Ok(Ok(true))));
                        context.trace().record_evidence("provider.history_cache", json!({"operation":"merge", "stored":stored, "excludedItems":state.recovery.fingerprints.len()}));
                    }
                }
                yield event;
            }
        })
    }
}

fn parse_call_id_input_index(param: &str) -> Option<usize> {
    let rest = if let Some(rest) = param.strip_prefix("input[") {
        rest.strip_suffix("].call_id")?
    } else {
        param.strip_prefix("input.")?.strip_suffix(".call_id")?
    };
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

fn parse_call_id_index_from_message(message: &str) -> Option<usize> {
    // 仅识别标准参数拒绝前缀，避免把正文中偶然出现的字段名误判为被拒下标
    let after = [
        "Missing required parameter: '",
        "Invalid '",
        "Invalid type for '",
        "Invalid value for '",
    ]
    .into_iter()
    .find_map(|prefix| message.strip_prefix(prefix))?;
    let (param, _) = after.split_once('\'')?;
    parse_call_id_input_index(param)
}

fn rejected_call_id_index(error: &ProviderError, fields: &UpstreamFailureFields) -> Option<usize> {
    if !matches!(
        fields.code.as_deref(),
        None | Some(
            "invalid_request_error"
                | "missing_required_parameter"
                | "empty_string"
                | "invalid_type"
                | "invalid_value"
        )
    ) {
        return None;
    }
    if let Some(raw_str) = error.raw_upstream_error().map(|raw| raw.as_str())
        && let Ok(raw) = serde_json::from_str::<Value>(raw_str)
    {
        let detail = crate::transport::protocol::responses::upstream_error_object(&raw);
        match detail.get("param") {
            Some(Value::String(param)) => return parse_call_id_input_index(param),
            Some(Value::Null) | None => (),
            Some(_) => return None,
        }
    }
    parse_call_id_index_from_message(fields.message.as_deref()?)
}

fn unavailable(reason: &'static str) -> ProviderError {
    provider_error(ProviderErrorKind::InvalidRequest, UpstreamSendState::NotSent)
        .with_retry_prohibited()
        .with_diagnostic(ProviderDiagnostic::new("history recovery cannot replay this input").with_classification("prepare", reason))
        .with_client_visible_upstream_error(ClientVisibleUpstreamError::new(
            "History recovery requires self-contained readable messages and paired tool calls and results.",
            Some("portable_history_unavailable".to_owned()), Some("invalid_request_error".to_owned()),
        ))
}
