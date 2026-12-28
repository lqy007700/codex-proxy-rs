//! 会话账号绑定的 Redis 版本快照、原子认领与续期

use std::time::Duration;

use gateway_core::account::ProviderAccountId;
use gateway_core::policy::ClientApiKeyId;
use gateway_core::provider_ports::{
    ProviderResourceStore, ProviderSessionAffinityKey, ProviderSessionAffinityPort,
    ProviderSessionBinding, ProviderStoreError, ProviderStoreErrorKind,
    ProviderTokenRequestAdmission, ProviderTokenRequestState, ResourceUpdate,
};
use gateway_core::routing::ProviderKind;
use redis::aio::ConnectionManager;

use crate::StoreResult;

use super::{namespace, resource_fingerprint};

const MAX_SESSION_AFFINITY_TTL: Duration =
    Duration::from_secs(gateway_core::account::MAX_SESSION_AFFINITY_TTL_HOURS as u64 * 3600);
const ACTIVE_SESSION_TTL: Duration = Duration::from_secs(120);

// 比较完整记录而非账号 ID；冲突时既不改绑定，也不续期
const COMPARE_AND_BIND_SCRIPT: &str = r#"
local current = redis.call('GET', KEYS[1])
if (not current and ARGV[1] == '') or current == ARGV[1] then
  redis.call('PSETEX', KEYS[1], ARGV[3], ARGV[2])
  if not current then
    redis.call('DEL', KEYS[1] .. ':request-count')
    if ARGV[4] == '1' then
      redis.call('DEL', KEYS[1] .. ':rule-phase')
      redis.call('PSETEX', KEYS[1] .. ':initial-account', ARGV[3], ARGV[5])
      redis.call('PSETEX', KEYS[1] .. ':rule-round', ARGV[3], ARGV[6])
    end
  else
    redis.call('PEXPIRE', KEYS[1] .. ':request-count', ARGV[3])
    if ARGV[4] == '1' then
      for _, suffix in ipairs({':initial-account', ':rule-phase', ':rule-round'}) do
        redis.call('PEXPIRE', KEYS[1] .. suffix, ARGV[3])
      end
    end
  end
  return 1
end
return 0
"#;

const CURSOR_TTL_MILLIS: u64 = 24 * 60 * 60 * 1000;

