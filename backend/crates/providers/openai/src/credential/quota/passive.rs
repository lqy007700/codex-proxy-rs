//! 推理响应携带的额度观察合并与 Provider 快照规范化

use super::*;
use crate::transport::CodexRateLimitObservation;

impl CodexCredentialQuotaService {
    /// 把正常推理响应携带的限流事实合并进 Provider 原始 quota JSON
    pub async fn synchronize_passive_headers(
        &self,
        account: &ProviderAccount,
        headers: &[(String, String)],
    ) -> Result<bool, CodexCredentialQuotaError> {
        let Some(rate_limits) = parse_rate_limit_headers(headers) else {
            return Ok(false);
        };
        self.synchronize_passive_rate_limits(account, std::slice::from_ref(&rate_limits))
            .await
    }

    /// 把调用方直接提交的限流事实合并后单次落库
    pub async fn synchronize_passive_rate_limits(
        &self,
        account: &ProviderAccount,
        rate_limits: &[ParsedRateLimits],
    ) -> Result<bool, CodexCredentialQuotaError> {
        let observed_at = SystemTime::now();
        let observations = rate_limits
            .iter()
            .cloned()
            .map(|rate_limits| CodexRateLimitObservation {
                rate_limits,
                observed_at,
            })
            .collect::<Vec<_>>();
        self.synchronize_passive_observations(account, &observations)
            .await
    }

    /// 按传输层记录的采集时间合并同一次推理响应的额度事实
    pub async fn synchronize_passive_observations(
        &self,
        account: &ProviderAccount,
        observations: &[CodexRateLimitObservation],
    ) -> Result<bool, CodexCredentialQuotaError> {
        if account.authentication_kind() != crate::credential::CODEX_AUTHENTICATION_KIND_OAUTH
            || observations.is_empty()
        {
            return Ok(false);
        }
        for _ in 0..QUOTA_MERGE_ATTEMPTS {
            let existing = self
                .store
                .get_quotas(std::slice::from_ref(account.id()))
                .await?
                .into_iter()
                .find(|observation| {
                    observation.account_id == *account.id()
                        && observation.expected_revision == account.revision()
                });
            let merge_base = QuotaMergeBase {
                observed_at: existing.as_ref().map(|observation| observation.observed_at),
            };
            // 每次重读只合并比当前快照更新的事实，具名桶不能为旧的通用额度续期
            let mut fresh = observations
                .iter()
                .filter(|observation| {
                    merge_base
                        .observed_at
                        .is_none_or(|at| observation.observed_at > at)
                })
                .collect::<Vec<_>>();
            fresh.sort_by_key(|observation| observation.observed_at);
            let Some(last) = fresh.last() else {
                return Ok(false);
            };
            let observed_at = last.observed_at;
            let rate_limits = fresh.iter().map(|observation| &observation.rate_limits);
            let has_quota_facts = rate_limits.clone().any(|observation| {
                observation
                    .limits
                    .values()
                    .any(|details| passive_rate_limit_snapshot(details).is_some())
            });
            let observed_plan = rate_limits.clone().rev().find_map(|observation| {
                observation.plan_type.as_deref().filter(|plan| {
                    !plan.trim().is_empty() && !plan.trim().eq_ignore_ascii_case("unknown")
                })
            });
            let previous = if account.quota_limits().is_empty() {
                None
            } else {
                existing.as_ref().and_then(quota_snapshot_from_observation)
            };
            let existing_state = existing.as_ref().map(|observation| observation.state);
            if !has_quota_facts && existing_state.is_none() {
                return Ok(false);
            }
            let existing = existing
                .map(|observation| observation.quota.into_inner())
                .unwrap_or_default();
            let mut quota = merge_passive_quota(existing, rate_limits);
            let mut snapshot = parse_account_quota_snapshot(
                account.id().clone(),
                account.revision(),
                observed_at,
                &Value::Object(quota.clone()),
            )?;
            snapshot.retain_limit_evidence(account.quota_limits(), previous.as_ref(), &mut quota);
            // 元数据不重新推导访问事实，点数与套餐的本地策略仍由账号层组合
            let state = if !has_quota_facts {
                existing_state.unwrap_or_else(|| account.quota_fact())
            } else if snapshot.quota().is_exhausted() {
                snapshot.quota()
            } else {
                QuotaState::allowed(observed_at)
            };
            let outcome = self
                .store
                .compare_and_swap_quota(QuotaObservation {
                    expected_connection: Some(
                        gateway_core::account::UpstreamConnection::for_account(account),
                    ),
                    quota_pause: Some(
                        snapshot.pause_decision(account.quota_limits(), Some(merge_base)),
                    ),
                    plan_type: observed_account_plan(account.plan_type(), observed_plan),
                    account_id: account.id().clone(),
                    expected_revision: account.revision(),
                    quota: OpaqueProviderData::new(quota),
                    observed_at,
                    state,
                })
                .await?;
            if outcome == QuotaWriteOutcome::Conflict {
                continue;
            }
            if has_quota_facts {
                self.scheduling.observe(&snapshot.with_quota_state(state));
            }
            return Ok(true);
        }
        Ok(false)
    }
}

