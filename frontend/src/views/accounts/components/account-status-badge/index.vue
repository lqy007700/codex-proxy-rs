<script setup lang="ts">
import type { AccountErrorReason, AccountProtectionRule, AccountStatus } from '@/api'

import { ZPopover, ZScrollbar } from '@codex-proxy/ui'

import { computed } from 'vue'
import { resolveAccountStatusPresentation } from './presenter'
import { useStatusClock } from './useStatusClock'

const props = withDefaults(
  defineProps<{
    status: AccountStatus
    errorReason?: AccountErrorReason | null
    errorMessage?: string | null
    rateLimitRecoveryDisplay?: string | null
    rateLimitReason?: 'upstream_rate_limit' | 'error_protection' | null
    protectionRules?: AccountProtectionRule[]
    recoveryProbeRequired?: boolean
    nextRefreshAt?: string | null
    nextRefreshAtDisplay?: string | null
    variant?: 'inline' | 'pill'
  }>(),
  {
    errorReason: null,
    errorMessage: null,
    rateLimitRecoveryDisplay: null,
    rateLimitReason: null,
    protectionRules: () => [],
    recoveryProbeRequired: false,
    nextRefreshAt: null,
    nextRefreshAtDisplay: null,
    variant: 'inline',
  },
)

const now = useStatusClock()
const presentation = computed(() =>
  resolveAccountStatusPresentation({
    status: props.status,
    errorReason: props.errorReason,
    errorMessage: props.errorMessage,
    rateLimitRecoveryDisplay: props.rateLimitRecoveryDisplay,
    rateLimitReason: props.rateLimitReason,
    protectionRules: props.protectionRules,
    recoveryProbeRequired: props.recoveryProbeRequired,
    nextRefreshAt: props.nextRefreshAt,
    nextRefreshAtDisplay: props.nextRefreshAtDisplay,
    now: now.value.getTime(),
  }),
)
</script>

<template>
  <ZPopover :disabled="!presentation.hasDetail" trigger="hover-click" placement="top-start">
    <template #reference="{ open }">
      <component
        :is="presentation.hasDetail ? 'button' : 'span'"
        :type="presentation.hasDetail ? 'button' : undefined"
        :aria-label="presentation.hasDetail ? presentation.triggerLabel : undefined"
        :aria-expanded="presentation.hasDetail ? open : undefined"
        :aria-haspopup="presentation.hasDetail ? 'dialog' : undefined"
        class="group inline-flex min-w-0 cursor-default border-0 bg-transparent p-0 text-left outline-none"
      >
        <span
          v-if="variant === 'pill'"
          class="inline-flex h-7 shrink-0 items-center rounded-full px-2.5 text-z-sm leading-none font-heavy transition-colors duration-150 motion-reduce:transition-none"
          :class="presentation.statusStyle.text"
        >
          {{ presentation.label }}
        </span>
        <span
          v-else
          class="inline-flex items-center gap-1.5 text-z-sm leading-none font-emphasis transition-colors duration-150 motion-reduce:transition-none"
          :class="presentation.statusStyle.text"
        >
          <span class="size-1.5 rounded-full" :class="presentation.statusStyle.dot" />
          <span>{{ presentation.label }}</span>
        </span>
      </component>
    </template>

    <section class="w-88 overflow-hidden rounded-z-lg">
      <header class="flex items-start gap-3 bg-z-popover-header-bg px-4 py-3">
        <span
          class="inline-flex size-9 shrink-0 items-center justify-center rounded-z"
          :class="presentation.statusStyle.icon"
        >
          <component :is="presentation.icon" class="size-4.5" />
        </span>

        <div class="min-w-0 flex-1">
          <p class="m-0 text-z-xs leading-none font-heavy tracking-[0.08em] text-z-text-tertiary">
            账号状态
          </p>
          <h3 class="mt-1.5 mb-0 text-z-lg leading-5 font-heavy text-z-text text-balance">
            {{ presentation.title }}
          </h3>
        </div>

        <span
          class="inline-flex h-5 shrink-0 items-center rounded-full px-2 text-[10px] leading-none font-heavy"
          :class="presentation.statusStyle.badge"
        >
          {{ presentation.label }}
        </span>
      </header>

      <div class="grid gap-3 px-4 py-3 text-z-sm leading-5">
        <p class="m-0 text-pretty font-emphasis text-z-text-secondary">
          {{ presentation.description }}
        </p>

        <div v-if="presentation.protectionRuleGroups.length" class="grid gap-1.5">
          <span class="text-z-xs font-emphasis text-z-text-tertiary">触发时命中的规则</span>
          <div class="grid gap-2">
            <div v-for="group in presentation.protectionRuleGroups" :key="group.key" class="grid gap-1">
              <span v-if="group.groupName" class="inline-flex w-fit max-w-full items-center rounded-z bg-z-fill-quaternary px-2 py-0.5 text-z-xs font-emphasis text-z-text-secondary wrap-anywhere">
                {{ group.groupName }}
              </span>
              <ul class="m-0 list-none space-y-1 p-0 text-z-text">
                <li v-for="rule in group.rules" :key="`${group.key}:${rule.id}`" class="wrap-anywhere">
                  {{ rule.name }}
                </li>
              </ul>
            </div>
          </div>
        </div>

        <div
          v-if="presentation.rateLimitRecovery"
          class="flex items-center justify-between gap-3 rounded-z bg-z-fill-quaternary px-3 py-2"
        >
          <span class="font-heavy text-z-text-tertiary">{{ presentation.recoveryTimeLabel }}</span>
          <span class="font-mono font-emphasis tabular-nums text-z-text">
            {{ presentation.rateLimitRecovery }}
          </span>
        </div>

        <div
          v-if="presentation.nextRefreshDisplay"
          class="flex items-center justify-between gap-3 rounded-z bg-z-fill-quaternary px-3 py-2"
        >
          <span class="font-heavy text-z-text-tertiary">下次尝试</span>
          <span class="font-mono font-emphasis tabular-nums text-z-text">
            {{ presentation.nextRefreshDisplay }}
          </span>
        </div>

        <div class="rounded-z bg-z-fill-quaternary px-3 py-2.5">
          <p class="m-0 text-z-xs leading-none font-heavy text-z-text-tertiary">
            建议操作
          </p>
          <p class="mt-1.5 mb-0 text-pretty font-emphasis text-z-text">
            {{ presentation.recoveryHint }}
          </p>
        </div>

        <div v-if="presentation.errorText" class="overflow-hidden rounded-z bg-z-fill-tertiary">
          <div class="flex items-center justify-between gap-3 px-3 pt-2.5 pb-1.5">
            <span class="text-z-xs leading-none font-heavy text-z-text-tertiary">上游原始反馈</span>
            <span class="shrink-0 text-[10px] leading-none font-emphasis text-z-text-quaternary">仅供排查</span>
          </div>
          <ZScrollbar class="bg-z-fill-quaternary" max-height="124px">
            <div class="px-3 py-2">
              <pre
                class="m-0 whitespace-pre-wrap wrap-break-word font-mono text-z-xs leading-[1.55] font-emphasis text-z-text-secondary"
              >{{ presentation.errorText }}</pre>
            </div>
          </ZScrollbar>
        </div>
      </div>
    </section>
  </ZPopover>
</template>