// 先校验全部绑定及游标，再共同写入，Token 与会话首绑不能部分成功
const ADMIT_ROUND_ROBIN_SCRIPT: &str = r#"
if (redis.call('GET', KEYS[#KEYS]) or '0') ~= ARGV[1] then return 0 end
for i = 1, #KEYS - 1 do
  local p = 4 + 6 * (i - 1)
  if (redis.call('GET', KEYS[i]) or '') ~= ARGV[p] then return 0 end
end
for i = 1, #KEYS - 1 do
  local p = 4 + 6 * (i - 1)
  redis.call('PSETEX', KEYS[i], ARGV[p + 2], ARGV[p + 1])
  if ARGV[p] == '' then
    redis.call('DEL', KEYS[i] .. ':request-count')
    if ARGV[p + 3] == '1' then
      redis.call('DEL', KEYS[i] .. ':rule-phase')
      redis.call('PSETEX', KEYS[i] .. ':initial-account', ARGV[p + 2], ARGV[p + 4])
      redis.call('PSETEX', KEYS[i] .. ':rule-round', ARGV[p + 2], ARGV[p + 5])
    end
  else
    redis.call('PEXPIRE', KEYS[i] .. ':request-count', ARGV[p + 2])
    if ARGV[p + 3] == '1' then
      for _, suffix in ipairs({':initial-account', ':rule-phase', ':rule-round'}) do
        redis.call('PEXPIRE', KEYS[i] .. suffix, ARGV[p + 2])
      end
    end
  end
end
redis.call('PSETEX', KEYS[#KEYS], ARGV[3], ARGV[2])
return 1
"#;

// 请求标记、轮次状态、绑定和可选游标共同比较，失败时不续期
const ADMIT_TOKEN_REQUEST_SCRIPT: &str = r#"
for i = 1, 6 do
  if (redis.call('GET', KEYS[i]) or '') ~= ARGV[i] then return 0 end
end
local n = tonumber(ARGV[13])
local has_cursor = ARGV[14] == '1'
for i = 1, n do
  local p = 15 + 3 * (i - 1)
  if (redis.call('GET', KEYS[6 + i]) or '') ~= ARGV[p] then return 0 end
end
if has_cursor and (redis.call('GET', KEYS[7 + n]) or '0') ~= ARGV[15 + 3 * n] then return 0 end
if ARGV[7] ~= '' then
  redis.call('PSETEX', KEYS[1], ARGV[12], ARGV[7])
elseif ARGV[15] == '' then
  redis.call('DEL', KEYS[1])
elseif redis.call('EXISTS', KEYS[1]) == 1 then
  redis.call('PEXPIRE', KEYS[1], ARGV[12])
end
redis.call('PSETEX', KEYS[2], ARGV[12], ARGV[8])
if ARGV[9] ~= '' then redis.call('PSETEX', KEYS[3], ARGV[12], ARGV[9]) end
redis.call('PSETEX', KEYS[4], ARGV[12], ARGV[10])
redis.call('PSETEX', KEYS[5], ARGV[12], ARGV[11])
redis.call('PSETEX', KEYS[6], ARGV[12], ARGV[11])
for i = 1, n do
  local p = 15 + 3 * (i - 1)
  redis.call('PSETEX', KEYS[6 + i], ARGV[p + 2], ARGV[p + 1])
end
if has_cursor then
  redis.call('PSETEX', KEYS[7 + n], ARGV[17 + 3 * n], ARGV[16 + 3 * n])
end
return 1
"#;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BindingRecord {
    account_id: String,
    revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    directive: Option<gateway_core::provider_ports::SessionBindingDirective>,
    #[serde(default, skip_serializing_if = "is_false")]
    manual_target: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl BindingRecord {
    fn encode(binding: &ProviderSessionBinding) -> Result<String, ProviderStoreError> {
        serde_json::to_string(&Self {
            account_id: binding.account_id().as_str().to_owned(),
            revision: binding.revision().to_owned(),
            directive: binding.directive().cloned(),
            manual_target: binding.manual_target(),
        })
        .map_err(|_| provider_invalid("encode provider session binding"))
    }

    fn decode(raw: &str) -> Result<ProviderSessionBinding, ProviderStoreError> {
        let record: Self = serde_json::from_str(raw)
            .map_err(|_| provider_invalid("decode provider session binding"))?;
        let account = ProviderAccountId::new(record.account_id)
            .map_err(|_| provider_invalid("decode provider session binding account"))?;
        ProviderSessionBinding::new(account, record.revision)
            .map(|binding| binding.with_directive(record.directive))
            .map(|binding| binding.with_manual_target(record.manual_target))
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AliasRecord {
    session_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root_session_key: Option<String>,
    follow_only: bool,
}

#[derive(Clone)]
pub struct RedisProviderSessionAffinityRepository {
    connection: ConnectionManager,
    namespace: String,
}

impl RedisProviderSessionAffinityRepository {
    pub fn new(connection: ConnectionManager, key_namespace: &str) -> StoreResult<Self> {
        Ok(Self {
            connection,
            namespace: namespace(key_namespace)?,
        })
    }

    async fn compare_binding(
        &self,
        provider: &ProviderKind,
        key: &ProviderSessionAffinityKey,
        expected: Option<&ProviderSessionBinding>,
        account: &ProviderAccountId,
        ttl: Duration,
        token: bool,
    ) -> Result<Option<ProviderSessionBinding>, ProviderStoreError> {
        let expected_raw = expected
            .map(BindingRecord::encode)
            .transpose()?
            .unwrap_or_default();
        let binding = next_binding(expected, account, token)?;
        let applied = redis::Script::new(COMPARE_AND_BIND_SCRIPT)
            .key(self.key(provider, key)?)
            .arg(expected_raw)
            .arg(BindingRecord::encode(&binding)?)
            .arg(session_affinity_ttl_millis(ttl)?)
            .arg(if token { "1" } else { "0" })
            .arg(account.as_str())
            .arg(binding.revision())
            .invoke_async::<bool>(&mut self.connection.clone())
            .await
            .map_err(|source| {
                crate::provider_unavailable("admit provider session binding", source)
            })?;
        Ok(applied.then_some(binding))
    }

    fn token_request_keys(
        &self,
        provider: &ProviderKind,
        token: &ProviderSessionAffinityKey,
        request_id: &str,
    ) -> Result<(String, String), ProviderStoreError> {
        let binding = self.key(provider, token)?;
        let request = resource_fingerprint("provider token request", request_id)
            .map_err(|_| provider_invalid("encode token request key"))?;
        Ok((
            format!("{binding}:request-count"),
            format!("{binding}:request:{request}"),
        ))
    }

    fn cursor_key(
        &self,
        provider: &ProviderKind,
        client_key: &gateway_core::policy::ClientApiKeyId,
    ) -> Result<String, ProviderStoreError> {
        super::scheduling_cursor_key(&self.namespace, client_key, provider, "session-cursor")
            .map_err(|_| provider_invalid("encode provider round robin cursor key"))
    }

    fn key(
        &self,
        provider_kind: &ProviderKind,
        affinity_key: &ProviderSessionAffinityKey,
    ) -> Result<String, ProviderStoreError> {
        let scope = format!(
            "{}\0{}",
            provider_kind.as_str(),
            affinity_key.expose_to_store()
        );
        let fingerprint = resource_fingerprint("provider session affinity", &scope)
            .map_err(|_| provider_invalid("encode provider session affinity key"))?;
        Ok(format!(
            "{}:scheduler:session-binding:{{{fingerprint}}}",
            self.namespace
        ))
    }
}

impl ProviderSessionAffinityPort for RedisProviderSessionAffinityRepository {
    fn resources(&self) -> &dyn ProviderResourceStore {
        self
    }

    fn observe<'a>(
        &'a self,
        provider: &'a ProviderKind,
        key: &'a ProviderSessionAffinityKey,
        observation: gateway_core::provider_ports::ProviderSessionObservation,
        _ttl: Duration,
    ) -> futures::future::BoxFuture<'a, Result<(), ProviderStoreError>> {
        Box::pin(async move {
            if observation.caller.is_unidentified() {
                return Ok(());
            }
            let token_name = observation
                .token_name
                .as_deref()
                .filter(|_| {
                    matches!(
                        observation.caller,
                        gateway_core::policy::CallerIdentity::NewApi { .. }
                    )
                })
                .and_then(|name| gateway_core::policy::normalize_caller_token_name(name.as_bytes()))
                .unwrap_or_default()
                .to_owned();
            let record = serde_json::to_string(&IndexRecord {
                observation,
                first_observed_ms: 0,
                last_admission_ms: 0,
            })
            .map_err(|_| provider_invalid("encode affinity index"))?;
            let binding_key = self.key(provider, key)?;
            redis::Script::new(OBSERVE_SCRIPT)
                .key(&binding_key)
                .key(format!("{binding_key}:metadata"))
                .key(self.index_key())
                .key(format!("{}:initialized", self.index_key()))
                .key(format!("{}:expiry", self.index_key()))
                .key(format!("{binding_key}:token-name"))
                .key(self.active_index_key())
                .arg(format!("{}:{}", provider.as_str(), key.expose_to_store()))
                .arg(record)
                .arg(token_name)
                .arg(ACTIVE_SESSION_TTL.as_millis() as u64)
                .invoke_async::<i64>(&mut self.connection.clone())
                .await
                .map_err(|error| crate::provider_unavailable("observe affinity session", error))?;
            Ok(())
        })
    }

    fn load<'a>(
        &'a self,
        provider_kind: &'a ProviderKind,
        key: &'a ProviderSessionAffinityKey,
    ) -> futures::future::BoxFuture<'a, Result<Option<ProviderSessionBinding>, ProviderStoreError>>
    {
        Box::pin(async move {
            let raw = redis::cmd("GET")
                .arg(self.key(provider_kind, key)?)
                .query_async::<Option<String>>(&mut self.connection.clone())
                .await
                .map_err(|source| {
                    crate::provider_unavailable("load provider session binding", source)
                })?;
            raw.as_deref().map(BindingRecord::decode).transpose()
        })
    }

    fn compare_and_bind<'a>(
        &'a self,
        provider_kind: &'a ProviderKind,
        key: &'a ProviderSessionAffinityKey,
        expected: Option<&'a ProviderSessionBinding>,
        account_id: &'a ProviderAccountId,
        ttl: Duration,
    ) -> futures::future::BoxFuture<'a, Result<Option<ProviderSessionBinding>, ProviderStoreError>>
    {
        Box::pin(self.compare_binding(provider_kind, key, expected, account_id, ttl, false))
    }

    fn compare_and_bind_token<'a>(
        &'a self,
        provider_kind: &'a ProviderKind,
        key: &'a ProviderSessionAffinityKey,
        expected: Option<&'a ProviderSessionBinding>,
        account_id: &'a ProviderAccountId,
        ttl: Duration,
    ) -> futures::future::BoxFuture<'a, Result<Option<ProviderSessionBinding>, ProviderStoreError>>
    {
        Box::pin(self.compare_binding(provider_kind, key, expected, account_id, ttl, true))
    }

    fn round_robin_cursor<'a>(
        &'a self,
        provider: &'a ProviderKind,
        client_key: &'a ClientApiKeyId,
    ) -> futures::future::BoxFuture<'a, Result<u64, ProviderStoreError>> {
        Box::pin(async move {
            let key = self.cursor_key(provider, client_key)?;
            redis::cmd("GET")
                .arg(key)
                .query_async::<Option<u64>>(&mut self.connection.clone())
                .await
                .map(Option::unwrap_or_default)
                .map_err(|source| crate::provider_unavailable("read round robin cursor", source))
        })
    }

    fn admit_round_robin<'a>(
        &'a self,
        provider: &'a ProviderKind,
        admission: gateway_core::provider_ports::ProviderRoundRobinAdmission<'a>,
    ) -> futures::future::BoxFuture<'a, Result<bool, ProviderStoreError>> {
        Box::pin(async move {
            let script = redis::Script::new(ADMIT_ROUND_ROBIN_SCRIPT);
            let mut invocation = script.prepare_invoke();
            invocation
                .arg(admission.cursor)
                .arg(admission.cursor.wrapping_add(1))
                .arg(CURSOR_TTL_MILLIS);
            for claim in admission.claims {
                let token_claim = admission.token_key == Some(claim.key);
                let binding = next_binding(claim.expected, claim.account, token_claim)?;
                invocation
                    .key(self.key(provider, claim.key)?)
                    .arg(
                        claim
                            .expected
                            .map(BindingRecord::encode)
                            .transpose()?
                            .unwrap_or_default(),
                    )
                    .arg(BindingRecord::encode(&binding)?)
                    .arg(session_affinity_ttl_millis(claim.ttl)?)
                    .arg(if token_claim { "1" } else { "0" })
                    .arg(claim.account.as_str())
                    .arg(binding.revision());
            }
            invocation.key(self.cursor_key(provider, admission.client_key)?);
            invocation
                .invoke_async(&mut self.connection.clone())
                .await
                .map_err(|source| crate::provider_unavailable("admit round robin account", source))
        })
    }

    fn load_token_request_state<'a>(
        &'a self,
        provider: &'a ProviderKind,
        token_key: &'a ProviderSessionAffinityKey,
        request_id: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<ProviderTokenRequestState, ProviderStoreError>> {
        Box::pin(async move {
            let binding_key = self.key(provider, token_key)?;
            let (count_key, request_key) =
                self.token_request_keys(provider, token_key, request_id)?;
            let [count, switched, initial, phase, round, request_round] = redis::cmd("MGET")
                .arg(count_key)
                .arg(&request_key)
                .arg(format!("{binding_key}:initial-account"))
                .arg(format!("{binding_key}:rule-phase"))
                .arg(format!("{binding_key}:rule-round"))
                .arg(format!("{request_key}:round"))
                .query_async::<[Option<String>; 6]>(&mut self.connection.clone())
                .await
                .map_err(|error| crate::provider_unavailable("load token request state", error))?;
            let (count, latched) = match count {
                None => (None, false),
                Some(value) => {
                    let (number, flag) = value
                        .split_once(':')
                        .ok_or_else(|| provider_invalid("decode token request phase"))?;
                    let count = number
                        .parse::<u32>()
                        .map_err(|_| provider_invalid("decode token request count"))?;
                    let latched = match flag {
                        "0" => false,
                        "1" => true,
                        _ => return Err(provider_invalid("decode token request phase")),
                    };
                    (Some(count), latched)
                }
            };
            let switched = switched
                .map(|value| match value.as_str() {
                    "0" => Ok(false),
                    "1" => Ok(true),
                    _ => Err(provider_invalid("decode token request marker")),
                })
                .transpose()?;
            let (eligible, paused) = match phase.as_deref() {
                None => (None, false),
                Some("0") => (Some(false), false),
                Some("1") => (Some(true), false),
                Some("p") => (None, true),
                _ => return Err(provider_invalid("decode token rule phase")),
            };
            Ok(ProviderTokenRequestState {
                count,
                latched,
                switched,
                initial_account: initial
                    .map(ProviderAccountId::new)
                    .transpose()
                    .map_err(|_| provider_invalid("decode token initial account"))?,
                eligible,
                paused,
                round,
                request_round,
            })
        })
    }

    fn token_rule_active<'a>(
        &'a self,
        provider: &'a ProviderKind,
        key: &'a ProviderSessionAffinityKey,
        binding: &'a ProviderSessionBinding,
        round: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<bool, ProviderStoreError>> {
        Box::pin(async move {
            redis::Script::new(
                r#"
return (redis.call('GET', KEYS[1]) or '') == ARGV[1]
  and (redis.call('GET', KEYS[1] .. ':rule-round') or '') == ARGV[2]
  and (redis.call('GET', KEYS[1] .. ':rule-phase') or '') == '1'
"#,
            )
            .key(self.key(provider, key)?)
            .arg(BindingRecord::encode(binding)?)
            .arg(round)
            .invoke_async(&mut self.connection.clone())
            .await
            .map_err(|error| crate::provider_unavailable("validate token rule", error))
        })
    }

    fn admit_token_request<'a>(
        &'a self,
        provider: &'a ProviderKind,
        admission: ProviderTokenRequestAdmission<'a>,
    ) -> futures::future::BoxFuture<'a, Result<bool, ProviderStoreError>> {
        Box::pin(async move {
            let token_claim = admission
                .claims
                .first()
                .filter(|claim| claim.key == admission.token_key)
                .ok_or_else(|| provider_invalid("validate token claim"))?;
            if token_claim.expected.is_some()
                && (admission.expected.paused
                    || admission
                        .expected
                        .eligible
                        .is_some_and(|eligible| eligible != admission.eligible)
                    || admission
                        .expected
                        .round
                        .as_deref()
                        .is_some_and(|round| round != admission.round))
            {
                return Ok(false);
            }
            if !admission.eligible && admission.next_count.is_some() {
                return Err(provider_invalid("validate token request count"));
            }
            let binding_key = self.key(provider, admission.token_key)?;
            let (count_key, request_key) =
                self.token_request_keys(provider, admission.token_key, admission.request_id)?;
            let script = redis::Script::new(ADMIT_TOKEN_REQUEST_SCRIPT);
            let mut invocation = script.prepare_invoke();
            let phase = if admission.expected.paused {
                "p"
            } else {
                match admission.expected.eligible {
                    Some(true) => "1",
                    Some(false) => "0",
                    None => "",
                }
            };
            let initial = admission
                .expected
                .initial_account
                .as_ref()
                .map(ProviderAccountId::as_str)
                .unwrap_or("");
            let new_initial = if token_claim.expected.is_none() {
                token_claim.account.as_str()
            } else {
                initial
            };
            invocation
                .key(count_key)
                .key(&request_key)
                .key(format!("{binding_key}:initial-account"))
                .key(format!("{binding_key}:rule-phase"))
                .key(format!("{binding_key}:rule-round"))
                .key(format!("{request_key}:round"))
                .arg(
                    admission
                        .expected
                        .count
                        .map(|value| format!("{value}:{}", u8::from(admission.expected.latched)))
                        .unwrap_or_default(),
                )
                .arg(
                    admission
                        .expected
                        .switched
                        .map(|value| if value { "1" } else { "0" })
                        .unwrap_or(""),
                )
                .arg(initial)
                .arg(phase)
                .arg(admission.expected.round.as_deref().unwrap_or(""))
                .arg(admission.expected.request_round.as_deref().unwrap_or(""))
                .arg(
                    admission
                        .next_count
                        .map(|value| format!("{value}:{}", u8::from(admission.latched)))
                        .unwrap_or_default(),
                )
                .arg(if admission.switched { "1" } else { "0" })
                .arg(new_initial)
                .arg(if admission.eligible { "1" } else { "0" })
                .arg(admission.round)
                .arg(session_affinity_ttl_millis(admission.ttl)?)
                .arg(admission.claims.len())
                .arg(if admission.cursor.is_some() { "1" } else { "0" });
            for claim in admission.claims {
                let binding =
                    if admission.preserve_token_directive && claim.key == admission.token_key {
                        claim
                            .expected
                            .cloned()
                            .ok_or_else(|| provider_invalid("preserve token directive"))?
                    } else {
                        next_binding(
                            claim.expected,
                            claim.account,
                            claim.key == admission.token_key,
                        )?
                    };
                invocation
                    .key(self.key(provider, claim.key)?)
                    .arg(
                        claim
                            .expected
                            .map(BindingRecord::encode)
                            .transpose()?
                            .unwrap_or_default(),
                    )
                    .arg(BindingRecord::encode(&binding)?)
                    .arg(session_affinity_ttl_millis(claim.ttl)?);
            }
            if let Some((client_key, cursor)) = admission.cursor {
                invocation
                    .key(self.cursor_key(provider, client_key)?)
                    .arg(cursor)
                    .arg(cursor.wrapping_add(1))
                    .arg(CURSOR_TTL_MILLIS);
            }
            invocation
                .invoke_async(&mut self.connection.clone())
                .await
                .map_err(|error| crate::provider_unavailable("admit token request", error))
        })
    }

    fn load_alias<'a>(
        &'a self,
        provider: &'a ProviderKind,
        alias: &'a ProviderSessionAffinityKey,
    ) -> futures::future::BoxFuture<
        'a,
        Result<Option<gateway_core::provider_ports::ProviderSessionAlias>, ProviderStoreError>,
    > {
        Box::pin(async move {
            let value = redis::cmd("GET")
                .arg(format!("{}:alias", self.key(provider, alias)?))
                .query_async::<Option<String>>(&mut self.connection.clone())
                .await
                .map_err(|source| crate::provider_unavailable("load session alias", source))?;
            value
                .map(|raw| {
                    let record: AliasRecord = serde_json::from_str(&raw)
                        .map_err(|_| provider_invalid("decode session alias"))?;
                    Ok(gateway_core::provider_ports::ProviderSessionAlias {
                        session_key: ProviderSessionAffinityKey::try_new(record.session_key)?,
                        follow_only: record.follow_only,
                        root_session_key: record
                            .root_session_key
                            .map(ProviderSessionAffinityKey::try_new)
                            .transpose()?,
                    })
                })
                .transpose()
        })
    }

    fn bind_alias<'a>(
        &'a self,
        provider: &'a ProviderKind,
        alias: &'a ProviderSessionAffinityKey,
        session: &'a gateway_core::provider_ports::ProviderSessionAlias,
        ttl: Duration,
    ) -> futures::future::BoxFuture<'a, Result<bool, ProviderStoreError>> {
        Box::pin(async move {
            let record = serde_json::to_string(&AliasRecord {
                session_key: session.session_key.expose_to_store().to_owned(),
                follow_only: session.follow_only,
                root_session_key: session
                    .root_session_key
                    .as_ref()
                    .map(|key| key.expose_to_store().to_owned()),
            })
            .map_err(|_| provider_invalid("encode session alias"))?;
            redis::Script::new("local current = redis.call('GET', KEYS[1]); if not current or current == ARGV[1] then redis.call('PSETEX', KEYS[1], tonumber(ARGV[3]), ARGV[2]); return 1 end; return 0")
                .key(format!("{}:alias", self.key(provider, alias)?))
                // 缺失与同目标均可写入，冲突不能覆盖另一会话
                .arg(&record)
                .arg(&record)
                .arg(session_affinity_ttl_millis(ttl)?)
                .invoke_async::<bool>(&mut self.connection.clone()).await
                .map_err(|source| crate::provider_unavailable("bind session alias", source))
        })
    }
}

