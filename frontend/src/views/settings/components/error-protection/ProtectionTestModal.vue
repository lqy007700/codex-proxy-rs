<script setup lang="ts">
import type { ProtectionDraft } from './form'
import type { ProtectionTestFacts } from './matcher'
import { ZButton, ZCheckbox, ZDialog, ZFormItem, ZInput, ZTextarea } from '@codex-proxy/ui'
import { computed, reactive, watch } from 'vue'
import { protectionGroupSummary, trimProtectionText } from './form'
import { matchProtectionGroups } from './matcher'

const props = defineProps<{ policy: ProtectionDraft }>()
const open = defineModel<boolean>({ required: true })

interface SampleFieldState {
  value: string
  missing: boolean
}

const providerSuggestions = [
  'openai',
  'anthropic',
  'xai',
  'antigravity',
]

const samplePresets: { label: string, facts: ProtectionTestFacts }[] = [
  {
    label: 'OpenAI 过载',
    facts: {
      provider: 'openai',
      status: '503',
      code: 'server_is_overloaded',
      type: 'server_error',
      message: 'Our servers are currently overloaded. Please try again later.',
    },
  },
  {
    label: '403 账号停用',
    facts: {
      provider: 'openai',
      status: '403',
      code: 'account_deactivated',
      type: 'invalid_request_error',
      message: 'Your account_deactivated notice was triggered due to policy violation.',
    },
  },
  {
    label: 'Claude 529 过载',
    facts: {
      provider: 'anthropic',
      status: '529',
      code: null,
      type: 'overloaded_error',
      message: 'Overloaded',
    },
  },
]

const sample = reactive<Record<keyof ProtectionTestFacts, SampleFieldState>>({
  provider: { value: 'openai', missing: false },
  status: { value: '503', missing: false },
  code: { value: 'server_is_overloaded', missing: false },
  type: { value: 'server_error', missing: false },
  message: { value: 'Our servers are currently overloaded. Please try again later.', missing: false },
})

function selectProvider(provider: string) {
  sample.provider.missing = false
  sample.provider.value = provider
}

function applySamplePreset(facts: ProtectionTestFacts) {
  (Object.keys(facts) as Array<keyof ProtectionTestFacts>).forEach((key) => {
    const val = facts[key]
    sample[key] = {
      value: val ?? '',
      missing: val === null,
    }
  })
}

watch(open, (visible) => {
  if (visible && !sample.provider.value && !sample.status.value && !sample.code.value && !sample.type.value && !sample.message.value)
    applySamplePreset(samplePresets[0]!.facts)
})

const facts = computed<ProtectionTestFacts>(() => ({
  provider: sample.provider.missing
    ? null
    : sample.provider.value,
  status: sample.status.missing
    ? null
    : sample.status.value,
  code: sample.code.missing
    ? null
    : sample.code.value,
  type: sample.type.missing
    ? null
    : sample.type.value,
  message: sample.message.missing
    ? null
    : sample.message.value,
}))

const results = computed(() => matchProtectionGroups(props.policy, facts.value))
const matchedGroupCount = computed(() => results.value.filter(item => item.matchedRules.length > 0).length)
const matchedEnabledCount = computed(() => results.value.filter(item => item.enabled && item.matchedRules.length > 0).length)
</script>

