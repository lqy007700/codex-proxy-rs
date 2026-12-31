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
        original: &ProviderAccount,
        observations: &[CodexRateLimitObservation],
    ) -> Result<bool, CodexCredentialQuotaError> {
        if original.authentication_kind() != crate::credential::CODEX_AUTHENTICATION_KIND_OAUTH
            || observations.is_empty()
        {
            return Ok(false);
        }
        // 出口代理约束始终绑定收到本次响应时的原始账号
        let expected_connection = Some(gateway_core::account::UpstreamConnection::for_account(
            original,
        ));
        for attempt in 0..QUOTA_MERGE_ATTEMPTS {
            let account = match self.quota_merge_account(original, attempt).await {
                Err(CodexCredentialQuotaError::RevisionConflict) => return Ok(false),
                result => result?,
            };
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
            let prior = existing
                .as_ref()
                .map_or_else(|| account.quota_fact(), |observation| observation.state);
            let mut general_at = existing.as_ref().and_then(document::general_observed_at);
            // 具名桶可以先写入，迟到的响应只补通用桶，不能回退套餐、点数或访问结论
            let pending = pending_observations(observations, existing.as_ref());
            if pending.is_empty() {
                return Ok(false);
            }
            let previous = existing.as_ref().and_then(quota_snapshot_from_observation);
            let mut quota = existing
                .map(|observation| observation.quota.into_inner())
                .unwrap_or_default();
            // 同一条流可能跨越周重置，逐条确认后再推进观测时间
            let mut has_quota_facts = false;
            let mut observed_plan = None;
            let mut fresh_credits = false;
            let mut general_state = None;
            let mut snapshot = None;
            for observation in pending {
                let at = observation.observed_at;
                let delayed = Some(at) < merge_base.observed_at;
                let limits = &observation.rate_limits;
                let last = snapshot.as_ref().or(previous.as_ref());
                let update = merge_passive_quota(&mut quota, limits, delayed, last)?;
                if update.stale_general && !update.named {
                    continue;
                }
                if !delayed && !update.stale_general {
                    fresh_credits |= limits.credits.is_some();
                    if let Some(plan) = limits.plan_type.as_deref().filter(|plan| {
                        !plan.trim().is_empty() && !plan.trim().eq_ignore_ascii_case("unknown")
                    }) {
                        observed_plan = Some(plan);
                    }
                }
                has_quota_facts |= update.general || update.named;
                if !has_quota_facts && previous.is_none() {
                    continue;
                }
                let mut current = parse_account_quota_snapshot(
                    account.id().clone(),
                    account.revision(),
                    at,
                    &Value::Object(quota.clone()),
                )?;
                if update.general {
                    general_at = Some(at);
                    general_state = Some(current.quota());
                    current.record_weekly_resets(last, &mut quota);
                } else if let Some(last) = last {
                    current.retain_weekly_resets(last, &mut quota);
                }
                current.retain_limit_evidence(account.quota_limits(), last, &mut quota);
                snapshot = Some(current);
            }
            let Some(snapshot) = snapshot else {
                return Ok(false);
            };
            let latest = snapshot.observed_at();
            let observed_at = merge_base
                .observed_at
                .map_or(latest, |base| base.max(latest));
            document::record_general_time(&mut quota, observed_at, general_at);
            let plan_type = observed_account_plan(account.plan_type(), observed_plan);
            let state = passive_access(&snapshot, prior, general_state, fresh_credits);
            if latest < observed_at && state.observed_at() <= prior.observed_at() {
                return Ok(false);
            }
            let outcome = self
                .store
                .compare_and_swap_quota(QuotaObservation {
                    expected_connection: expected_connection.clone(),
                    quota_pause: Some(snapshot.pause_decision(
                        account.quota_limits(),
                        Some(merge_base),
                        prior,
                    )),
                    plan_type,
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
                self.scheduling.observe(
                    &snapshot
                        .with_observed_at(observed_at)
                        .with_quota_state(state),
                );
            }
            return Ok(true);
        }
        Ok(false)
    }
}