fn session_affinity_ttl_millis(ttl: Duration) -> Result<u64, ProviderStoreError> {
    if ttl.is_zero() || ttl > MAX_SESSION_AFFINITY_TTL {
        return Err(provider_invalid("validate provider session affinity TTL"));
    }
    u64::try_from(ttl.as_millis())
        .map_err(|_| provider_invalid("validate provider session affinity TTL"))
}

fn provider_invalid(operation: &'static str) -> ProviderStoreError {
    ProviderStoreError::new(ProviderStoreErrorKind::InvalidData, operation)
}

// 归属与短租约使用同一 Redis 哈希标签，以便在同一脚本内原子更新
// 比较完整版本快照，避免旧请求改写重建后的归属
const UPDATE_RESOURCE: &str = r#"
local op, expected, value, ttl, lease = unpack(ARGV)
local current = redis.call('GET', KEYS[1])
if op == 'create' then
    if current then return 0 end
    redis.call('PSETEX', KEYS[1], ttl, value)
    redis.call('DEL', KEYS[2])
    return 1
end
if not current or current ~= expected then return 0 end
if op == 'remove' then
    redis.call('DEL', KEYS[1], KEYS[2])
    return 1
elseif op == 'replace' then
    redis.call('SET', KEYS[1], value, 'KEEPTTL')
    return 1
