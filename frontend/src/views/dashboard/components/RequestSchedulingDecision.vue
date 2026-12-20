<script setup lang="ts">
import type { UsageRecordDetail } from '@/api'
import { computed } from 'vue'
import { attemptOutcomeClass, attemptOutcomeText, isErrorUsageRecord } from '../utils/detail'
import { schedulingSummary } from '../utils/scheduling'

const props = defineProps<{ detail: UsageRecordDetail }>()
const summary = computed(() => schedulingSummary(props.detail))
</script>

<template>
  <section class="mb-3 rounded-z bg-z-bg-container px-3 py-2.5 text-z-sm text-z-text-secondary" aria-label="调度决策">
    <div class="flex flex-wrap items-center gap-x-3 gap-y-1 tabular-nums">
      <h4 class="m-0 font-heavy text-z-text">
        调度决策
      </h4>
      <span>本次请求尝试 {{ detail.attemptCount }} 次</span>
      <span v-if="summary.complete">换号 {{ summary.switches }} 次</span>
      <span v-else>换号{{ summary.switches ? `至少 ${summary.switches} 次` : '次数无法确认' }}（账号记录不完整）</span>
      <span class="ml-auto font-bold" :class="attemptOutcomeClass(detail.logicalOutcome)">
        {{ summary.terminal || attemptOutcomeText(detail.logicalOutcome) }}
      </span>
    </div>
    <ol v-if="summary.steps.length" class="m-0 mt-2 grid list-none gap-2 p-0">
      <li v-for="step in summary.steps" :key="step.index" class="flex flex-wrap items-baseline gap-x-2 gap-y-1 wrap-anywhere">
        <span class="tabular-nums text-z-text-tertiary">#{{ step.index }}</span>
        <span class="font-bold text-z-text">{{ step.account || '账号未知' }}</span>
        <span v-if="step.binding" class="text-z-text-tertiary">永久绑定：{{ step.binding }}</span>
        <span v-if="step.outcome" :class="attemptOutcomeClass(step.outcome)">{{ step.failure || attemptOutcomeText(step.outcome) }}</span>
        <span v-if="step.action" class="font-emphasis text-z-primary-text">{{ step.action }}</span>
        <span v-if="step.decision">{{ step.decision }}</span>
        <span v-else-if="step.index === detail.attemptCount && isErrorUsageRecord(detail) && !summary.preparation.length">
          未记录重试决策，原因无法确认
        </span>
      </li>
    </ol>
    <p v-for="item in summary.preparation" :key="item.sequence" class="m-0 mt-2 wrap-anywhere">
      尝试 {{ item.index }} 前准备失败 · {{ item.text }}
    </p>
    <p v-if="!summary.steps.length && !summary.preparation.length && !summary.terminal" class="m-0 mt-2">
      缺少调度记录，无法确认重试原因
    </p>
  </section>
</template>
