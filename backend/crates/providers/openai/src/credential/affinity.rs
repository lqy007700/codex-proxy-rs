//! 逻辑会话账号绑定与线程传输隔离键的单向派生

use gateway_core::operation::{ProtocolPayload, RawJsonPayload};
use gateway_core::provider_ports::{ProviderSessionAffinityKey, ProviderSessionAlias};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::request_identity::{account_session_with_headers, follows_session_with_headers};
use crate::transport::protocol::responses::CodexResponsesRequest;
use crate::transport::request::derive_conversation_anchor;

const AFFINITY_KEY_HASH_LENGTH: usize = 12;
const PREFERENCE_HEADERS: [&str; 2] = ["x-session-id", "x-conversation-id"];

/// 一次请求派生出的账号亲和键及其结构化日志上下文
pub(crate) struct CodexSessionAffinity {
    key: ProviderSessionAffinityKey,
    turn_alias: Option<(ProviderSessionAffinityKey, ProviderSessionAlias)>,
    key_hash: String,
    anchor_source: &'static str,
    anchor: String,
    session_id: Option<String>,
    follow_only: bool,
}

impl CodexSessionAffinity {
    pub(crate) fn from_turn_alias(
        turn: ProviderSessionAffinityKey,
        alias: ProviderSessionAlias,
    ) -> Self {
        // 旧轮次可能登记在线程绑定下，统一还原为会话身份并保留原记录用于续期
        let root = alias.root_session_key.as_ref();
        let key = root.unwrap_or(&alias.session_key).clone();
        Self {
            key_hash: short_key_hash(&key),
            key,
            anchor_source: "turn-session",
            anchor: String::new(),
            session_id: None,
            follow_only: root.is_some() || alias.follow_only,
            turn_alias: Some((turn, alias)),
        }
    }

    pub(crate) fn turn_alias(&self) -> Option<&ProviderSessionAffinityKey> {
        self.turn_alias.as_ref().map(|(key, _)| key)
    }

    pub(crate) fn alias_record(&self) -> ProviderSessionAlias {
        // 当前请求可加严跟随约束，续期仍保留轮次最初登记的身份，不能改写关联
        self.turn_alias
            .as_ref()
            .map(|(_, alias)| alias.clone())
            .unwrap_or_else(|| ProviderSessionAlias {
                session_key: self.key.clone(),
                follow_only: self.follow_only,
                root_session_key: None,
            })
    }

    pub(crate) const fn follow_only(&self) -> bool {
        self.follow_only
    }

    pub(crate) fn with_follow_only(mut self, follow_only: bool) -> Self {
        self.follow_only |= follow_only;
        self
    }

    #[must_use]
    pub(crate) const fn key(&self) -> &ProviderSessionAffinityKey {
        &self.key
    }

    #[must_use]
    pub(crate) fn key_hash(&self) -> &str {
        &self.key_hash
    }

    /// 返回可持久化的客户端作用域不透明会话关联值
    #[must_use]
    pub(crate) fn persistence_hash(&self) -> &str {
        self.key.expose_to_store()
    }

    #[must_use]
    pub(crate) const fn anchor_source(&self) -> &'static str {
        self.anchor_source
    }

    #[must_use]
    pub(crate) fn anchor(&self) -> &str {
        // 外部业务头可能包含不透明标识，日志只输出绑定摘要
        if self.is_header_preference() {
            self.key_hash()
        } else {
            &self.anchor
        }
    }

    pub(crate) fn is_header_preference(&self) -> bool {
        PREFERENCE_HEADERS.contains(&self.anchor_source)
    }

    #[must_use]
    pub(crate) fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    #[must_use]
    pub(crate) const fn session_id_present(&self) -> bool {
        self.session_id.is_some()
    }

    #[must_use]
    pub(crate) fn into_key(self) -> ProviderSessionAffinityKey {
        self.key
    }
}

pub(crate) fn derive_codex_session_affinity(
    request: &CodexResponsesRequest,
    client_api_key_id: &(impl AsRef<str> + ?Sized),
) -> Option<CodexSessionAffinity> {
    root_session_affinity(
        request.client_account_session_id.as_deref(),
        client_api_key_id,
    )
    .map(|affinity| affinity.with_follow_only(request.client_account_follow_only))
}