elseif op == 'replace_with_ttl' then
    redis.call('PSETEX', KEYS[1], ttl, value)
    return 1
elseif op == 'claim' then
    if not redis.call('SET', KEYS[2], value, 'NX', 'PX', lease) then return 0 end
elseif op == 'renew' or op == 'release' then
    if redis.call('GET', KEYS[2]) ~= value then return 0 end
    if op == 'renew' then redis.call('PEXPIRE', KEYS[2], lease)
    else redis.call('DEL', KEYS[2]) end
end
return redis.call('PEXPIRE', KEYS[1], ttl)
"#;

impl ProviderResourceStore for RedisProviderSessionAffinityRepository {
    fn load_resource<'a>(
        &'a self,
        provider: &'a ProviderKind,
        key: &'a ProviderSessionAffinityKey,
    ) -> futures::future::BoxFuture<'a, Result<Option<Vec<u8>>, ProviderStoreError>> {
        Box::pin(async move {
            redis::cmd("GET")
                .arg(format!("{}:resource", self.key(provider, key)?))
                .query_async(&mut self.connection.clone())
                .await
                .map_err(|e| crate::provider_unavailable("load provider resource", e))
        })
    }

    fn update_resource<'a>(
        &'a self,
        provider: &'a ProviderKind,
        key: &'a ProviderSessionAffinityKey,
        update: ResourceUpdate<'a>,
    ) -> futures::future::BoxFuture<'a, Result<bool, ProviderStoreError>> {
        Box::pin(async move {
            let key = format!("{}:resource", self.key(provider, key)?);
            let empty: &[u8] = &[];
            let (op, expected, value, ttl, lease) = match update {
                ResourceUpdate::Create { value, ttl } => ("create", empty, value, Some(ttl), None),
                ResourceUpdate::Touch { expected, ttl } => {
                    ("touch", expected, empty, Some(ttl), None)
                }
                ResourceUpdate::Replace { expected, value } => {
                    ("replace", expected, value, None, None)
                }
                ResourceUpdate::ReplaceWithTtl {
                    expected,
                    value,
                    ttl,
                } => ("replace_with_ttl", expected, value, Some(ttl), None),
                ResourceUpdate::Remove { expected } => ("remove", expected, empty, None, None),
                ResourceUpdate::Claim {
                    expected,
                    token,
                    lease,
                    ttl,
                } => ("claim", expected, token.as_bytes(), Some(ttl), Some(lease)),
                ResourceUpdate::Renew {
                    expected,
                    token,
                    lease,
                    ttl,
                } => ("renew", expected, token.as_bytes(), Some(ttl), Some(lease)),
                ResourceUpdate::Release {
                    expected,
                    token,
                    ttl,
                } => ("release", expected, token.as_bytes(), Some(ttl), None),
            };
            redis::Script::new(UPDATE_RESOURCE)
                .key(&key)
                .key(format!("{key}:lease"))
                .arg(op)
                .arg(expected)
                .arg(value)
                .arg(
                    ttl.map(session_affinity_ttl_millis)
                        .transpose()?
                        .unwrap_or_default(),
                )
                .arg(
                    lease
                        .map(session_affinity_ttl_millis)
                        .transpose()?
                        .unwrap_or_default(),
                )
                .invoke_async(&mut self.connection.clone())
                .await
                .map_err(|e| crate::provider_unavailable("update provider resource", e))
        })
    }
}

