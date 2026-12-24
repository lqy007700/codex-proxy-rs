//! 在出站副本中隔离账号的追踪标识，不改变本地亲和、续接引用或业务正文

use gateway_protocol::openai::CodexGuardianRole;
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::automatic_context::{locate_contexts, rewrite_git_context};
use super::request::serialize_ascii_turn_metadata;

// 轮次及父子轮次引用保留客户端原值，避免改变官方轮次身份与 UUIDv7 语义
const ID_FIELDS: &[&str] = &[
    "session_id",
    "thread_id",
    "window_id",
    "context_window_id",
    "parent_thread_id",
    "guardian_classifier_source_thread_id",
    "prediction_source_thread_id",
    "forked_from_thread_id",
    "conversation_id",
    "x-codex-window-id",
    "x-codex-parent-thread-id",
    "x-client-request-id",
    "codexWindowId",
    "parentThreadId",
];
const METADATA_FIELDS: &[&str] = &["turnMetadata", "turn_metadata", "x-codex-turn-metadata"];
// Live 的 x-session-id 与 voice-session-id 是业务会话引用，必须原样传递
const ID_HEADERS: &[&str] = &[
    "session-id",
    "thread-id",
    "x-codex-window-id",
    "x-codex-parent-thread-id",
    "x-client-request-id",
];

use bytes::Bytes;
use gateway_core::policy::ClientApiKeyId;
fn scoped_id(installation_id: &str, session_epoch: u64, original: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"codex-account-correlation-v1\0");
    digest.update(installation_id.as_bytes());
    if session_epoch > 0 {
        // 仅在显式重置代次后混入盐值，epoch=0 保持与既有派生字节一致
        digest.update(b"\0session-epoch:");
        digest.update(session_epoch.to_be_bytes());
    }
    digest.update(b"\0");
    digest.update(original.as_bytes());
    let hash = digest.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&hash[..16]);
    if let Some(id) = uuid::Uuid::parse_str(original).ok().filter(|id| {
        id.get_version() == Some(uuid::Version::SortRand)
            && id.get_variant() == uuid::Variant::RFC4122
    }) {
        // 官方线程与会话使用 UUIDv7；保留毫秒时间，仅按账号隔离随机部分
        bytes[..6].copy_from_slice(&id.as_bytes()[..6]);
        bytes[6] = (bytes[6] & 0x0f) | 0x70;
    } else {
        // 自定义缓存键及非 v7 标识沿用稳定映射，不为它们补造创建时间
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
    }
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

fn scoped_field_id(
    installation_id: &str,
    session_epoch: u64,
    field: &str,
    original: &str,
) -> String {
    // context_window_id 是独立标识，仅官方复合窗口字段引用 thread_id
    if matches!(
        field,
        "window_id" | "x-codex-window-id" | "codexWindowId" | "windowId"
    ) && let Some((thread_id, number)) = original.split_once(':')
        && uuid::Uuid::parse_str(thread_id).is_ok()
        && number
            .parse::<u64>()
            .is_ok_and(|value| value.to_string() == number)
    {
        return format!(
            "{}:{number}",
            scoped_id(installation_id, session_epoch, thread_id)
        );
    }
    scoped_id(installation_id, session_epoch, original)
}

/// Search 的 id 是会话关联键，仅替换该值的原始字节，保留其他字段、重复键和空白
pub(super) fn scope_search_body(body: bytes::Bytes, installation_id: Option<&str>) -> bytes::Bytes {
    #[derive(serde::Deserialize)]
    struct SearchIdentity<'a> {
        #[serde(borrow)]
        id: Option<&'a serde_json::value::RawValue>,
    }
    let Some(installation_id) = installation_id else {
        return body;
    };
    let Ok(identity) = serde_json::from_slice::<SearchIdentity<'_>>(&body) else {
        return body;
    };
    let Some(raw) = identity.id.map(serde_json::value::RawValue::get) else {
        return body;
    };
    let Ok(original) = serde_json::from_str::<String>(raw) else {
        return body;
    };
    if original.is_empty() {
        return body;
    }
    // from_slice 返回的 RawValue 借用原始正文，跨度不包含相邻键或分隔符
    let offset = raw.as_ptr() as usize - body.as_ptr() as usize;
    let replacement = format!("\"{}\"", scoped_id(installation_id, 0, &original));
    let mut scoped = Vec::with_capacity(body.len() - raw.len() + replacement.len());
    scoped.extend_from_slice(&body[..offset]);
    scoped.extend_from_slice(replacement.as_bytes());
    scoped.extend_from_slice(&body[offset + raw.len()..]);
    scoped.into()
}

pub(crate) fn scope_file_thread(
    body: &Bytes,
    raw: &serde_json::value::RawValue,
    original: &str,
    key: &ClientApiKeyId,
) -> Bytes {
    replace_body_id(body, raw.get(), original, key.as_str())
}

