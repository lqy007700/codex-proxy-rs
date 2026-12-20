<script setup lang="ts">
import type { OpsErrorMetadata } from '@/api'
import { ZButton, ZEmpty, ZScrollbar } from '@codex-proxy/ui'
import { RefreshCw } from '@lucide/vue'
import { computed } from 'vue'
import { useRequestDiagnostics } from '../composables/useRequestDiagnostics'
import DiagnosticsDownloadButton from './DiagnosticsDownloadButton.vue'
import RequestSchedulingDecision from './RequestSchedulingDecision.vue'
import RequestTransportFailure from './RequestTransportFailure.vue'
import UsageDetailCodePanel from './UsageDetailCodePanel.vue'

const props = withDefaults(defineProps<{ requestId: string, metadata?: OpsErrorMetadata, active?: boolean }>(), { active: true })
const { selectedId, detail, loading, error, refresh } = useRequestDiagnostics(() => props.requestId, () => props.active)
const trace = computed(() => detail.value?.trace)
const spilloverReasons: Record<string, string> = {
  hard_unavailable: '固定账号不可用或不符合请求条件',
  quota_exhausted: '额度耗尽',
  cooldown: '账号冷却中',
  lease_saturated: '并发已满',
  higher_priority: '存在更高优先级账号',
  pinned_account: '保留原请求的账号归属',
  scheduling_policy: '调度策略限制',
  selection_invariant: '选号约束',
}
const events = computed(() => (trace.value?.events ?? []).map(event => ({
  ...event,
  content: JSON.stringify(event.data, null, 2),
})))
</script>

<template>
  <section class="mt-3 min-w-0 rounded-z-card bg-z-fill-quaternary px-4 py-3.5" aria-label="请求诊断">
    <div class="flex flex-wrap items-center justify-between gap-3">
      <h3 class="m-0 text-z-sm font-heavy text-z-text-secondary">
        请求诊断
      </h3>
      <div class="flex flex-wrap gap-2">
        <ZButton v-if="selectedId !== requestId" type="primary" variant="plain" size="small" @click="selectedId = requestId">
          返回本次请求
        </ZButton>
        <ZButton type="primary" variant="plain" size="small" :loading="loading" @click="refresh">
          <template #icon>
            <RefreshCw :size="14" />
          </template>
          刷新
        </ZButton>
        <DiagnosticsDownloadButton :request-id="selectedId" :active="active" />
      </div>
    </div>
    <p class="mt-1 mb-3 break-all font-mono text-z-xs leading-relaxed text-z-text-secondary">
      {{ selectedId }}
    </p>
    <p v-if="loading" role="status" class="text-z-sm text-z-text-secondary">
      正在加载诊断记录…
    </p>
    <p v-else-if="error" role="alert" class="text-z-sm text-z-error-text">
      {{ error }}
    </p>
    <template v-else-if="detail">
      <RequestSchedulingDecision :detail="detail" />
      <div v-if="detail.relatedRequests?.length" class="mb-3 flex flex-wrap gap-2">
        <span class="self-center text-z-sm text-z-text-secondary">关联请求（不计入本次尝试）</span>
        <ZButton v-for="related in detail.relatedRequests" :key="related.requestId" type="primary" variant="plain" size="small" class="max-w-full" @click="selectedId = related.requestId">
          {{ related.relation === 'recovered_by' ? '查看恢复请求' : '查看先前失败' }} · {{ related.requestId }}
        </ZButton>
      </div>
      <RequestTransportFailure :events="trace?.events ?? []" :metadata="selectedId === requestId ? metadata : undefined" />
      <ZEmpty v-if="!events.length" title="暂无诊断时间线" size="small" surface="none" />
      <template v-else-if="trace">
        <div class="mb-3 grid gap-1 text-z-xs leading-relaxed">
          <p class="m-0 text-z-text-secondary">
            已观测 {{ trace.totalEvents }} 个阶段或事件，展示 {{ events.length }} 条记录
          </p>
          <p v-if="trace.droppedEvents" role="status" class="m-0 text-z-warning-text">
            已达保存上限，{{ trace.droppedEvents }} 个事件未保留
          </p>
        </div>
        <ZScrollbar max-height="32rem">
          <ol class="m-0 grid list-none gap-2 p-0 pr-3">
            <li v-for="event in events" :key="event.sequence" class="min-w-0">
              <details class="group overflow-hidden rounded-z bg-z-bg-container">
                <summary class="cursor-pointer px-3 py-2.5 break-all text-z-xs leading-relaxed transition-colors hover:bg-z-primary-container group-open:bg-z-primary-container focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-z-primary motion-reduce:transition-none">
                  <span class="font-mono tabular-nums text-z-text-secondary">+{{ event.elapsedMs }} ms · #{{ event.sequence }}</span>
                  <span v-if="event.stage === 'account.affinity.permanent'" class="mx-2 text-z-text">
                    永久绑定 {{ event.data.targetAccountId }}
                    <template v-if="event.data.accountId !== event.data.targetAccountId">
                      → {{ event.data.accountId }} · {{ spilloverReasons[String(event.data.reason)] ?? '原因无法确认' }}
                    </template>
                  </span>
                  <span v-else class="mx-2 font-mono text-z-text">{{ event.stage }}</span>
                  <span v-if="event.attemptIndex" class="text-z-text-secondary">尝试 {{ event.attemptIndex }}</span>
                  <span v-if="event.exchangeId" class="text-z-text-secondary"> · 交换 {{ event.exchangeId }}</span>
                  <span v-if="event.count > 1" class="text-z-text-secondary"> · {{ event.count }} 次（至 +{{ event.lastElapsedMs }} ms）</span>
                </summary>
                <div class="mx-3 py-3">
                  <UsageDetailCodePanel title="诊断事实" :content="event.content" max-height="280px" />
                </div>
              </details>
            </li>
          </ol>
        </ZScrollbar>
      </template>
    </template>
  </section>
</template>