fn pending_observations<'a>(
    observations: &'a [CodexRateLimitObservation],
    current: Option<&QuotaObservation>,
) -> Vec<&'a CodexRateLimitObservation> {
    let mut pending: Vec<_> = observations
        .iter()
        .filter(|observation| {
            let at = observation.observed_at;
            current.is_none_or(|current| {
                at > current.observed_at
                    || (observation
                        .rate_limits
                        .limits
                        .contains_key(DEFAULT_CODEX_LIMIT_ID)
                        && !default_limit_is_named_alias(&observation.rate_limits)
                        && document::can_merge_delayed_general(current, at))
            })
        })
        .collect();
    pending.sort_by_key(|observation| observation.observed_at);
    pending
}

// 只基于纯额度事实推导访问结论，是否启用点数仍由账号层组合
fn passive_access(
    snapshot: &CodexAccountQuotaSnapshot,
    prior: QuotaState,
    general: Option<QuotaState>,
    fresh_credits: bool,
) -> QuotaState {
    let credit_access = prior.evidence() == Some(QuotaEvidence::CreditsAvailable);
    match general {
        Some(state) if state.evidence() == Some(QuotaEvidence::CreditsAvailable) => {
            // 套餐刚耗尽时不能拿合并快照里的旧余额作为首次放行依据
            if credit_access || fresh_credits {
                state
            } else {
                QuotaState::exhausted(
                    QuotaEvidence::AccountLimitReached,
                    state.observed_at().unwrap_or(snapshot.observed_at()),
                    state.reset_at(),
                )
            }
        }
        Some(state) if state.is_exhausted() => state,
        Some(state)
            if state.access() != QuotaAccessState::Unknown
                || !(credit_access || prior.is_exhausted()) =>
        {
            QuotaState::allowed(state.observed_at().unwrap_or(snapshot.observed_at()))
        }
        _ if credit_access && fresh_credits && !snapshot.credits_usable() => QuotaState::exhausted(
            QuotaEvidence::AccountLimitReached,
            snapshot.observed_at(),
            prior.reset_at(),
        ),
        _ => prior,
    }
}

#[derive(Default)]
struct PassiveUpdate {
    general: bool,
    named: bool,
    stale_general: bool,
}

fn merge_passive_quota(
    quota: &mut Map<String, Value>,
    rate_limits: &ParsedRateLimits,
    general_only: bool,
    previous: Option<&CodexAccountQuotaSnapshot>,
) -> Result<PassiveUpdate, CodexCredentialQuotaError> {
    let mut update = PassiveUpdate::default();
    let mut snapshots = RateLimitSnapshotsByLimitId::take_from_document(quota);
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
        if general_only && limit_id != DEFAULT_CODEX_LIMIT_ID {
            continue;
        }
        let Some(rate_limit) = passive_rate_limit_snapshot(details) else {
            continue;
        };
        if limit_id == DEFAULT_CODEX_LIMIT_ID {
            // 同一次通用桶观测的访问结论和窗口不能拆分，独立具名桶仍可更新
            if let Some(previous) = previous
                && previous.regresses_weekly_window(&rate_limit)?
            {
                update.stale_general = true;
                continue;
            }
            update.general = true;
        } else {
            update.named = true;
        }
        snapshots.upsert(&limit_id, details, rate_limit);
        resolved_limit_ids.insert(wire_limit_id.as_str(), limit_id);
    }

    if update.stale_general && !update.named {
        snapshots.write_to_document(quota);
        return Ok(update);
    }
    let active_limit = rate_limits
        .active_limit
        .as_deref()
        .and_then(|wire_limit_id| {
            resolved_limit_ids.get(wire_limit_id).cloned().or_else(|| {
                (!rate_limits.limits.contains_key(wire_limit_id)).then(|| wire_limit_id.to_owned())
            })
        })
        .or_else(|| resolved_limit_ids.get(DEFAULT_CODEX_LIMIT_ID).cloned());
    if !general_only && let Some(active_limit) = active_limit {
        quota.insert("active_limit".to_owned(), Value::String(active_limit));
    }
    if !general_only && !update.stale_general {
        merge_passive_metadata(quota, rate_limits);
    }
    snapshots.write_to_document(quota);
    Ok(update)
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
