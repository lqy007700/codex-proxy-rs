//! Codex 明文 credential JSON 的 schema 校验与日志脱敏边界

use super::api_key::ApiKeyAuthentication;
use crate::transport::{CodexBackendClient, CodexClientResult};
use gateway_core::account::{PlaintextCredential, ProviderAccount};
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use thiserror::Error;

use super::types::{
    CodexAccountProfile, CodexCookie, CodexCredentialData, CodexCredentialPrincipal,
    CodexOAuthCredentialData, CodexOAuthSecret, RuntimeCodexCookie,
};

const CODEX_CREDENTIAL_SCHEMA_VERSION: u32 = 1;
const MAX_CREDENTIAL_BYTES: usize = 256 * 1024;
const MAX_COOKIES: usize = 128;

/// 已解析且只在 Provider 内可见的认证材料
pub struct CodexRuntimeCredential {
    pub transport: super::ResponsesTransport,
    pub(crate) oauth_identity_changed: bool,
    pub authentication: CodexRuntimeAuthentication,
    pub principal: Option<CodexCredentialPrincipal>,
    pub installation_id: String,
    pub cookies: Vec<RuntimeCodexCookie>,
    pub oauth_client_id: Option<String>,
    pub oauth_scope: Option<String>,
}

impl std::fmt::Debug for CodexRuntimeCredential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CodexRuntimeCredential")
            .field("authentication", &self.authentication)
            .field("principal", &self.principal)
            .field("installation_id", &"<pseudonymous>")
            .field("cookies", &self.cookies)
            .field("oauth_client_id", &self.oauth_client_id)
            .field("oauth_scope", &self.oauth_scope)
            .finish()
    }
}

pub enum CodexRuntimeAuthentication {
    OAuth(CodexOAuthSecret),
    ApiKey(ApiKeyAuthentication),
}

impl CodexRuntimeAuthentication {
    pub(crate) const fn api_protocol(&self) -> super::ApiKeyProtocol {
        match self {
            Self::ApiKey(auth) => auth.configuration.protocol,
            Self::OAuth(_) => super::ApiKeyProtocol::Responses,
        }
    }

    /// 传输只消费公开连接设置，不读取凭据枚举或秘密
    pub(crate) fn responses_api_base_url(&self) -> Option<&str> {
        match self {
            Self::ApiKey(auth) => Some(&auth.configuration.base_url),
            Self::OAuth(_) => None,
        }
    }

    /// 账号请求和模型请求共用所选凭据的路由声明
    pub(super) fn fedramp_routing(&self) -> bool {
        match self {
            Self::OAuth(secret) => secret.fedramp_routing(),
            Self::ApiKey(auth) => {
                let key = auth.secret.expose_secret();
                auth.configuration.protocol == super::ApiKeyProtocol::Responses
                    && (key.starts_with("sk-proj-fedramp-")
                        || key.starts_with("sk-svcacct-fedramp-"))
            }
        }
    }

    /// 出口、API 地址与路由声明必须来自同一个被选账号
    pub(crate) fn model_client_for_account(
        &self,
        client: &CodexBackendClient,
        account: &ProviderAccount,
    ) -> CodexClientResult<CodexBackendClient> {
        let client = client
            .for_account(account)?
            .with_fedramp_routing(self.fedramp_routing());
        Ok(match self {
            Self::ApiKey(auth) => client.with_responses_api_base_url(&auth.configuration.base_url),
            Self::OAuth(_) => client,
        })
    }

    pub fn authorization_header(&self) -> Result<SecretString, CodexCredentialDataError> {
        match self {
            Self::ApiKey(auth) => Ok(SecretString::from(format!(
                "Bearer {}",
                auth.secret.expose_secret()
            ))),
            Self::OAuth(secret) => Ok(SecretString::from(format!(
                "Bearer {}",
                secret.access_token.expose_secret()
            ))),
        }
    }

    #[must_use]
    pub const fn oauth(&self) -> Option<&CodexOAuthSecret> {
        match self {
            Self::OAuth(secret) => Some(secret),
            Self::ApiKey(_) => None,
        }
    }
}