fn replace_body_id(body: &[u8], raw: &str, original: &str, scope: &str) -> Bytes {
    let replacement = format!("\"{}\"", scoped_id(scope, 0, original));
    replace_body_fragment(body, raw, &replacement)
}

// raw 必须借用自 body，按位置替换，避免误改内容相同的其他字段
pub(crate) fn replace_body_fragment(body: &[u8], raw: &str, replacement: &str) -> Bytes {
    let offset = raw.as_ptr() as usize - body.as_ptr() as usize;
    let mut scoped = Vec::with_capacity(body.len() - raw.len() + replacement.len());
    scoped.extend_from_slice(&body[..offset]);
    scoped.extend_from_slice(replacement.as_bytes());
    scoped.extend_from_slice(&body[offset + raw.len()..]);
    scoped.into()
}

pub(crate) fn scope_mcp_metadata(meta: &mut Map<String, Value>, key: &ClientApiKeyId) {
    map_fields(
        meta,
        key.as_str(),
        0,
        &["threadId", "sessionId", "windowId"],
    );
    if let Some(turn) = meta.get_mut("x-codex-turn-metadata") {
        scope_metadata(turn, key.as_str(), 0);
    }
}
fn map_fields(
    object: &mut Map<String, Value>,
    installation_id: &str,
    session_epoch: u64,
    fields: &[&str],
) -> usize {
    let mut changed = 0;
    for key in fields {
        if let Some(Value::String(value)) = object.get_mut(*key)
            && !value.is_empty()
        {
            *value = scoped_field_id(installation_id, session_epoch, key, value);
            changed += 1;
        }
    }
    changed
}

fn scope_metadata(value: &mut Value, installation_id: &str, session_epoch: u64) {
    match value {
        Value::Object(object) => {
            map_fields(object, installation_id, session_epoch, ID_FIELDS);
        }
        Value::String(raw) => {
            if let Ok(Value::Object(mut object)) = serde_json::from_str(raw)
                && map_fields(&mut object, installation_id, session_epoch, ID_FIELDS) > 0
                && let Some(encoded) = serialize_ascii_turn_metadata(&Value::Object(object))
            {
                *raw = encoded;
            }
        }
        _ => {}
    }
}

pub(super) fn scope_headers(
    headers: &mut HeaderMap,
    installation_id: Option<&str>,
    session_epoch: u64,
) {
    let Some(installation_id) = installation_id else {
        return;
    };
    for name in ID_HEADERS {
        let values: Vec<_> = headers
            .get_all(*name)
            .iter()
            .map(|value| {
                value
                    .to_str()
                    .ok()
                    .filter(|value| !value.is_empty())
                    .and_then(|value| {
                        HeaderValue::from_str(&scoped_field_id(
                            installation_id,
                            session_epoch,
                            name,
                            value,
                        ))
                        .ok()
                    })
                    .unwrap_or_else(|| value.clone())
            })
            .collect();
        headers.remove(*name);
        for value in values {
            headers.append(*name, value);
        }
    }
    let values: Vec<_> = headers
        .get_all("x-codex-turn-metadata")
        .iter()
        .map(|value| {
            let Ok(raw) = value.to_str() else {
                return value.clone();
            };
            let mut metadata = Value::String(raw.to_owned());
            scope_metadata(&mut metadata, installation_id, session_epoch);
            metadata
                .as_str()
                .and_then(|raw| HeaderValue::from_str(raw).ok())
                .unwrap_or_else(|| value.clone())
        })
        .collect();
    headers.remove("x-codex-turn-metadata");
    for value in values {
        headers.append("x-codex-turn-metadata", value);
    }
}

fn guardian_cache_key(
    metadata: &Value,
    role: CodexGuardianRole,
    cache: &str,
    installation_id: &str,
    session_epoch: u64,
) -> Option<String> {
    let (prefix, original) = cache.split_once(':')?;
    uuid::Uuid::parse_str(original).ok()?;
    let source = match (role, prefix) {
        (CodexGuardianRole::Reviewer, "guardian") => {
            metadata.get("x-codex-parent-thread-id")?.as_str()? == original
        }
        (CodexGuardianRole::Classifier, "guardian-v2") => {
            let turn: Value =
                serde_json::from_str(metadata.get("x-codex-turn-metadata")?.as_str()?).ok()?;
            turn.get("guardian_classifier_source_thread_id")?.as_str()? == original
        }
        _ => return None,
    };
    source.then(|| {
        format!(
            "{prefix}:{}",
            scoped_id(installation_id, session_epoch, original)
        )
    })
}

