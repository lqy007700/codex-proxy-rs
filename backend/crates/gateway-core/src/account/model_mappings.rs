//! 账号级精确模型映射的校验与单步解析

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

use crate::validation::validate_text;

/// 已校验的账号映射；目标是最终上游 ID，不递归解释其他映射
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct AccountModelMappings(BTreeMap<String, ModelMapping>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum ModelMapping {
    Enabled(String),
    Configured(MappingConfig),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MappingConfig {
    target: String,
    enabled: bool,
}

impl ModelMapping {
    fn active_target(&self) -> Option<&str> {
        match self {
            Self::Enabled(target) => Some(target),
            Self::Configured(config) => config.enabled.then_some(config.target.as_str()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("modelMappings requires at most 256 exact model pairs (at most 256 bytes per ID)")]
pub struct InvalidAccountModelMappings;

impl AccountModelMappings {
    #[must_use]
    pub const fn empty() -> Self {
        Self(BTreeMap::new())
    }

    pub fn new(mappings: BTreeMap<String, String>) -> Result<Self, InvalidAccountModelMappings> {
        Self::validate(
            mappings
                .into_iter()
                .map(|(source, target)| (source, ModelMapping::Enabled(target)))
                .collect(),
        )
    }

    fn validate(
        mut mappings: BTreeMap<String, ModelMapping>,
    ) -> Result<Self, InvalidAccountModelMappings> {
        if mappings.len() > 256
            || mappings.iter_mut().any(|(source, mapping)| {
                if let ModelMapping::Configured(MappingConfig {
                    target,
                    enabled: true,
                }) = mapping
                {
                    *mapping = ModelMapping::Enabled(std::mem::take(target));
                }
                let target = match mapping {
                    ModelMapping::Enabled(target) => target,
                    ModelMapping::Configured(config) => &config.target,
                };
                [source.as_str(), target.as_str()].into_iter().any(|model| {
                    model.trim() != model
                        || model.contains('*')
                        || validate_text(model, 256, true, None).is_err()
                })
            })
        {
            return Err(InvalidAccountModelMappings);
        }
        Ok(Self(mappings))
    }

    #[must_use]
    pub fn target(&self, requested: &str) -> Option<&str> {
        self.0.get(requested).and_then(ModelMapping::active_target)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0
            .iter()
            .filter_map(|(source, mapping)| Some((source.as_str(), mapping.active_target()?)))
    }
}

impl<'de> Deserialize<'de> for AccountModelMappings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::validate(BTreeMap::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}