/// Chat 已在 API 入口转为 Responses，两个入口按同一调用方和头名隔离选号提示
pub(crate) fn derive_header_preference(
    request: &CodexResponsesRequest,
    namespace: &str,
) -> Option<CodexSessionAffinity> {
    if request.client_account_follow_only || request.previous_response_id().is_some() {
        return None;
    }
    PREFERENCE_HEADERS.into_iter().find_map(|name| {
        let id = request
            .passthrough_headers
            .get_all(name)
            .iter()
            .find_map(|value| non_empty(value.to_str().ok()))?;
        session_affinity(name, id.to_owned(), None, namespace)
    })
}

pub(crate) fn root_session_affinity(
    session_id: Option<&str>,
    client_api_key_id: &(impl AsRef<str> + ?Sized),
) -> Option<CodexSessionAffinity> {
    let session_id = non_empty(session_id)?;
    session_affinity(
        "root-session",
        session_id.to_owned(),
        Some(session_id.to_owned()),
        client_api_key_id,
    )
}

/// Messages 会话只参与账号绑定，不作为 OpenAI 轮次或续接身份
pub(crate) fn derive_messages_session_affinity(
    payload: &ProtocolPayload,
    headers: &[gateway_core::engine::middleware::MiddlewareHeader],
    namespace: &(impl AsRef<str> + ?Sized),
) -> Option<CodexSessionAffinity> {
    if payload.protocol() != gateway_protocol::anthropic::ANTHROPIC_PROTOCOL {
        return None;
    }
    let passthrough = crate::transport::request::decode_passthrough_headers(payload.context());
    let header = headers
        .iter()
        .find(|header| {
            header
                .name()
                .eq_ignore_ascii_case("x-claude-code-session-id")
        })
        .map(|header| std::str::from_utf8(header.value()).ok())
        .unwrap_or_else(|| {
            passthrough
                .get("x-claude-code-session-id")
                .and_then(|value| value.to_str().ok())
        });
    let session = gateway_protocol::anthropic::claude_session_id(payload.body(), header)?;
    session_affinity("claude-session", session.clone(), Some(session), namespace)
}

/// 原生 JSON 端点与 Responses 共用绑定命名空间，Search id 是逻辑会话身份
pub(crate) fn derive_codex_endpoint_session_affinity(
    payload: &RawJsonPayload,
    client_api_key_id: &(impl AsRef<str> + ?Sized),
    body_session_field: &str,
) -> Option<CodexSessionAffinity> {
    derive_endpoint_affinity_with_headers(payload, client_api_key_id, body_session_field, &[])
}

pub(crate) fn derive_endpoint_affinity_with_headers(
    payload: &RawJsonPayload,
    client_api_key_id: &(impl AsRef<str> + ?Sized),
    body_session_field: &str,
    headers: &[gateway_core::engine::middleware::MiddlewareHeader],
) -> Option<CodexSessionAffinity> {
    let mut body = serde_json::from_slice::<Map<String, Value>>(payload.body()).unwrap_or_default();
    if let Some(session) = body.get(body_session_field).cloned() {
        body.entry("session_id").or_insert(session);
    }
    let session_id = account_session_with_headers(&body, payload.context(), headers)?;
    session_affinity(
        "root-session",
        session_id.clone(),
        Some(session_id),
        client_api_key_id,
    )
    .map(|affinity| {
        affinity.with_follow_only(follows_session_with_headers(
            &body,
            payload.context(),
            headers,
        ))
    })
}

pub(crate) fn derive_context_affinity_with_headers(
    context: &Map<String, Value>,
    client_api_key_id: &(impl AsRef<str> + ?Sized),
    headers: &[gateway_core::engine::middleware::MiddlewareHeader],
) -> Option<CodexSessionAffinity> {
    let session_id = account_session_with_headers(&Map::new(), context, headers)?;
    session_affinity(
        "root-session",
        session_id.clone(),
        Some(session_id),
        client_api_key_id,
    )
    .map(|affinity| {
        affinity.with_follow_only(follows_session_with_headers(&Map::new(), context, headers))
    })
}