/// 出站关联标识按客户端和账号隔离，安装标识仍沿用画像设置
pub(crate) fn response_scope(client_key: &str, account: &str, installation_id: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"codex-client-account-correlation-v1\0");
    for part in [client_key, account, installation_id] {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    hex::encode(digest.finalize())
}

pub(super) fn scope_request(
    body: &mut Value,
    headers: &mut HeaderMap,
    installation_id: Option<&str>,
    session_epoch: u64,
    omit_session_ids: bool,
    guardian: Option<CodexGuardianRole>,
) {
    scope_headers(headers, installation_id, session_epoch);
    let Some(installation_id) = installation_id else {
        return;
    };
    if let Some(object) = body.as_object_mut() {
        map_fields(object, installation_id, session_epoch, ID_FIELDS);
        // 官方 Guardian 的复合缓存键引用父线程；自定义键仍作为一个整体隔离
        if let Some(cache) = object
            .get("prompt_cache_key")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            let mapped = guardian
                .and_then(|role| {
                    guardian_cache_key(
                        object.get("client_metadata")?,
                        role,
                        cache,
                        installation_id,
                        session_epoch,
                    )
                })
                .unwrap_or_else(|| scoped_id(installation_id, session_epoch, cache));
            object.insert("prompt_cache_key".into(), Value::from(mapped));
        }
        for key in METADATA_FIELDS {
            if let Some(value) = object.get_mut(*key) {
                scope_metadata(value, installation_id, session_epoch);
            }
        }
        if let Some(Value::Object(metadata)) = object.get_mut("client_metadata") {
            map_fields(metadata, installation_id, session_epoch, ID_FIELDS);
            for key in METADATA_FIELDS {
                if let Some(value) = metadata.get_mut(*key) {
                    scope_metadata(value, installation_id, session_epoch);
                }
            }
        }
    }
    scope_git_context(
        body,
        (!omit_session_ids).then_some((installation_id, session_epoch)),
    );
}

pub(super) fn omit_git_session_ids(body: &mut Value) {
    scope_git_context(body, None);
}

pub(super) fn has_git_context(body: &Value) -> bool {
    locate_contexts(body, true, || Ok(())).is_ok_and(|targets| !targets.is_empty())
}

fn scope_git_context(body: &mut Value, scope: Option<(&str, u64)>) {
    // 只处理官方自动 Git 上下文的关联字段，不扫描普通用户输入和工具输出
    let Ok(targets) = locate_contexts(body, true, || Ok(())) else {
        return;
    };
    for target in targets {
        let Some(Value::String(text)) = body.pointer_mut(&target.path) else {
            continue;
        };
        if text.len() > 1024 * 1024 || !target.is_complete(text) {
            continue;
        }
        let _ = rewrite_git_context(text, 1024 * 1024, |value| {
            Ok(value.as_object_mut().map_or(0, |object| {
                if let Some((installation_id, session_epoch)) = scope {
                    map_fields(
                        object,
                        installation_id,
                        session_epoch,
                        &["sessionId", "threadId"],
                    )
                } else {
                    let before = object.len();
                    object.remove("sessionId");
                    object.remove("threadId");
                    before - object.len()
                }
            }))
        });
    }
}

/// 在本地匹配副本中先恢复新账号下的轮次标识，再对副本执行同一套隐私规则
pub(super) fn restore_turn_ids(
    headers: &mut HeaderMap,
    switch: &super::protocol::responses::AccountSwitch,
    installation_id: &str,
    session_epoch: u64,
) {
    for (name, value) in headers.iter_mut() {
        if name != "x-codex-turn-metadata" {
            continue;
        }
        let Ok(mut metadata) = serde_json::from_slice::<Map<String, Value>>(value.as_bytes())
        else {
            continue;
        };
        for (index, name, id) in &switch.turn_ids {
            if !metadata.contains_key(name) {
                let id = if id.is_empty() {
                    String::new()
                } else {
                    scoped_field_id(installation_id, session_epoch, name, id)
                };
                metadata.shift_insert(
                    (*index).min(metadata.len()),
                    name.clone(),
                    Value::String(id),
                );
            }
        }
        if let Some(encoded) = serialize_ascii_turn_metadata(&Value::Object(metadata))
            && let Ok(restored) = HeaderValue::from_str(&encoded)
        {
            *value = restored;
        }
    }
}

pub(super) fn turn_metadata_profile(value: &HeaderValue) -> Option<String> {
    let mut metadata = serde_json::from_slice::<Map<String, Value>>(value.as_bytes()).ok()?;
    // turn_id 与连接归属无关，下一轮仍需匹配经隐私改写的工作区和其余握手字段
    metadata.shift_remove("turn_id");
    // 清理字段时对象顺序可能变化，同一份元数据应产生相同的连接画像
    let mut metadata = Value::Object(metadata);
    metadata.sort_all_objects();
    serialize_ascii_turn_metadata(&metadata)
}
