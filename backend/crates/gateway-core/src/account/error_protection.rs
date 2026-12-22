//! 账号错误保护的可编辑规则、匹配事实与有界恢复快照

use sha2::{Digest as _, Sha256};
use std::collections::BTreeSet;

/// 规则只观察已解析的上游事实，不扫描原始响应或改写协议分类
#[derive(Debug, Clone, Copy)]
pub struct AccountErrorFacts<'a> {
    pub provider: &'a str,
    pub status: Option<u16>,
    pub code: Option<&'a str>,
    pub error_type: Option<&'a str>,
    pub message: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AccountErrorField {
    Provider,
    Status,
    Code,
    Type,
    Message,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AccountErrorOperator {
    Equals,
    Contains,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountErrorCondition {
    pub field: AccountErrorField,
    pub operator: AccountErrorOperator,
    pub values: Vec<Option<String>>,
    #[serde(default)]
    pub ignore_case: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountErrorRule {
    pub id: String,
    pub name: String,
    pub conditions: Vec<AccountErrorCondition>,
}

/// 持久状态仅保存有界规则标识，不保存上游错误正文
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountProtectionMatch {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_name: Option<String>,
}

/// 单个错误保护策略组；规则、阈值、窗口与探测参数相互独立
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountErrorProtectionGroup {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub rules: Vec<AccountErrorRule>,
    pub threshold: u32,
    pub window_seconds: u64,
    pub duration_seconds: u64,
    pub probe_enabled: bool,
    pub probe_model: Option<String>,
}

impl AccountErrorProtectionGroup {
    /// 长度前缀避免分隔符碰撞，用于组级计数隔离
    #[must_use]
    pub fn fingerprint(&self) -> String {
        let mut hash = Sha256::new();
        hash_bytes(&mut hash, self.id.as_bytes());
        hash_bytes(&mut hash, self.name.as_bytes());
        hash_bytes(
            &mut hash,
            &[u8::from(self.enabled), u8::from(self.probe_enabled)],
        );
        hash_bytes(&mut hash, &self.threshold.to_le_bytes());
        hash_bytes(&mut hash, &self.window_seconds.to_le_bytes());
        hash_bytes(&mut hash, &self.duration_seconds.to_le_bytes());
        hash_bytes(
            &mut hash,
            self.probe_model.as_deref().unwrap_or_default().as_bytes(),
        );
        hash_bytes(&mut hash, &(self.rules.len() as u64).to_le_bytes());
        for rule in &self.rules {
            hash_bytes(&mut hash, rule.id.as_bytes());
            hash_bytes(&mut hash, rule.name.as_bytes());
            hash_bytes(&mut hash, &(rule.conditions.len() as u64).to_le_bytes());
            for c in &rule.conditions {
                hash_bytes(
                    &mut hash,
                    &[c.field as u8, c.operator as u8, u8::from(c.ignore_case)],
                );
                hash_bytes(&mut hash, &(c.values.len() as u64).to_le_bytes());
                for v in &c.values {
                    hash_bytes(&mut hash, &[u8::from(v.is_some())]);
                    hash_bytes(&mut hash, v.as_deref().unwrap_or_default().as_bytes());
                }
            }
        }
        hash.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

/// 运行时单次错误命中的策略组及其冻结参数
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountProtectionGroupMatch {
    pub group_id: String,
    pub group_name: String,
    pub fingerprint: String,
    pub threshold: u32,
    pub window_seconds: u64,
    pub duration_seconds: u64,
    pub probe_enabled: bool,
    pub probe_model: Option<String>,
    pub rules: Vec<AccountProtectionMatch>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountErrorProtection {
    pub enabled: bool,
    pub groups: Vec<AccountErrorProtectionGroup>,
}

impl<'de> serde::Deserialize<'de> for AccountErrorProtection {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct MultiGroupPolicy {
            enabled: bool,
            groups: Vec<AccountErrorProtectionGroup>,
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct LegacyPolicy {
            enabled: bool,
            rules: Vec<AccountErrorRule>,
            threshold: u32,
            window_seconds: u64,
            duration_seconds: u64,
            probe_enabled: bool,
            probe_model: Option<String>,
        }
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Multi(MultiGroupPolicy),
            Legacy(LegacyPolicy),
        }
        // 兼容旧版单策略 JSON（含 0041 迁移默认值与存量备份），同时拒绝新旧字段混用
        match Wire::deserialize(deserializer)? {
            Wire::Multi(policy) => Ok(Self {
                enabled: policy.enabled,
                groups: policy.groups,
            }),
            Wire::Legacy(legacy) => {
                let groups = if legacy.rules.is_empty() {
                    Vec::new()
                } else {
                    vec![AccountErrorProtectionGroup {
                        id: "default".into(),
                        name: "默认策略组".into(),
                        enabled: true,
                        rules: legacy.rules,
                        threshold: legacy.threshold,
                        window_seconds: legacy.window_seconds,
                        duration_seconds: legacy.duration_seconds,
                        probe_enabled: legacy.probe_enabled,
                        probe_model: legacy.probe_model,
                    }]
                };
                Ok(Self {
                    enabled: legacy.enabled,
                    groups,
                })
            }
        }
    }
}

impl AccountErrorProtection {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.groups.len() > 16 || (self.enabled && !self.groups.iter().any(|g| g.enabled)) {
            return Err("account_error_protection");
        }
        let mut text_bytes = 0usize;
        let mut total_rules = 0usize;
        let mut group_ids = BTreeSet::new();
        for group in &self.groups {
            text_bytes = text_bytes
                .saturating_add(group.id.len())
                .saturating_add(group.name.len())
                .saturating_add(group.probe_model.as_ref().map_or(0, String::len));
            total_rules = total_rules.saturating_add(group.rules.len());
            if text_bytes > 65536
                || total_rules > 64
                || !valid_label(&group.id, 128)
                || !valid_label(&group.name, 128)
                || !group_ids.insert(&group.id)
                || !(1..=1000).contains(&group.threshold)
                || !(60..=3600).contains(&group.window_seconds)
                || !(300..=604800).contains(&group.duration_seconds)
                || group
                    .probe_model
                    .as_deref()
                    .is_some_and(|v| !valid_label(v, 128))
                || group.rules.is_empty()
                || group.rules.len() > 32
            {
                return Err("account_error_protection");
            }
            let mut rule_ids = BTreeSet::new();
            for rule in &group.rules {
                text_bytes = text_bytes
                    .saturating_add(rule.id.len())
                    .saturating_add(rule.name.len());
                if text_bytes > 65536 {
                    return Err("account_error_protection");
                }
                if !valid_label(&rule.id, 128)
                    || !valid_label(&rule.name, 128)
                    || !rule_ids.insert(&rule.id)
                    || rule.conditions.is_empty()
                    || rule.conditions.len() > 8
                    || !rule
                        .conditions
                        .iter()
                        .any(|c| c.field != AccountErrorField::Provider)
                {
                    return Err("account_error_protection");
                }
                for condition in &rule.conditions {
                    let max = if condition.field == AccountErrorField::Message {
                        1024
                    } else {
                        256
                    };
                    if condition.values.is_empty()
                        || condition.values.len() > 16
                        || (condition.operator == AccountErrorOperator::Contains
                            && condition.field != AccountErrorField::Message)
                    {
                        return Err("account_error_protection");
                    }
                    for value in &condition.values {
                        text_bytes =
                            text_bytes.saturating_add(value.as_ref().map_or(0, String::len));
                        if text_bytes > 65536 {
                            return Err("account_error_protection");
                        }
                        if value.as_deref().is_some_and(|v| v.chars().count() > max)
                            || (condition.operator == AccountErrorOperator::Contains
                                && value.as_deref().is_none_or(|v| v.trim().is_empty()))
                            || (condition.field == AccountErrorField::Status
                                && value.as_deref().is_some_and(|v| {
                                    v.len() != 3
                                        || v.parse::<u16>()
                                            .map_or(true, |status| !(100..=599).contains(&status))
                                }))
                        {
                            return Err("account_error_protection");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn compile(&self) -> CompiledAccountErrorProtection {
        let mut ignore_case = [false; 5];
        let mut groups = Vec::with_capacity(self.groups.len());
        for group in &self.groups {
            let mut rules = group.rules.clone();
            for rule in &mut rules {
                for condition in &mut rule.conditions {
                    ignore_case[condition.field as usize] |= condition.ignore_case
                        && condition.operator == AccountErrorOperator::Contains;
                    for candidate in condition.values.iter_mut().flatten() {
                        *candidate = if condition.ignore_case {
                            candidate.trim().to_ascii_lowercase()
                        } else {
                            candidate.trim().to_owned()
                        };
                    }
                }
            }
            groups.push(CompiledGroup {
                id: group.id.clone(),
                name: group.name.clone(),
                enabled: group.enabled,
                fingerprint: group.fingerprint(),
                threshold: group.threshold,
                window_seconds: group.window_seconds,
                duration_seconds: group.duration_seconds,
                probe_enabled: group.probe_enabled,
                probe_model: group.probe_model.clone(),
                rules,
            });
        }
        CompiledAccountErrorProtection {
            policy: self.clone(),
            fingerprint: self.fingerprint(),
            groups,
            ignore_case,
        }
    }

    #[must_use]
    pub fn matching_groups(
        &self,
        facts: AccountErrorFacts<'_>,
    ) -> Vec<AccountProtectionGroupMatch> {
        self.compile().matching_groups(facts)
    }

    #[must_use]
    pub fn matching_rules(&self, facts: AccountErrorFacts<'_>) -> Vec<AccountProtectionMatch> {
        self.compile().matching_rules(facts)
    }

    /// 长度前缀避免分隔符碰撞，内容指纹用于保留无关设置更新前的策略代次
    #[must_use]
    pub fn fingerprint(&self) -> String {
        let mut hash = Sha256::new();
        hash_bytes(&mut hash, &[u8::from(self.enabled)]);
        hash_bytes(&mut hash, &(self.groups.len() as u64).to_le_bytes());
        for group in &self.groups {
            hash_bytes(&mut hash, group.fingerprint().as_bytes());
        }
        hash.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

fn hash_bytes(hash: &mut Sha256, value: &[u8]) {
    hash.update((value.len() as u64).to_le_bytes());
    hash.update(value);
}

fn valid_label(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value == value.trim()
        && value.chars().count() <= max
        && !value.chars().any(char::is_control)
}

#[derive(Debug, Clone)]
struct CompiledGroup {
    id: String,
    name: String,
    enabled: bool,
    fingerprint: String,
    threshold: u32,
    window_seconds: u64,
    duration_seconds: u64,
    probe_enabled: bool,
    probe_model: Option<String>,
    rules: Vec<AccountErrorRule>,
}

/// 发布时归一化候选并缓存指纹，请求只归一化每个实际输入一次
#[derive(Debug, Clone)]
pub struct CompiledAccountErrorProtection {
    policy: AccountErrorProtection,
    fingerprint: String,
    groups: Vec<CompiledGroup>,
    ignore_case: [bool; 5],
}

impl CompiledAccountErrorProtection {
    #[must_use]
    pub fn policy(&self) -> &AccountErrorProtection {
        &self.policy
    }
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    #[must_use]
    pub fn matching_groups(
        &self,
        facts: AccountErrorFacts<'_>,
    ) -> Vec<AccountProtectionGroupMatch> {
        if !self.policy.enabled {
            return Vec::new();
        }
        let status = facts.status.map(|value| value.to_string());
        let raw = [
            Some(facts.provider),
            status.as_deref(),
            facts.code,
            facts.error_type,
            facts.message,
        ];
        // 保留实际存在性；超长输入不能冒充缺失，也不能用截断前缀做整串相等
        let full: [Option<&str>; 5] = raw.map(|value| value.map(str::trim));
        let limits = [1024, 3, 1024, 1024, 8192];
        let observed: [Option<&str>; 5] =
            std::array::from_fn(|index| raw[index].map(|text| prefix(text, limits[index]).trim()));
        let folded: [Option<String>; 5] = std::array::from_fn(|index| {
            if self.ignore_case[index] {
                observed[index].map(str::to_ascii_lowercase)
            } else {
                None
            }
        });
        let mut matched_groups = Vec::new();
        for group in self.groups.iter().filter(|group| group.enabled) {
            let rules: Vec<AccountProtectionMatch> = group
                .rules
                .iter()
                .filter(|rule| {
                    !rule.conditions.is_empty()
                        && rule.conditions.iter().all(|condition| {
                            let index = condition.field as usize;
                            let actual = if condition.ignore_case
                                && condition.operator == AccountErrorOperator::Contains
                            {
                                folded[index].as_deref()
                            } else {
                                observed[index]
                            };
                            condition.values.iter().any(|candidate| {
                                match (actual, candidate.as_deref()) {
                                    (None, None) => {
                                        condition.operator == AccountErrorOperator::Equals
                                    }
                                    (Some(actual), Some(candidate)) => match condition.operator {
                                        AccountErrorOperator::Equals => {
                                            full[index].is_some_and(|value| {
                                                if condition.ignore_case {
                                                    value.eq_ignore_ascii_case(candidate)
                                                } else {
                                                    value == candidate
                                                }
                                            })
                                        }
                                        AccountErrorOperator::Contains => {
                                            !candidate.is_empty() && actual.contains(candidate)
                                        }
                                    },
                                    _ => false,
                                }
                            })
                        })
                })
                .map(|rule| AccountProtectionMatch {
                    id: rule.id.clone(),
                    name: rule.name.clone(),
                    group_id: Some(group.id.clone()),
                    group_name: Some(group.name.clone()),
                })
                .collect();
            if !rules.is_empty() {
                matched_groups.push(AccountProtectionGroupMatch {
                    group_id: group.id.clone(),
                    group_name: group.name.clone(),
                    fingerprint: group.fingerprint.clone(),
                    threshold: group.threshold,
                    window_seconds: group.window_seconds,
                    duration_seconds: group.duration_seconds,
                    probe_enabled: group.probe_enabled,
                    probe_model: group.probe_model.clone(),
                    rules,
                });
            }
        }
        matched_groups
    }

    #[must_use]
    pub fn matching_rules(&self, facts: AccountErrorFacts<'_>) -> Vec<AccountProtectionMatch> {
        self.matching_groups(facts)
            .into_iter()
            .flat_map(|group| group.rules)
            .collect()
    }
}

fn prefix(value: &str, maximum: usize) -> &str {
    let mut end = value.len().min(maximum);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}
