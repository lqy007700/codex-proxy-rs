//! 基于 Redis 只读 ZCOUNT 读取账号与 Client Key 的实时在途租约数

use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use gateway_admin::model::observability::QueueCounts;
use redis::{Script, aio::ConnectionManager};

use super::{RedisClientAdmissionRepository, RedisCredentialLeaseRepository};

const DEPTHS_SCRIPT: &str = r#"
local clock = redis.call('TIME')
local now = tonumber(clock[1]) * 1000 + math.floor(tonumber(clock[2]) / 1000)
local depths = {}
for _, key in ipairs(KEYS) do
  depths[#depths+1] = redis.call('ZCOUNT', key, '(' .. now, '+inf')
end
return depths
"#;

static DEPTHS: LazyLock<Script> = LazyLock::new(|| Script::new(DEPTHS_SCRIPT));

/// 按 Redis 时钟统计尚未到期的租约数，只读，不回收过期成员
pub(super) async fn live_counts<K>(
    connection: &ConnectionManager,
    keys: &[K],
    key_name: impl Fn(&K) -> Option<String>,
) -> Option<Vec<usize>> {
    let mut connection = connection.clone();
    let mut counts = Vec::with_capacity(keys.len());
    for batch in keys.chunks(super::ACCOUNT_STATE_READ_CONCURRENCY) {
        let mut command = DEPTHS.prepare_invoke();
        for key in batch {
            command.key(key_name(key)?);
        }
        match command.invoke_async::<Vec<usize>>(&mut connection).await {
            Ok(batch_counts) => counts.extend(batch_counts),
            Err(error) => {
                tracing::warn!(%error, "读取实时租约计数失败");
                return None;
            }
        }
    }
    Some(counts)
}

/// 复用准入与账号租约仓库读取实时并发数
/// 单机进程内排队句柄未接入 Redis，waiting 统一返回 None
pub struct RedisQueueStore {
    leases: RedisCredentialLeaseRepository,
    admissions: Arc<RedisClientAdmissionRepository>,
}

impl RedisQueueStore {
    #[must_use]
    pub const fn new(
        leases: RedisCredentialLeaseRepository,
        admissions: Arc<RedisClientAdmissionRepository>,
    ) -> Self {
        Self { leases, admissions }
    }
}

fn queue_counts(len: usize, active: Option<Vec<usize>>) -> Vec<QueueCounts> {
    (0..len)
        .map(|index| QueueCounts {
            in_flight: active
                .as_ref()
                .and_then(|values| values.get(index))
                .copied(),
            waiting: None,
        })
        .collect()
}

#[async_trait]
impl gateway_admin::ports::store::QueueStore for RedisQueueStore {
    async fn accounts(
        &self,
        ids: &[gateway_core::account::ProviderAccountId],
        pool: gateway_core::provider_ports::ProviderConcurrencyPool,
    ) -> Vec<QueueCounts> {
        if ids.is_empty() {
            return Vec::new();
        }
        let active = self.leases.active_counts(ids, pool).await;
        queue_counts(ids.len(), active)
    }

    async fn keys(&self, ids: &[gateway_core::policy::ClientApiKeyId]) -> Vec<QueueCounts> {
        if ids.is_empty() {
            return Vec::new();
        }
        let active = self.admissions.active_counts(ids).await;
        queue_counts(ids.len(), active)
    }
}
