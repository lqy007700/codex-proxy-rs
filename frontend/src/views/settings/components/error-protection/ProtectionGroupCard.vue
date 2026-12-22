<script setup lang="ts">
import type { ProtectionGroupDraft } from './form'
import { ZIconButton, ZSwitch } from '@codex-proxy/ui'
import { Copy, Pencil, Trash2 } from '@lucide/vue'
import { computed } from 'vue'
import {
  formatProtectionDuration,
  protectionGroupError,
  protectionRecoveryLabel,
  protectionRuleSummary,
  trimProtectionText,
} from './form'

const props = defineProps<{
  group: ProtectionGroupDraft
  policyEnabled: boolean
  disabled: boolean
  canDuplicate: boolean
  showErrors: boolean
  duplicateId?: boolean
}>()

const emit = defineEmits<{
  toggle: [enabled: boolean]
  edit: []
  duplicate: []
  remove: []
}>()

const groupTitle = computed(() => trimProtectionText(props.group.name) || '未命名策略组')
const isActive = computed(() => props.policyEnabled && props.group.enabled)
const statusText = computed(() => {
  if (!props.group.enabled)
    return '已停用'
  return props.policyEnabled
    ? '已启用'
    : '总开关未开'
})
const statusClass = computed(() => {
  if (!props.group.enabled)
    return 'bg-z-fill-quaternary text-z-text-tertiary'
  return props.policyEnabled
    ? 'bg-z-success-container text-z-success-on-container'
    : 'bg-z-warning-container text-z-warning-on-container'
})
const validationError = computed(() => props.showErrors
  ? protectionGroupError(props.group, props.duplicateId
      ? new Set([props.group.id])
      : undefined)
  : '')
const thresholdText = computed(() => props.group.threshold === null
  ? '-'
  : `${props.group.threshold} 次`)
const windowText = computed(() => formatProtectionDuration(props.group.windowSeconds) || '-')
const durationText = computed(() => formatProtectionDuration(props.group.durationSeconds) || '-')
const recoveryText = computed(() => protectionRecoveryLabel(props.group))
</script>

<template>
  <article
    class="grid min-w-0 gap-3 rounded-z-card bg-z-bg-container p-4 shadow-z-sm transition-opacity motion-reduce:transition-none"
    :class="!isActive ? 'opacity-85' : undefined"
    :aria-label="groupTitle"
  >
    <header class="flex min-w-0 flex-wrap items-center justify-between gap-3">
      <div class="flex min-w-0 flex-1 items-center gap-2.5">
        <h3 class="m-0 truncate text-z-base font-heavy text-z-text" :title="groupTitle">
          {{ groupTitle }}
        </h3>
        <span
          class="inline-flex h-5 shrink-0 items-center rounded-full px-2 text-z-xs leading-none font-emphasis"
          :class="statusClass"
        >
          {{ statusText }}
        </span>
      </div>
      <div class="flex shrink-0 items-center gap-1.5">
        <ZSwitch
          :model-value="group.enabled"
          :disabled="disabled"
          :aria-label="`切换策略组 ${groupTitle}`"
          class="mr-1"
          @update:model-value="emit('toggle', $event)"
        />
        <ZIconButton
          size="small"
          :disabled="disabled"
          :aria-label="`编辑策略组 ${groupTitle}`"
          @click="emit('edit')"
        >
          <Pencil class="size-4" />
        </ZIconButton>
        <ZIconButton
          size="small"
          :disabled="disabled || !canDuplicate"
          :aria-label="`复制策略组 ${groupTitle}`"
          @click="emit('duplicate')"
        >
          <Copy class="size-4" />
        </ZIconButton>
        <ZIconButton
          size="small"
          :disabled="disabled"
          :aria-label="`删除策略组 ${groupTitle}`"
          @click="emit('remove')"
        >
          <Trash2 class="size-4 text-z-error" />
        </ZIconButton>
      </div>
    </header>

    <div class="flex flex-wrap items-center gap-x-4 gap-y-2 rounded-z bg-z-fill-quaternary px-3 py-2 text-z-sm">
      <div class="flex items-center gap-1.5">
        <span class="text-z-xs text-z-text-tertiary">阈值与窗口</span>
        <span class="font-emphasis text-z-text tabular-nums">{{ thresholdText }} / {{ windowText }}</span>
      </div>
      <div class="flex items-center gap-1.5">
        <span class="text-z-xs text-z-text-tertiary">冷却时长</span>
        <span class="font-emphasis text-z-text tabular-nums">{{ durationText }}</span>
      </div>
      <div class="flex min-w-0 items-center gap-1.5">
        <span class="shrink-0 text-z-xs text-z-text-tertiary">恢复方式</span>
        <span class="truncate font-emphasis text-z-text" :title="recoveryText">{{ recoveryText }}</span>
      </div>
    </div>

    <div class="grid min-w-0 gap-1.5" aria-label="组内匹配规则">
      <div class="flex items-center justify-between gap-2 text-z-xs text-z-text-tertiary">
        <span>命中任意规则后累计（{{ group.rules.length }} 条）</span>
      </div>
      <p v-if="!group.rules.length" class="m-0 rounded-z bg-z-fill-quaternary px-3 py-2 text-z-sm text-z-warning-text">
        暂无规则，请编辑添加至少 1 条匹配规则
      </p>
      <ul v-else class="m-0 grid list-none gap-1.5 p-0">
        <li
          v-for="rule in group.rules"
          :key="rule.id"
          class="grid min-w-0 gap-0.5 rounded-z bg-z-fill-quaternary px-3 py-2 sm:grid-cols-[minmax(8rem,14rem)_minmax(0,1fr)] sm:items-baseline sm:gap-3"
        >
          <span class="truncate text-z-sm font-emphasis text-z-text" :title="rule.name || '未命名规则'">
            {{ rule.name || '未命名规则' }}
          </span>
          <span class="truncate text-z-xs text-z-text-tertiary" :title="protectionRuleSummary(rule)">
            {{ protectionRuleSummary(rule) }}
          </span>
        </li>
      </ul>
    </div>

    <p v-if="validationError" role="alert" class="m-0 text-z-sm text-z-error-text">
      {{ validationError }}
    </p>
  </article>
</template>