<template>
  <ZDialog
    v-model="open"
    title="测试匹配"
    description="基于当前草稿在浏览器本地模拟上游错误匹配，不会产生真实请求或冻结账号"
    width="48rem"
  >
    <div class="grid gap-4">
      <div class="flex flex-wrap items-center gap-2">
        <span class="text-z-xs text-z-text-tertiary">示例样本</span>
        <ZButton
          v-for="preset in samplePresets"
          :key="preset.label"
          size="small"
          @click="applySamplePreset(preset.facts)"
        >
          {{ preset.label }}
        </ZButton>
      </div>

      <section class="grid gap-3 rounded-z-card bg-z-fill-quaternary p-4 sm:grid-cols-2" aria-label="模拟上游错误样本">
        <ZFormItem label="平台">
          <template #extra>
            <ZCheckbox v-model="sample.provider.missing" label="字段缺失" />
          </template>
          <div class="grid gap-1.5">
            <ZInput
              v-model="sample.provider.value"
              :disabled="sample.provider.missing"
              aria-label="模拟平台"
              placeholder="例如 openai"
              class="font-mono"
            />
            <div class="flex flex-wrap gap-1.5" role="group" aria-label="常见平台">
              <button
                v-for="provider in providerSuggestions"
                :key="provider"
                type="button"
                class="cursor-pointer rounded-full border-0 px-2 py-0.5 font-mono text-z-xs transition-colors motion-reduce:transition-none"
                :class="!sample.provider.missing && sample.provider.value === provider
                  ? 'bg-z-primary-container text-z-primary-on-container'
                  : 'bg-z-bg-container text-z-text-secondary hover:bg-z-fill-tertiary hover:text-z-text'"
                @click="selectProvider(provider)"
              >
                {{ provider }}
              </button>
            </div>
          </div>
        </ZFormItem>

        <ZFormItem label="状态码">
          <template #extra>
            <ZCheckbox v-model="sample.status.missing" label="字段缺失" />
          </template>
          <ZInput
            v-model="sample.status.value"
            :disabled="sample.status.missing"
            aria-label="模拟状态码"
            placeholder="例如 503"
            inputmode="numeric"
            class="font-mono"
          />
        </ZFormItem>

        <ZFormItem label="错误码">
          <template #extra>
            <ZCheckbox v-model="sample.code.missing" label="字段缺失" />
          </template>
          <ZInput
            v-model="sample.code.value"
            :disabled="sample.code.missing"
            aria-label="模拟错误码"
            placeholder="留空为空文本"
            class="font-mono"
          />
        </ZFormItem>

        <ZFormItem label="错误类型">
          <template #extra>
            <ZCheckbox v-model="sample.type.missing" label="字段缺失" />
          </template>
          <ZInput
            v-model="sample.type.value"
            :disabled="sample.type.missing"
            aria-label="模拟错误类型"
            placeholder="留空为空文本"
            class="font-mono"
          />
        </ZFormItem>

        <ZFormItem label="错误信息" class="sm:col-span-2">
          <template #extra>
            <ZCheckbox v-model="sample.message.missing" label="字段缺失" />
          </template>
          <ZTextarea
            v-model="sample.message.value"
            :disabled="sample.message.missing"
            aria-label="模拟错误信息"
            placeholder="留空为空文本，包含匹配仅检查前 8 KiB"
            :rows="2"
            size="small"
            class="font-mono"
            spellcheck="false"
          />
        </ZFormItem>
      </section>

      <section class="grid gap-2.5" aria-label="策略组匹配结果">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="text-z-sm font-emphasis text-z-text">
            匹配结果
          </span>
          <span class="text-z-xs text-z-text-tertiary tabular-nums">
            命中 {{ matchedGroupCount }} / {{ results.length }} 个策略组（其中已启用 {{ matchedEnabledCount }} 个）
          </span>
        </div>

        <p
          v-if="!policy.enabled"
          class="m-0 rounded-z bg-z-warning-container px-3 py-2 text-z-xs text-z-warning-on-container"
        >
          当前错误保护总开关未开启，以下为各策略组的调试匹配结果
        </p>

        <p v-if="!results.length" class="m-0 rounded-z bg-z-fill-quaternary px-3 py-3 text-z-sm text-z-text-tertiary">
          暂无策略组，请先添加策略组后再测试
        </p>

        <ul v-else class="m-0 grid list-none gap-2 p-0">
          <li
            v-for="item in results"
            :key="item.group.id"
            class="grid min-w-0 gap-1.5 rounded-z px-3 py-2.5 text-z-sm"
            :class="item.matchedRules.length
              ? item.enabled
                ? 'bg-z-success-container/60 text-z-text'
                : 'bg-z-warning-container/60 text-z-text'
              : 'bg-z-fill-quaternary text-z-text-secondary'"
          >
            <div class="flex min-w-0 flex-wrap items-center justify-between gap-2">
              <div class="flex min-w-0 items-center gap-2">
                <span class="truncate font-emphasis text-z-text">
                  {{ trimProtectionText(item.group.name) || '未命名策略组' }}
                </span>
                <span
                  class="inline-flex h-5 shrink-0 items-center rounded-full px-2 text-z-xs leading-none font-emphasis"
                  :class="item.enabled
                    ? 'bg-z-bg-container text-z-success-text'
                    : 'bg-z-bg-container text-z-text-tertiary'"
                >
                  {{ item.enabled ? '已启用' : '未启用' }}
                </span>
              </div>
              <span
                class="shrink-0 text-z-xs font-emphasis"
                :class="item.matchedRules.length
                  ? item.enabled
                    ? 'text-z-success-text'
                    : 'text-z-warning-text'
                  : 'text-z-text-tertiary'"
              >
                {{ item.matchedRules.length ? `命中 ${item.matchedRules.length} 条规则` : '未命中' }}
              </span>
            </div>
            <p class="m-0 truncate text-z-xs text-z-text-secondary" :title="protectionGroupSummary(item.group)">
              {{ protectionGroupSummary(item.group) }}
            </p>
            <div v-if="item.matchedRules.length" class="flex flex-wrap gap-1.5">
              <span
                v-for="rule in item.matchedRules"
                :key="rule.id"
                class="inline-flex items-center rounded-z bg-z-bg-container px-2 py-0.5 text-z-xs font-emphasis text-z-text"
              >
                {{ rule.name || '未命名规则' }}
              </span>
            </div>
          </li>
        </ul>
      </section>
    </div>

    <template #footer>
      <ZButton @click="open = false">
        关闭
      </ZButton>
    </template>
  </ZDialog>
</template>