// 索引和观测字段不保存账号绑定，列表读取时始终复核 Redis 的版本事实
const OBSERVE_SCRIPT: &str = r#"
local binding = redis.call('GET', KEYS[1])
if not binding then return 0 end
local ttl = redis.call('PTTL', KEYS[1])
if ttl <= 0 then return 0 end
if redis.call('EXISTS', KEYS[4]) == 1 and not redis.call('ZSCORE', KEYS[3], '') then
  return redis.error_reply('affinity index incomplete')
end
local time = redis.call('TIME')
local now = tonumber(time[1])*1000+math.floor(tonumber(time[2])/1000)
local record = cjson.decode(ARGV[2])
local old = redis.call('GET', KEYS[2])
record.firstObservedMs = old and cjson.decode(old).firstObservedMs or now
record.lastAdmissionMs = now
redis.call('PSETEX', KEYS[2], ttl, cjson.encode(record))
-- 名称不参与准入，独立命令失败不能影响已完成的观测
if ARGV[3] ~= '' then
  redis.pcall('PSETEX', KEYS[6], ttl, ARGV[3])
else
  redis.pcall('PEXPIRE', KEYS[6], ttl)
end
redis.call('ZADD', KEYS[3], 0, '', 0, ARGV[1])
redis.call('SET', KEYS[4], '1')
redis.call('ZADD', KEYS[5], now+ttl, ARGV[1])
local expired=redis.call('ZRANGEBYSCORE', KEYS[5], '-inf', now, 'LIMIT', 0, 64)
for _, member in ipairs(expired) do
  redis.call('ZREM', KEYS[3], member)
  redis.call('ZREM', KEYS[5], member)
