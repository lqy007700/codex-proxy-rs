//! 按账号、逻辑会话与恢复代次维护 API Key 会话重置版本，空闲过期后释放状态

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use gateway_core::account::ProviderAccountId;
use gateway_core::provider_ports::ProviderSessionAffinityKey;
use tokio::time::Instant;

const MAX_SESSION_EPOCHS: usize = 16_384;

#[derive(Clone, Default)]
pub(crate) struct CodexSessionResetState {
    state: Arc<Mutex<SessionResetStateInner>>,
}

#[derive(Default)]
struct SessionResetStateInner {
    sessions: HashMap<AccountSessionResetKey, SessionEpochEntry>,
    account_generations: HashMap<ProviderAccountId, u64>,
}

struct SessionEpochEntry {
    epoch: u64,
    last_used: Instant,
    ttl: Duration,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct AccountSessionResetKey {
    account_id: ProviderAccountId,
    scope: ProviderSessionAffinityKey,
}

#[derive(Clone)]
pub(crate) struct SessionResetScope {
    key: AccountSessionResetKey,
    account_generation: u64,
}

impl SessionResetScope {
    fn is_current(&self, state: &SessionResetStateInner) -> bool {
        state
            .account_generations
            .get(&self.key.account_id)
            .copied()
            .unwrap_or_default()
            == self.account_generation
    }
}

impl CodexSessionResetState {
    pub(crate) fn scope(
        &self,
        account_id: &ProviderAccountId,
        scope: &ProviderSessionAffinityKey,
    ) -> SessionResetScope {
        let state = self.lock();
        SessionResetScope {
            key: AccountSessionResetKey {
                account_id: account_id.clone(),
                scope: scope.clone(),
            },
            account_generation: state
                .account_generations
                .get(account_id)
                .copied()
                .unwrap_or_default(),
        }
    }

    /// 返回当前会话已生效的重置代次，过期或已手动恢复账号时回到 0
    pub(crate) fn current_epoch(&self, scope: &SessionResetScope) -> u64 {
        let now = Instant::now();
        let mut state = self.lock();
        if !scope.is_current(&state) {
            return 0;
        }
        let Some(entry) = state.sessions.get_mut(&scope.key) else {
            return 0;
        };
        if now.saturating_duration_since(entry.last_used) >= entry.ttl {
            state.sessions.remove(&scope.key);
            return 0;
        }
        entry.last_used = now;
        entry.epoch
    }

    /// 仅在恢复重放成功产出后提交新代次，并防止旧代次并发回退
    pub(crate) fn commit_epoch(
        &self,
        scope: &SessionResetScope,
        epoch: u64,
        ttl: Duration,
    ) -> bool {
        if epoch == 0 || ttl.is_zero() {
            return false;
        }
        let now = Instant::now();
        let mut state = self.lock();
        if !scope.is_current(&state) {
            return false;
        }
        retain_active_sessions(&mut state.sessions, now);
        if !state.sessions.contains_key(&scope.key) && state.sessions.len() >= MAX_SESSION_EPOCHS {
            evict_oldest(&mut state.sessions);
        }
        match state.sessions.get_mut(&scope.key) {
            Some(entry) => {
                entry.epoch = entry.epoch.max(epoch);
                entry.last_used = now;
                entry.ttl = ttl;
            }
            None => {
                state.sessions.insert(
                    scope.key.clone(),
                    SessionEpochEntry {
                        epoch,
                        last_used: now,
                        ttl,
                    },
                );
            }
        }
        true
    }

    pub(crate) fn recover_account(&self, account_id: &ProviderAccountId) {
        let mut state = self.lock();
        let generation = state
            .account_generations
            .entry(account_id.clone())
            .or_default();
        *generation = generation.wrapping_add(1);
        state
            .sessions
            .retain(|key, _| key.account_id != *account_id);
    }

    fn lock(&self) -> MutexGuard<'_, SessionResetStateInner> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn retain_active_sessions(
    sessions: &mut HashMap<AccountSessionResetKey, SessionEpochEntry>,
    now: Instant,
) {
    sessions.retain(|_, entry| now.saturating_duration_since(entry.last_used) < entry.ttl);
}

fn evict_oldest(sessions: &mut HashMap<AccountSessionResetKey, SessionEpochEntry>) {
    let Some(oldest_key) = sessions
        .iter()
        .min_by_key(|(_, entry)| entry.last_used)
        .map(|(key, _)| key.clone())
    else {
        return;
    };
    sessions.remove(&oldest_key);
}
