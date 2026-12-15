<script setup lang="ts">
import type { ReplayDiagnosis, ReplaySample } from '@/api'
import { ChevronDown, History } from '@lucide/vue'
import { computed } from 'vue'
import { formatInteger, formatPercent } from '@/utils/format'
import { attemptOutcomeText, fieldLabelClass } from '../utils/detail'

const props = defineProps<{ replay: ReplayDiagnosis }>()
const uncached = computed(() => props.replay.first?.uncachedInputTokens)
const difference = computed(() => {
  const previous = props.replay.before?.uncachedInputTokens
  if (previous == null || uncached.value == null)
    return null
  return uncached.value - previous
})

function replayReason(reason: string | null) {
  switch (reason) {
    case 'quota_exhausted': return '原账号额度耗尽'
    case 'pool_unavailable': return '连接池不可用'
    case 'fresh_connection_required': return '需要建立新连接'
    case 'connection_busy': return '原连接忙'
    case 'latest_response_mismatch': return '续写引用的不是最新响应'
    case 'reused_connection_lost': return '原连接已断开'
    case 'upstream_rejected': return '上游拒绝续写'
    case 'transport_payload_too_large': return '请求超出传输大小限制'
    case 'scope_unavailable': return '当前上游无法访问原响应'
    case 'history_unavailable': return '续写历史不可用'
    default: return reason || '—'
  }
}

const historyText = computed(() => {
  const history = props.replay.history
  if (!history)
    return '无法比较'
  return {
    equal: '一致',
    instructions: '指令变化',
    tools: '工具定义变化',
    message: '历史消息变化',
    tool_result: '工具结果变化',
    input: '历史输入变化',
  }[history]
})

const accountText = computed(() => {
  if (props.replay.accountChanged == null)
    return '无法比较'
  return props.replay.accountChanged
    ? '已换号'
    : '未换号'
})
const cacheKeyText = computed(() => {
  if (props.replay.cacheKeyEqual == null)
    return '无法比较'
  return props.replay.cacheKeyEqual
    ? '一致'
    : '已变化'
})

const facts = computed(() => [
  {
    label: '重放原因',
    value: replayReason(props.replay.reason),
  },
  {
    label: '恢复账号',
    value: accountText.value,
  },
  {
    label: '出站缓存键',
    value: cacheKeyText.value,
  },
  {
    label: '历史前缀',
    value: historyText.value,
  },
])

function tokens(value?: number | null) {
  return value == null
    ? '—'
    : formatInteger(value)
}

function usageRow(label: string, sample: ReplaySample | null) {
  const total = sample?.inputTokens
  const cached = sample?.cachedInputTokens
  const share = total && cached != null && cached <= total
    ? cached / total
    : null
  return { label, sample, share }
}

const rows = computed(() => [
  usageRow('恢复前', props.replay.before),
  usageRow('首次重放', props.replay.first),
  usageRow('恢复后下一条', props.replay.next),
])
</script>

<template>
  <details class="group min-w-0 rounded-z-card bg-z-fill-quaternary text-z-sm text-z-text">
    <summary class="grid cursor-pointer list-none gap-4 rounded-z-card p-4 hover:bg-z-fill-quaternary focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-z-primary [&::-webkit-details-marker]:hidden">
      <span class="flex flex-wrap items-center justify-between gap-2">
        <span class="flex items-center gap-2 font-heavy">
          <History :size="16" class="hidden shrink-0 text-z-primary-text sm:inline" aria-hidden="true" />
          历史重放诊断
        </span>
        <span class="ml-auto flex items-center gap-1 font-emphasis text-z-primary-text">
          用量对比
          <ChevronDown :size="15" class="group-open:rotate-180" aria-hidden="true" />
        </span>
      </span>
      <span class="grid min-w-0 grid-cols-2 gap-4 wrap-anywhere sm:grid-cols-4 lg:grid-cols-6">
        <span class="col-span-full flex min-w-0 flex-col gap-1.5 lg:col-span-2">
          <span :class="fieldLabelClass">首次重放未缓存输入</span>
          <span v-if="uncached != null" class="flex flex-wrap items-center gap-x-2 gap-y-1.5 tabular-nums">
            <strong class="text-z leading-snug font-heavy">{{ formatInteger(uncached) }} Token</strong>
            <span
              v-if="difference != null"
              class="rounded-z-sm px-1.5 py-0.5 text-z-xs font-emphasis"
              :class="difference > 0 ? 'bg-z-warning-container text-z-warning-on-container' : 'bg-z-fill-secondary text-z-text-secondary'"
            >
              较恢复前 {{ (difference > 0 ? '+' : '') + formatInteger(difference) }}
            </span>
          </span>
          <span v-else class="font-emphasis">未记录用量</span>
        </span>
        <span v-for="fact in facts" :key="fact.label" class="flex min-w-0 flex-col gap-1.5">
          <span :class="fieldLabelClass">{{ fact.label }}</span>
          <span class="leading-snug font-bold">{{ fact.value }}</span>
        </span>
      </span>
    </summary>
    <div class="overflow-x-auto px-2 pb-2">
      <table class="w-full text-right text-z-xs tabular-nums sm:text-z-sm" aria-label="用量对比">
        <thead class="text-z-text-secondary">
          <tr>
            <th scope="col" class="py-1.5 pl-2 text-left">
              请求阶段
            </th>
            <th scope="col">
              输入 Token
            </th>
            <th scope="col">
              缓存输入
            </th>
            <th scope="col" class="pr-2">
              未缓存输入
            </th>
            <th scope="col" class="hidden w-1/4 pr-2 sm:table-cell">
              缓存占比
            </th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="({ label, sample, share }, index) in rows"
            :key="label"
            :class="index === 1 ? 'bg-z-bg-container font-bold' : 'text-z-text-secondary'"
          >
            <th scope="row" class="rounded-l-z py-2.5 pl-2 text-left font-emphasis">
              {{ label }}
              <span v-if="sample && sample.logicalOutcome !== 'succeeded'" class="text-z-xs">
                ({{ attemptOutcomeText(sample.logicalOutcome) }})
              </span>
            </th>
            <td>{{ tokens(sample?.inputTokens) }}</td>
            <td>
              {{ tokens(sample?.cachedInputTokens) }}
              <span v-if="share != null" class="block text-z-xs font-normal text-z-text-secondary sm:hidden">
                <span class="sr-only">缓存占比</span>
                {{ formatPercent(share) }}
              </span>
            </td>
            <td class="rounded-r-z pr-2 sm:rounded-none">
              {{ tokens(sample?.uncachedInputTokens) }}
            </td>
            <td class="hidden rounded-r-z pr-2 pl-6 sm:table-cell">
              <span class="flex items-center justify-end gap-2">
                <span v-if="share != null" aria-hidden="true" class="h-1.5 flex-1 overflow-hidden rounded-full bg-z-fill-secondary">
                  <span class="block h-full rounded-full bg-z-primary" :style="{ width: `${share * 100}%` }" />
                </span>
                <span class="min-w-13">{{ formatPercent(share) }}</span>
              </span>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  </details>
</template>