end
if record.observation.bindingScope == 'session' then
  redis.call('ZADD', KEYS[7], now + tonumber(ARGV[4]), ARGV[1])
  local active_expired=redis.call('ZRANGEBYSCORE', KEYS[7], '-inf', now, 'LIMIT', 0, 64)
  for _, member in ipairs(active_expired) do
    redis.call('ZREM', KEYS[7], member)
  end
end
return 1
"#;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IndexRecord {
    observation: gateway_core::provider_ports::ProviderSessionObservation,
    first_observed_ms: i64,
    last_admission_ms: i64,
}

impl RedisProviderSessionAffinityRepository {
    fn index_key(&self) -> String {
        format!("{}:scheduler:affinity-index", self.namespace)
    }

    fn active_index_key(&self) -> String {
        format!("{}:scheduler:affinity-active", self.namespace)
    }
}

fn admin_unavailable(error: impl std::fmt::Display) -> gateway_admin::model::AdminError {
    tracing::warn!(%error, "Affinity management state unavailable");
    gateway_admin::model::AdminError::new(
        gateway_admin::model::AdminErrorKind::Unavailable,
        "亲和索引或存储不可用，请稍后刷新",
    )
}

#[async_trait::async_trait]
impl gateway_admin::ports::affinity::AffinityBindingStore
    for RedisProviderSessionAffinityRepository
{
    async fn reset_token_round(
        &self,
        token: &gateway_admin::model::affinity::AffinitySession,
    ) -> Result<(), gateway_admin::model::AdminError> {
        use gateway_admin::model::AdminError;
        let provider = ProviderKind::new(&token.provider).map_err(admin_unavailable)?;
        let key = ProviderSessionAffinityKey::newapi_token_primary(token.caller())
            .filter(|key| key.expose_to_store() == token.reference)
            .ok_or_else(|| AdminError::invalid("无效的 Token 记录"))?;
        let binding = self.key(&provider, &key).map_err(admin_unavailable)?;
        // 删除轮次后旧请求标记不能匹配新轮次，按原 TTL 回收，不扫描会话或请求
        let cleared: bool = redis::Script::new(r#"
local current = redis.call('GET', KEYS[1])
if not current then return 1 end
if cjson.decode(current).revision ~= ARGV[1] then return 0 end
for _, suffix in ipairs({'', ':metadata', ':token-name', ':request-count', ':initial-account', ':rule-phase', ':rule-round'}) do
  redis.call('DEL', KEYS[1] .. suffix)
end
redis.call('ZREM', KEYS[2], ARGV[2])
redis.call('ZREM', KEYS[3], ARGV[2])
return 1
"#)
            .key(binding)
            .key(self.index_key())
            .key(format!("{}:expiry", self.index_key()))
            .arg(&token.revision)
            .arg(format!("{}:{}", token.provider, token.reference))
            .invoke_async(&mut self.connection.clone()).await.map_err(admin_unavailable)?;
        if !cleared {
            return Err(AdminError::conflict("Token 绑定已变化，请刷新后重试"));
        }
        Ok(())
    }

    async fn list(
        &self,
        query: &gateway_admin::model::affinity::AffinityQuery,
    ) -> Result<gateway_admin::model::affinity::AffinityPage, gateway_admin::model::AdminError>
    {
        let ids: Vec<String> = redis::Script::new(r#"
if redis.call('EXISTS', KEYS[2]) == 1 and not redis.call('ZSCORE', KEYS[1], '') then return redis.error_reply('affinity index incomplete') end
return redis.call('ZRANGEBYLEX', KEYS[1], ARGV[1], '+', 'LIMIT', 0, 201)
"#).key(self.index_key()).key(format!("{}:initialized", self.index_key())).arg(format!("({}", query.cursor.as_deref().unwrap_or_default())).invoke_async(&mut self.connection.clone()).await.map_err(admin_unavailable)?;
        let next_cursor = (ids.len() > 200).then(|| ids[199].clone());
        let mut items = Vec::new();
        for id in ids.iter().take(200) {
            let (provider, reference) = id
                .split_once(':')
                .ok_or_else(|| admin_unavailable("invalid affinity index member"))?;
            match self.session(provider, reference).await? {
                Some(session) if query.matches(&session) => items.push(session),
                Some(_) => {}
                None => {
                    redis::cmd("ZREM")
                        .arg(self.index_key())
                        .arg(id)
                        .query_async::<i64>(&mut self.connection.clone())
                        .await
                        .map_err(admin_unavailable)?;
                }
            }
        }
        Ok(gateway_admin::model::affinity::AffinityPage {
            items,
            next_cursor,
            coverage: "observedOnly",
        })
    }

    async fn session(
        &self,
        provider: &str,
        reference: &str,
    ) -> Result<
        Option<gateway_admin::model::affinity::AffinitySession>,
        gateway_admin::model::AdminError,
    > {
        let provider = ProviderKind::new(provider).map_err(admin_unavailable)?;
        let key = ProviderSessionAffinityKey::try_new(reference).map_err(admin_unavailable)?;
        let binding_key = self.key(&provider, &key).map_err(admin_unavailable)?;
        let values: Vec<Vec<u8>> = redis::Script::new(r#"
local binding=redis.call('GET', KEYS[1])
if not binding then return {} end
local metadata=redis.call('GET', KEYS[2])
if not metadata then return redis.error_reply('affinity metadata missing') end
local ttl=redis.call('PTTL', KEYS[1])
local time=redis.call('TIME')
local name=redis.pcall('GET', KEYS[3])
if type(name) ~= 'string' then name='' end
local active=redis.call('ZSCORE', KEYS[4], ARGV[1])
return {binding, metadata, tostring(ttl), tostring(tonumber(time[1])*1000+math.floor(tonumber(time[2])/1000)), name, tostring(active or '')}
"#).key(&binding_key).key(format!("{binding_key}:metadata")).key(format!("{binding_key}:token-name")).key(self.active_index_key()).arg(format!("{}:{}", provider.as_str(), reference)).invoke_async(&mut self.connection.clone()).await.map_err(admin_unavailable)?;
        if values.is_empty() {
            return Ok(None);
        }
        if values.len() != 6 {
            return Err(admin_unavailable("incomplete affinity snapshot"));
        }
        let binding =
            BindingRecord::decode(std::str::from_utf8(&values[0]).map_err(admin_unavailable)?)
                .map_err(admin_unavailable)?;
        let mut record: IndexRecord =
            serde_json::from_slice(&values[1]).map_err(admin_unavailable)?;
        if matches!(
            record.observation.caller,
            gateway_core::policy::CallerIdentity::NewApi { .. }
        ) {
            record.observation.token_name =
                gateway_core::policy::normalize_caller_token_name(&values[4]).map(str::to_owned);
        }
        let ttl = std::str::from_utf8(&values[2])
            .map_err(admin_unavailable)?
            .parse::<i64>()
            .map_err(admin_unavailable)?;
        let now = std::str::from_utf8(&values[3])
            .map_err(admin_unavailable)?
            .parse::<i64>()
            .map_err(admin_unavailable)?;
        let active_until = std::str::from_utf8(&values[5])
            .map_err(admin_unavailable)?
            .parse::<i64>()
            .ok();
        if ttl <= 0 {
            return Ok(None);
        }
        let active = record.observation.binding_scope
            == gateway_core::provider_ports::ProviderAffinityScope::Session
            && active_until.is_some_and(|value| value > now);
        let datetime = |value| {
            chrono::DateTime::from_timestamp_millis(value)
                .ok_or_else(|| admin_unavailable("invalid affinity timestamp"))
        };
        Ok(Some(gateway_admin::model::affinity::AffinitySession {
            reference: reference.to_owned(),
            provider: provider.as_str().to_owned(),
            observation: record.observation,
            account_id: binding.account_id().as_str().to_owned(),
            revision: binding.revision().to_owned(),
            directive: binding.directive().cloned(),
            first_observed_at: datetime(record.first_observed_ms)?,
            last_admission_at: datetime(record.last_admission_ms)?,
            expires_at: datetime(now.saturating_add(ttl))?,
            active,
            manual_target: binding.manual_target(),
        }))
    }

    async fn receipt(
        &self,
        plan: &gateway_admin::model::affinity::AffinityPlan,
        item: &gateway_admin::model::affinity::AffinityPlanItem,
    ) -> Result<
        Option<gateway_admin::model::affinity::AffinityItemResult>,
        gateway_admin::model::AdminError,
    > {
        let raw: Option<String> = redis::cmd("GET")
            .arg(self.operation_key(plan, item))
            .query_async(&mut self.connection.clone())
            .await
            .map_err(admin_unavailable)?;
        raw.map(|raw| serde_json::from_str(&raw).map_err(admin_unavailable))
            .transpose()
    }

    async fn apply(
        &self,
        plan: &gateway_admin::model::affinity::AffinityPlan,
        item: &gateway_admin::model::affinity::AffinityPlanItem,
        rejection: Option<&str>,
    ) -> Result<gateway_admin::model::affinity::AffinityItemResult, gateway_admin::model::AdminError>
    {
        use gateway_admin::model::affinity::AffinityItemResult;
        let session = &item.session;
        let provider = ProviderKind::new(&session.provider).map_err(admin_unavailable)?;
        let key =
            ProviderSessionAffinityKey::try_new(&session.reference).map_err(admin_unavailable)?;
        let account = ProviderAccountId::new(&session.account_id).map_err(admin_unavailable)?;
        let expected = ProviderSessionBinding::new(account.clone(), session.revision.clone())
            .map_err(admin_unavailable)?
            .with_directive(session.directive.clone())
            .with_manual_target(session.manual_target);
        let token_key = ProviderSessionAffinityKey::newapi_token_primary(session.caller());
        let newapi_token = token_key.is_some()
            && session.observation.binding_scope
                == gateway_core::provider_ports::ProviderAffinityScope::Token;
        // New API Token 指定和取消直接更新管理记录；旧 reassign 仍是一次性指令
        let (replacement_account, replacement_directive, manual_target) = if newapi_token {
            match &plan.directive {
                gateway_core::provider_ports::SessionBindingDirective::Target { account_id } => (
                    ProviderAccountId::new(account_id.clone()).map_err(admin_unavailable)?,
                    None,
                    true,
                ),
                gateway_core::provider_ports::SessionBindingDirective::Clear => {
                    (account, None, false)
                }
                // 旧 Token reassign 保留一次性指令语义
                gateway_core::provider_ports::SessionBindingDirective::Reassign => {
                    (account, Some(plan.directive.clone()), false)
                }
            }
        } else {
            (account, Some(plan.directive.clone()), false)
        };
        let replacement =
            ProviderSessionBinding::new(replacement_account, item.next_revision.clone())
                .map_err(admin_unavailable)?
                .with_directive(replacement_directive)
                .with_manual_target(manual_target);
        let guarded_token = token_key.as_ref().filter(|_| !newapi_token);
        let token_binding_key = self
            .key(&provider, guarded_token.unwrap_or(&key))
            .map_err(admin_unavailable)?;
        let result = |status: &str, message: &str| {
            serde_json::to_string(&AffinityItemResult {
                provider: session.provider.clone(),
                reference: session.reference.clone(),
                status: status.to_owned(),
                message: message.to_owned(),
                audit_recorded: false,
            })
            .map_err(admin_unavailable)
        };
        let raw: String = redis::Script::new(r#"
local previous=redis.call('GET', KEYS[2])
if previous then return previous end
local time=redis.call('TIME')
local now=tonumber(time[1])*1000+math.floor(tonumber(time[2])/1000)
if now >= tonumber(ARGV[6]) then redis.call('SET', KEYS[2], ARGV[7], 'EX', 2592000); return ARGV[7] end
if ARGV[10] == '1' then
  local token=redis.call('GET', KEYS[3])
  if token and cjson.decode(token).manualTarget == true then
    redis.call('SET', KEYS[2], ARGV[11], 'EX', 2592000)
    return ARGV[11]
  end
end
local current=redis.call('GET', KEYS[1])
local result=ARGV[4]
local ttl=redis.call('PTTL', KEYS[1])
if ARGV[5] ~= '' then
  result=ARGV[5]
elseif ttl > 0 and current == ARGV[1] then
  redis.call('PSETEX', KEYS[1], ttl, ARGV[2])
  if ARGV[8] == '1' then
    redis.call('PSETEX', KEYS[1] .. ':rule-phase', ttl, 'p')
    if redis.call('EXISTS', KEYS[1] .. ':rule-round') == 0 then
      redis.call('PSETEX', KEYS[1] .. ':rule-round', ttl, ARGV[9])
    end
  end
  result=ARGV[3]
end
redis.call('SET', KEYS[2], result, 'EX', 2592000)
return result
"#).key(self.key(&provider, &key).map_err(admin_unavailable)?).key(self.operation_key(plan, item)).key(token_binding_key)
            .arg(BindingRecord::encode(&expected).map_err(admin_unavailable)?).arg(BindingRecord::encode(&replacement).map_err(admin_unavailable)?)
            .arg(result("applied", "已更新，将在下一次安全选号时生效；原生续接不迁移账号")?)
            .arg(result("conflict", "绑定已变化或过期，请重新预览")?)
            .arg(rejection.map(|reason| result("rejected", reason)).transpose()?.unwrap_or_default())
            .arg(plan.expires_at.timestamp_millis()).arg(result("rejected", "预览已过期，未执行此项")?)
            .arg(if newapi_token && provider.as_str() == "openai" { "1" } else { "0" })
            .arg(expected.revision())
            .arg(if guarded_token.is_some() { "1" } else { "0" })
            .arg(result("rejected", "该 Token 已手动指定目标账号，请先取消指定后再调整会话")?)
            .invoke_async(&mut self.connection.clone()).await.map_err(admin_unavailable)?;
        serde_json::from_str(&raw).map_err(admin_unavailable)
    }
}

impl RedisProviderSessionAffinityRepository {
    fn operation_key(
        &self,
        plan: &gateway_admin::model::affinity::AffinityPlan,
        item: &gateway_admin::model::affinity::AffinityPlanItem,
    ) -> String {
        format!(
            "{}:affinity-operation:{}:{}",
            self.namespace,
            plan.operation_id,
            item.key()
        )
    }
}

/// 同账号无指令时只续期并保留手动指定；首次认领、换号和消费指令共同生成新版本
fn next_binding(
    expected: Option<&ProviderSessionBinding>,
    account: &ProviderAccountId,
    token: bool,
) -> Result<ProviderSessionBinding, ProviderStoreError> {
    // 旧 Token 待执行的目标指令只有在目标匹配并消耗时才升级为手动指定
    let legacy_target = token
        && matches!(
            expected.and_then(ProviderSessionBinding::directive),
            Some(gateway_core::provider_ports::SessionBindingDirective::Target { account_id })
                if account_id == account.as_str()
        );
    match expected
        .filter(|binding| binding.account_id() == account && binding.directive().is_none())
    {
        Some(binding) => Ok(if token {
            binding.clone()
        } else {
            // 手动标志只属于 Token 管理记录，会话续期不能继承
            binding.clone().with_manual_target(false)
        }),
        None => Ok(ProviderSessionBinding::new(
            account.clone(),
            uuid::Uuid::new_v4().simple().to_string(),
        )?
        .with_manual_target(legacy_target)),
    }
}
