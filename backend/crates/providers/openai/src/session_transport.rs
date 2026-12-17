//! 按账号、会话及恢复代次维护 WS 失败预算，空闲过期后释放状态

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use gateway_core::account::ProviderAccountId;
use gateway_core::provider_ports::ProviderSessionAffinityKey;
use tokio::time::Instant;

const WEBSOCKET_COOLDOWN: Duration = Duration::from_mins(5);
const SESSION_IDLE_RETENTION: Duration = Duration::from_secs(8 * 60 * 60);
const MAX_SESSION_TRANSPORTS: usize = 16_384;

#[derive(Clone, Default)]
pub(crate) struct CodexSessionTransportRecovery {
    state: Arc<Mutex<TransportRecoveryState>>,
}

#[derive(Default)]
struct TransportRecoveryState {
    sessions: HashMap<AccountSessionTransportKey, SessionTransport>,
    account_generations: HashMap<ProviderAccountId, u64>,
}

struct SessionTransport {
    state: TransportState,
    last_used: Instant,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct AccountSessionTransportKey {
    account_id: ProviderAccountId,
    session: ProviderSessionAffinityKey,
}

#[derive(Clone)]
pub(crate) struct SessionTransportScope {
    key: AccountSessionTransportKey,
    account_generation: u64,
}

enum TransportState {
    WebSocket { failures: u32 },
    Cooldown { since: Instant, duration: Duration },
    Http,
}

impl SessionTransport {
    fn expired(&self, now: Instant, fresh_request: bool) -> bool {
        if let TransportState::Cooldown { since, duration } = self.state {
            // 活跃的 HTTP 流量不能延长冷却，长 Retry-After 也不能被空闲回收提前截断
            if now.saturating_duration_since(since) < duration {
                return false;
            }
            if fresh_request {
                return true;
            }
        }
        now.saturating_duration_since(self.last_used) >= SESSION_IDLE_RETENTION
    }
}

impl CodexSessionTransportRecovery {
    pub(crate) fn scope(
        &self,
        account_id: &ProviderAccountId,
        key: &ProviderSessionAffinityKey,
    ) -> SessionTransportScope {
        let state = self.lock();
        SessionTransportScope {
            key: AccountSessionTransportKey {
                account_id: account_id.clone(),
                session: key.clone(),
            },
            account_generation: state
                .account_generations
                .get(account_id)
                .copied()
                .unwrap_or_default(),
        }
    }

    pub(crate) fn uses_http(&self, scope: &SessionTransportScope, fresh_request: bool) -> bool {
        let now = Instant::now();
        let mut state = self.lock();
        if !scope.is_current(&state) {
            return false;
        }
        let Some(session) = state.sessions.get_mut(&scope.key) else {
            return false;
        };
        // 只让新请求重新尝试 WS；同一次执行中的恢复不能切回原传输
        if session.expired(now, fresh_request) {
            state.sessions.remove(&scope.key);
            return false;
        }
        session.last_used = now;
        !matches!(session.state, TransportState::WebSocket { .. })
    }

    /// 返回连续失败是否已耗尽首发加重试预算
    pub(crate) fn record_websocket_failure(
        &self,
        scope: &SessionTransportScope,
        max_retries: u32,
        retry_after: Option<Duration>,
    ) -> bool {
        self.update(scope, |session| {
            // 已降级后到达的旧连接失败不重新计时
            if let TransportState::WebSocket { failures } = &mut session.state {
                if *failures < max_retries {
                    *failures += 1;
                    return false;
                }
                session.state = TransportState::Cooldown {
                    since: Instant::now(),
                    duration: retry_after.unwrap_or_default().max(WEBSOCKET_COOLDOWN),
                };
            }
            true
        })
    }

    pub(crate) fn disable_websocket(&self, scope: &SessionTransportScope) {
        self.update(scope, |session| {
            session.state = TransportState::Http;
            true
        });
    }

    pub(crate) fn websocket_succeeded(&self, scope: &SessionTransportScope) {
        // 并发的早先请求和强制 WS 续接不能撤销已生效的降级
        self.update(scope, |session| {
            if let TransportState::WebSocket { failures } = &mut session.state {
                *failures = 0;
            }
            false
        });
    }

    pub(crate) fn account_is_degraded(&self, account_id: &ProviderAccountId) -> bool {
        let now = Instant::now();
        let mut state = self.lock();
        retain_active_sessions(&mut state.sessions, now);
        state.sessions.iter().any(|(key, session)| {
            key.account_id == *account_id
                && !matches!(session.state, TransportState::WebSocket { .. })
        })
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

    fn update(
        &self,
        scope: &SessionTransportScope,
        update: impl FnOnce(&mut SessionTransport) -> bool,
    ) -> bool {
        let now = Instant::now();
        let mut state = self.lock();
        if !scope.is_current(&state) {
            return false;
        }
        let mut session = state
            .sessions
            .remove(&scope.key)
            .filter(|session| !session.expired(now, false))
            .unwrap_or(SessionTransport {
                state: TransportState::WebSocket { failures: 0 },
                last_used: now,
            });
        let result = update(&mut session);
        if matches!(session.state, TransportState::WebSocket { failures: 0 }) {
            return result;
        }
        session.last_used = now;
        if state.sessions.len() >= MAX_SESSION_TRANSPORTS {
            retain_active_sessions(&mut state.sessions, now);
            if state.sessions.len() >= MAX_SESSION_TRANSPORTS
                && let Some(oldest) = state
                    .sessions
                    .iter()
                    .min_by_key(|(_, session)| session.last_used)
                    .map(|(key, _)| key.clone())
            {
                state.sessions.remove(&oldest);
            }
        }
        state.sessions.insert(scope.key.clone(), session);
        result
    }

    fn lock(&self) -> MutexGuard<'_, TransportRecoveryState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl SessionTransportScope {
    fn is_current(&self, state: &TransportRecoveryState) -> bool {
        state
            .account_generations
            .get(&self.key.account_id)
            .copied()
            .unwrap_or_default()
            == self.account_generation
    }
}

fn retain_active_sessions(
    sessions: &mut HashMap<AccountSessionTransportKey, SessionTransport>,
    now: Instant,
) {
    sessions.retain(|_, session| !session.expired(now, true));
}