impl std::fmt::Debug for CodexRuntimeAuthentication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OAuth(secret) => secret.fmt(formatter),
            Self::ApiKey(auth) => auth.fmt(formatter),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CodexCredentialDataError {
    #[error("Codex credential JSON is invalid")]
    Invalid,
    #[error("Codex credential JSON exceeds its size limit")]
    TooLarge,
}

/// 不加密、不解密；只验证 Codex-owned JSON 并做运行时 secret 包装
#[derive(Debug, Default, Clone, Copy)]
pub struct CodexCredentialCodec;

impl CodexCredentialCodec {
    pub fn encode_new(
        secret: &CodexOAuthSecret,
        account: &CodexAccountProfile,
        cookies: Vec<CodexCookie>,
    ) -> Result<PlaintextCredential, CodexCredentialDataError> {
        Self::encode_oauth(
            secret,
            Some(CodexCredentialPrincipal {
                oauth_subject: account.oauth_subject.clone(),
                poid: account.poid.clone(),
            }),
            uuid::Uuid::new_v4().to_string(),
            cookies,
        )
    }

    /// 为尚未解析资料的 OAuth 账号编码凭据
    pub(crate) fn encode_unresolved(
        secret: &CodexOAuthSecret,
        installation_id: String,
        cookies: Vec<CodexCookie>,
    ) -> Result<PlaintextCredential, CodexCredentialDataError> {
        Self::encode_oauth(secret, None, installation_id, cookies)
    }

    fn encode_oauth(
        secret: &CodexOAuthSecret,
        principal: Option<CodexCredentialPrincipal>,
        installation_id: String,
        cookies: Vec<CodexCookie>,
    ) -> Result<PlaintextCredential, CodexCredentialDataError> {
        Self::encode_complete(CodexCredentialData::OAuth(CodexOAuthCredentialData {
            schema_version: CODEX_CREDENTIAL_SCHEMA_VERSION,
            oauth_identity_changed: false,
            transport: super::ResponsesTransport::oauth_default(),
            principal,
            installation_id,
            access_token: secret.access_token.expose_secret().to_owned(),
            pat_fedramp: secret.pat_fedramp,
            refresh_token: secret
                .refresh_token
                .as_ref()
                .map(|value| value.expose_secret().to_owned()),
            id_token: secret
                .id_token
                .as_ref()
                .map(|value| value.expose_secret().to_owned()),
            oauth_client_id: None,
            oauth_scope: None,
            cookies,
        }))
    }

    pub fn encode_complete(
        data: CodexCredentialData,
    ) -> Result<PlaintextCredential, CodexCredentialDataError> {
        validate(&data)?;
        let value = serde_json::to_value(data).map_err(|_| CodexCredentialDataError::Invalid)?;
        let object = value
            .as_object()
            .cloned()
            .ok_or(CodexCredentialDataError::Invalid)?;
        if serde_json::to_vec(&object)
            .map_err(|_| CodexCredentialDataError::Invalid)?
            .len()
            > MAX_CREDENTIAL_BYTES
        {
            return Err(CodexCredentialDataError::TooLarge);
        }
        Ok(PlaintextCredential::new(object))
    }