fn merge_passive_quota<'a>(
    mut quota: Map<String, Value>,
    observations: impl IntoIterator<Item = &'a ParsedRateLimits>,
) -> Map<String, Value> {
    let mut snapshots = RateLimitSnapshotsByLimitId::take_from_document(&mut quota);
    for rate_limits in observations {
        let default_is_named_alias = default_limit_is_named_alias(rate_limits);
        let mut resolved_limit_ids = BTreeMap::new();
        for (wire_limit_id, details) in &rate_limits.limits {
            // HTTP 与 WebSocket 都可能把活动具名桶镜像为默认 `codex` 窗口
            // 同一 wire 观察里存在相同具名事实时丢弃镜像，不触碰 core 桶
            if wire_limit_id == DEFAULT_CODEX_LIMIT_ID && default_is_named_alias {
                continue;
            }
            let Some(limit_id) = snapshots.resolve_limit_id(details) else {
                continue;
            };
            let Some(rate_limit) = passive_rate_limit_snapshot(details) else {
                continue;
            };
            snapshots.upsert(&limit_id, details, rate_limit);
            resolved_limit_ids.insert(wire_limit_id.as_str(), limit_id);
        }

        let active_limit = rate_limits
            .active_limit
            .as_deref()
            .and_then(|wire_limit_id| {
                resolved_limit_ids.get(wire_limit_id).cloned().or_else(|| {
                    (!rate_limits.limits.contains_key(wire_limit_id))
                        .then(|| wire_limit_id.to_owned())
                })
            })
            .or_else(|| resolved_limit_ids.get(DEFAULT_CODEX_LIMIT_ID).cloned());
        if let Some(active_limit) = active_limit {
            quota.insert("active_limit".to_owned(), Value::String(active_limit));
        }
        merge_passive_metadata(&mut quota, rate_limits);
    }
    snapshots.write_to_document(&mut quota);
    quota
}

fn merge_passive_metadata(quota: &mut Map<String, Value>, rate_limits: &ParsedRateLimits) {
    if let Some(plan_type) = rate_limits.plan_type.as_ref() {
        quota.insert("plan_type".to_owned(), Value::String(plan_type.clone()));
    }
    if let Some(promo_message) = rate_limits.promo_message.as_ref() {
        quota.insert(
            "promo_message".to_owned(),
            Value::String(promo_message.clone()),
        );
    }
    if let Some(reached_type) = rate_limits.rate_limit_reached_type.as_ref() {
        quota.insert(
            "rate_limit_reached_type".to_owned(),
            Value::String(reached_type.clone()),
        );
    }
    if let Some(credits) = rate_limits.credits.as_ref() {
        let mut value = quota
            .remove("credits")
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        value.insert("has_credits".to_owned(), Value::Bool(credits.has_credits));
        value.insert("unlimited".to_owned(), Value::Bool(credits.unlimited));
        if let Some(balance) = credits.balance.as_ref() {
            value.insert("balance".to_owned(), Value::String(balance.clone()));
        } else {
            // 点数对象明确更新但未提供余额时，不能把旧余额继续作为当前余额展示
            value.remove("balance");
        }
        quota.insert("credits".to_owned(), Value::Object(value));
    }
}

fn default_limit_is_named_alias(rate_limits: &ParsedRateLimits) -> bool {
    let Some(default_primary) = rate_limits
        .limits
        .get(DEFAULT_CODEX_LIMIT_ID)
        .and_then(|details| details.primary)
    else {
        return false;
    };
    rate_limits.limits.iter().any(|(limit_id, details)| {
        limit_id != DEFAULT_CODEX_LIMIT_ID && details.primary == Some(default_primary)
    })
}

fn passive_rate_limit_snapshot(details: &RateLimitDetails) -> Option<Map<String, Value>> {
    // 响应头的窗口属于同一次上游观测；跨响应合并会制造不存在的额度窗口
    let mut snapshot = Map::new();
    if let Some(allowed) = details.allowed {
        snapshot.insert("allowed".to_owned(), Value::Bool(allowed));
    }
    if let Some(limit_reached) = details.limit_reached {
        snapshot.insert("limit_reached".to_owned(), Value::Bool(limit_reached));
    }
    for (field, window) in [
        ("primary_window", details.primary),
        ("secondary_window", details.secondary),
    ] {
        let Some(window) = window else {
            continue;
        };
        snapshot.insert(
            field.to_owned(),
            Value::Object(passive_rate_limit_window(window)),
        );
    }
    (!snapshot.is_empty()).then_some(snapshot)
}

fn passive_rate_limit_window(window: RateLimitWindow) -> Map<String, Value> {
    let mut snapshot = Map::new();
    if let Some(number) = serde_json::Number::from_f64(window.used_percent) {
        snapshot.insert("used_percent".to_owned(), Value::Number(number));
    }
    if let Some(seconds) = window
        .window_minutes
        .and_then(|minutes| minutes.checked_mul(60))
    {
        snapshot.insert("limit_window_seconds".to_owned(), Value::from(seconds));
    }
    if let Some(reset_at) = window.reset_at {
        snapshot.insert("reset_at".to_owned(), Value::from(reset_at));
    }
    snapshot
}