pub(crate) fn derive_live_session_affinity(
    request: &gateway_core::operation::ProviderHttpRequest,
    headers: &[gateway_core::engine::middleware::MiddlewareHeader],
    client_api_key_id: &(impl AsRef<str> + ?Sized),
) -> Option<CodexSessionAffinity> {
    let mut effective = headers.to_vec();
    effective.extend(
        request
            .headers()
            .iter()
            .filter(|h| {
                !headers
                    .iter()
                    .any(|override_header| override_header.name().eq_ignore_ascii_case(h.name()))
            })
            .map(|h| {
                gateway_core::engine::middleware::MiddlewareHeader::new(h.name(), h.value().clone())
            }),
    );
    // x-session-id 是实时通话身份，不代表根对话；只消费官方发送的 session-id
    let session_id = account_session_with_headers(&Map::new(), &Map::new(), &effective)?;
    session_affinity(
        "root-session",
        session_id.clone(),
        Some(session_id),
        client_api_key_id,
    )
    .map(|affinity| {
        affinity.with_follow_only(follows_session_with_headers(
            &Map::new(),
            &Map::new(),
            &effective,
        ))
    })
}

/// HTTP 降级等传输状态仍按线程隔离，不能跟随整个对话的账号绑定扩大范围
pub(crate) fn derive_codex_transport_key(
    request: &CodexResponsesRequest,
    client_api_key_id: &(impl AsRef<str> + ?Sized),
) -> Option<ProviderSessionAffinityKey> {
    let (source, anchor) = non_empty(request.client_thread_id.as_deref())
        .map(|thread| ("thread-transport", thread.to_owned()))
        .or_else(|| derive_conversation_anchor(request))?;
    session_affinity(source, anchor, None, client_api_key_id).map(CodexSessionAffinity::into_key)
}

fn session_affinity(
    anchor_source: &'static str,
    anchor: String,
    session_id: Option<String>,
    client_api_key_id: &(impl AsRef<str> + ?Sized),
) -> Option<CodexSessionAffinity> {
    let session_key = opaque_affinity_key(anchor_source, &anchor)?;
    let key = opaque_affinity_key(
        "client-session",
        &format!(
            "{}\0{}",
            client_api_key_id.as_ref(),
            session_key.expose_to_store()
        ),
    )?;
    let key_hash = short_key_hash(&key);
    Some(CodexSessionAffinity {
        key,
        turn_alias: None,
        key_hash,
        anchor_source,
        anchor,
        session_id,
        follow_only: false,
    })
}

fn short_key_hash(key: &ProviderSessionAffinityKey) -> String {
    // 亲和键本身已经是 SHA-256；日志沿用 WebSocket 诊断的 12 位短哈希长度
    key.expose_to_store()
        .chars()
        .take(AFFINITY_KEY_HASH_LENGTH)
        .collect()
}

pub(crate) fn opaque_affinity_key(domain: &str, value: &str) -> Option<ProviderSessionAffinityKey> {
    let mut hasher = Sha256::new();
    hasher.update(b"codex-session-affinity-v1\0");
    hasher.update(domain.as_bytes());
    hasher.update(b"\0");
    hasher.update(value.as_bytes());
    ProviderSessionAffinityKey::try_new(hex::encode(hasher.finalize())).ok()
}

/// 恢复旧版 `cyber_policy` 的会话隔离键
///
/// 它只接受显式 session/conversation 或客户端明确给出的 prompt cache key，避免将
/// 请求内容哈希误当成长会话；`previous_response_id` 续写不参与该策略
pub(crate) fn derive_codex_cyber_policy_session_key(
    request: &CodexResponsesRequest,
    client_api_key_id: &(impl AsRef<str> + ?Sized),
) -> Option<ProviderSessionAffinityKey> {
    if request.previous_response_id().is_some() {
        return None;
    }
    let session_id = non_empty(request.client_session_id.as_deref())
        .or_else(|| non_empty(request.client_conversation_id.as_deref()))
        .or_else(|| {
            request
                .explicit_prompt_cache_key
                .then(|| request.prompt_cache_key())
                .flatten()
                .and_then(|value| non_empty(Some(value)))
        })?;
    let mut hasher = Sha256::new();
    hasher.update(b"cyber-policy-session\0");
    hasher.update(client_api_key_id.as_ref().as_bytes());
    hasher.update(b"\0");
    hasher.update(session_id.as_bytes());
    ProviderSessionAffinityKey::try_new(hex::encode(hasher.finalize())).ok()
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// 官方 Images 的轮次 ID 与 Responses turn_id 对应，关联必须隔离客户端 API Key
pub(crate) fn derive_turn_alias(
    turn_id: &str,
    client: &(impl AsRef<str> + ?Sized),
) -> Option<ProviderSessionAffinityKey> {
    let turn_id = non_empty(Some(turn_id))?;
    opaque_affinity_key("client-turn", &format!("{}\0{turn_id}", client.as_ref()))
}