    pub fn decode(
        credential: &PlaintextCredential,
    ) -> Result<CodexRuntimeCredential, CodexCredentialDataError> {
        let value = Value::Object(credential.expose_to_provider().clone());
        if serde_json::to_vec(&value)
            .map_err(|_| CodexCredentialDataError::Invalid)?
            .len()
            > MAX_CREDENTIAL_BYTES
        {
            return Err(CodexCredentialDataError::TooLarge);
        }
        let data = serde_json::from_value::<CodexCredentialData>(value)
            .map_err(|_| CodexCredentialDataError::Invalid)?;
        validate(&data)?;
        let oauth_identity_changed = data
            .oauth()
            .is_some_and(|oauth| oauth.oauth_identity_changed);
        let transport = match &data {
            CodexCredentialData::OAuth(data) => data.transport,
            CodexCredentialData::ApiKey(data) => data.transport,
        };
        let (authentication, principal, installation_id, cookies, oauth_client_id, oauth_scope) =
            match data {
                CodexCredentialData::ApiKey(data) => (
                    CodexRuntimeAuthentication::ApiKey(ApiKeyAuthentication {
                        configuration: data.configuration(),
                        secret: SecretString::from(data.api_key),
                    }),
                    None,
                    data.installation_id,
                    Vec::new(),
                    None,
                    None,
                ),
                CodexCredentialData::OAuth(data) => (
                    CodexRuntimeAuthentication::OAuth(CodexOAuthSecret {
                        access_token: SecretString::from(data.access_token),
                        pat_fedramp: data.pat_fedramp,
                        refresh_token: data.refresh_token.map(SecretString::from),
                        id_token: data.id_token.map(SecretString::from),
                    }),
                    data.principal,
                    data.installation_id,
                    data.cookies,
                    data.oauth_client_id,
                    data.oauth_scope,
                ),
            };
        Ok(CodexRuntimeCredential {
            transport,
            oauth_identity_changed,
            authentication,
            principal,
            installation_id,
            cookies: cookies
                .into_iter()
                .map(|cookie| RuntimeCodexCookie {
                    name: cookie.name,
                    value: SecretString::from(cookie.value),
                    domain: cookie.domain,
                    path: cookie.path,
                    host_only: cookie.host_only,
                    secure: cookie.secure,
                    expires_at: cookie.expires_at,
                })
                .collect(),
            oauth_client_id,
            oauth_scope,
        })
    }

    pub fn decode_complete(
        credential: &PlaintextCredential,
    ) -> Result<CodexCredentialData, CodexCredentialDataError> {
        let value = Value::Object(credential.expose_to_provider().clone());
        let data = serde_json::from_value::<CodexCredentialData>(value)
            .map_err(|_| CodexCredentialDataError::Invalid)?;
        validate(&data)?;
        Ok(data)
    }

    pub fn preserve_installation_id(
        incoming: &PlaintextCredential,
        existing: &PlaintextCredential,
    ) -> Result<PlaintextCredential, CodexCredentialDataError> {
        let mut incoming = Self::decode_complete(incoming)?;
        let existing = Self::decode_complete(existing)?;
        match (&mut incoming, existing) {
            (CodexCredentialData::OAuth(incoming), CodexCredentialData::OAuth(existing)) => {
                incoming.installation_id = existing.installation_id;
                incoming.transport = existing.transport;
                incoming.oauth_identity_changed |= existing.oauth_identity_changed;
            }
            (CodexCredentialData::ApiKey(incoming), CodexCredentialData::ApiKey(existing)) => {
                incoming.installation_id = existing.installation_id;
            }
            _ => return Err(CodexCredentialDataError::Invalid),
        }
        Self::encode_complete(incoming)
    }
}

fn validate(data: &CodexCredentialData) -> Result<(), CodexCredentialDataError> {
    if let CodexCredentialData::ApiKey(data) = data {
        return if data.validate() && valid_installation_id(&data.installation_id) {
            Ok(())
        } else {
            Err(CodexCredentialDataError::Invalid)
        };
    }
    let (installation_id, cookies) = match data {
        CodexCredentialData::ApiKey(_) => return Err(CodexCredentialDataError::Invalid),
        CodexCredentialData::OAuth(data) => {
            if data.schema_version != CODEX_CREDENTIAL_SCHEMA_VERSION
                || (data.pat_fedramp && !data.access_token.starts_with("at-"))
            {
                return Err(CodexCredentialDataError::Invalid);
            }
            (&data.installation_id, &data.cookies)
        }
    };
    if !valid_installation_id(installation_id)
        || cookies.len() > MAX_COOKIES
        || cookies.iter().any(|cookie| {
            cookie.name.is_empty()
                || cookie.name.len() > 256
                || cookie.value.is_empty()
                || cookie.value.len() > 16 * 1024
                || cookie.name.chars().any(char::is_control)
                || cookie.value.chars().any(char::is_control)
                || cookie.domain.chars().any(char::is_control)
                || cookie.path.chars().any(char::is_control)
        })
    {
        return Err(CodexCredentialDataError::Invalid);
    }
    Ok(())
}

fn valid_installation_id(value: &str) -> bool {
    uuid::Uuid::parse_str(value)
        .ok()
        .is_some_and(|uuid| uuid.get_version_num() == 4)
}
