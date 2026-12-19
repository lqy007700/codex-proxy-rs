//! New API Token 持久配置与有效请求级规则

use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use crate::account::ProviderAccountId;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewApiTokenIdentity {
    pub source_id: String,
    pub user_id: String,
    pub token_id: String,
}

impl NewApiTokenIdentity {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        uuid::Uuid::parse_str(&self.source_id).is_ok()
            && super::caller::valid_id(&self.user_id)
            && super::caller::valid_id(&self.token_id)
    }

    #[must_use]
    pub fn from_caller(caller: &super::CallerIdentity) -> Option<Self> {
        match caller {
            super::CallerIdentity::NewApi {
                source_id,
                user_id,
                token_id,
            } => Some(Self {
                source_id: source_id.clone(),
                user_id: user_id.clone(),
                token_id: token_id.clone(),
            }),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewApiTokenAffinityConfig {
    pub enabled: bool,
    pub request_limit: u32,
    pub initial_account: Option<String>,
    pub target_account: Option<String>,
    #[serde(default)]
    pub allow_failure_fallback: bool,
}

impl Default for NewApiTokenAffinityConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            request_limit: 50,
            initial_account: None,
            target_account: None,
            allow_failure_fallback: false,
        }
    }
}

impl NewApiTokenAffinityConfig {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.request_limit > 0
            && (!self.enabled || self.target_account.is_some())
            && self
                .initial_account
                .as_ref()
                .is_none_or(|id| ProviderAccountId::new(id.clone()).is_ok())
            && self
                .target_account
                .as_ref()
                .is_none_or(|id| ProviderAccountId::new(id.clone()).is_ok())
    }

    #[must_use]
    pub fn effective_rule(&self) -> Option<NewApiTokenAffinityRule> {
        if !self.enabled {
            return None;
        }
        Some(NewApiTokenAffinityRule {
            request_limit: NonZeroU32::new(self.request_limit)?,
            initial_account: self
                .initial_account
                .as_ref()
                .map(|id| ProviderAccountId::new(id.clone()))
                .transpose()
                .ok()?,
            target_account: ProviderAccountId::new(self.target_account.clone()?).ok()?,
            allow_failure_fallback: self.allow_failure_fallback,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewApiTokenAffinityRule {
    pub request_limit: NonZeroU32,
    pub initial_account: Option<ProviderAccountId>,
    pub target_account: ProviderAccountId,
    pub allow_failure_fallback: bool,
}
