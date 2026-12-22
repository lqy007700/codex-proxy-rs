<script setup lang="ts">
import type { ProtectionGroupDraft } from './form'
import type { ProtectionRule } from '@/api/modules/settings/protection'
import { ZButton, ZCheckbox, ZDialog, ZForm, ZFormItem, ZIconButton, ZInput, ZPopover, ZSwitch } from '@codex-proxy/ui'
import { Activity, CircleAlert, Gauge, Plus, Snowflake, Timer } from '@lucide/vue'
import { cloneDeep } from 'es-toolkit'
import { computed, ref, shallowRef, useId, watch } from 'vue'
import {
  createEmptyProtectionGroup,
  createProtectionRule,
  formatProtectionDuration,
  protectionDurationPresets,
  protectionGroupError,
  protectionGroupNameError,
  protectionLimits,
  protectionWindowPresets,
} from './form'
import ProtectionRuleRow from './ProtectionRuleRow.vue'

const props = defineProps<{
  group: ProtectionGroupDraft | null
  isNew: boolean
  disabled: boolean
  maxRulesAllowed: number
  existingGroupIds: ReadonlySet<string>
}>()

const emit = defineEmits<{
  apply: [group: ProtectionGroupDraft]
}>()

const open = defineModel<boolean>({ required: true })
const draft = ref<ProtectionGroupDraft>(createEmptyProtectionGroup())
const expandedRuleId = shallowRef<string | null>(null)
const showErrors = shallowRef(false)
const nameEdited = shallowRef(false)
const nameId = useId()
const probeModelId = useId()
const helpId = useId()

watch(open, (visible) => {
  if (!visible)
    return
  showErrors.value = false
  nameEdited.value = false
  draft.value = cloneDeep(props.group ?? createEmptyProtectionGroup())
  expandedRuleId.value = props.isNew
    ? draft.value.rules[0]?.id ?? null
    : null
})

const dialogTitle = computed(() => props.isNew
  ? '新增策略组'
  : '编辑策略组')

const nameError = computed(() => showErrors.value || nameEdited.value
  ? protectionGroupNameError(draft.value.name)
  : '')

const windowHint = computed(() => formatProtectionDuration(draft.value.windowSeconds) || '范围 60～3600 秒')
const durationHint = computed(() => formatProtectionDuration(draft.value.durationSeconds) || '范围 300～604800 秒')

const ruleLimit = computed(() => Math.min(protectionLimits.rules, props.maxRulesAllowed))

const groupError = computed(() => {
  const err = protectionGroupError(draft.value, props.existingGroupIds)
  if (err)
    return err
  if (draft.value.rules.length > props.maxRulesAllowed)
    return `所有策略组规则总数不能超过 ${protectionLimits.totalRules} 条，当前最多保留 ${props.maxRulesAllowed} 条`
  return ''
})

function updateName(name: string) {
  nameEdited.value = true
  update({ name })
}

function update(patch: Partial<ProtectionGroupDraft>) {
  if (!props.disabled) {
    draft.value = {
      ...draft.value,
      ...patch,
    }
  }
}

function numericModel(key: 'threshold' | 'windowSeconds' | 'durationSeconds') {
  return computed({
    get: () => draft.value[key] === null
      ? ''
      : String(draft.value[key]),
    set: (value: string) => update({
      [key]: value.trim() && Number.isFinite(Number(value))
        ? Number(value)
        : null,
    }),
  })
}

const threshold = numericModel('threshold')
const windowSeconds = numericModel('windowSeconds')
const durationSeconds = numericModel('durationSeconds')

function addRule() {
  if (props.disabled || draft.value.rules.length >= ruleLimit.value)
    return
  const rule = createProtectionRule()
  update({
    rules: [...draft.value.rules, rule],
  })
  expandedRuleId.value = rule.id
}

function updateRule(rule: ProtectionRule) {
  update({
    rules: draft.value.rules.map(previous => previous.id === rule.id
      ? rule
      : previous),
  })
}

function removeRule(id: string) {
  update({
    rules: draft.value.rules.filter(rule => rule.id !== id),
  })
  if (expandedRuleId.value === id)
    expandedRuleId.value = null
}

function confirm() {
  if (props.disabled)
    return
  showErrors.value = true
  if (groupError.value)
    return
  emit('apply', cloneDeep(draft.value))
  open.value = false
}
</script>

<template>
  <ZDialog
    v-model="open"
    :title="dialogTitle"
    description="独立配置该策略组的失败阈值、冷却时长、恢复方式与匹配规则"
    width="56rem"
  >
    <div class="grid gap-5">
      <section class="grid gap-4 rounded-z-card bg-z-fill-quaternary p-4" aria-label="策略组基本参数">
        <div class="flex flex-wrap items-end justify-between gap-3">
          <ZFormItem label="策略组名称" :for="nameId" class="min-w-0 flex-1 basis-64">
            <ZInput
              :id="nameId"
              :model-value="draft.name"
              :disabled="disabled"
              placeholder="例如：容量过载保护"
              :aria-invalid="Boolean(nameError)"
              @update:model-value="updateName"
            />
            <p v-if="nameError" role="alert" class="m-0 mt-1 text-z-xs text-z-error-text">
              {{ nameError }}
            </p>
          </ZFormItem>
          <ZSwitch
            :model-value="draft.enabled"
            :disabled="disabled"
            label="启用此策略组"
            class="mb-1.5 shrink-0"
            @update:model-value="update({ enabled: $event })"
          />
        </div>

        <ZForm class="sm:grid-cols-2 sm:items-start">
          <ZFormItem
            label="失败阈值"
            description="组内规则命中的失败共同累计，范围 1～1000 次"
          >
            <ZInput
              v-model="threshold"
              :disabled="disabled"
              aria-label="失败阈值"
              type="number"
              :min="protectionLimits.thresholdMin"
              :max="protectionLimits.thresholdMax"
              step="1"
            >
              <template #prefix>
                <Activity class="size-4" />
              </template>
              <template #suffix>
                <span class="text-z-sm">次</span>
              </template>
            </ZInput>
          </ZFormItem>

          <ZFormItem
            label="恢复探测模型"
            description="留空自动选用首个可用模型"
            :for="probeModelId"
          >
            <template #extra>
              <ZCheckbox
                :model-value="draft.probeEnabled"
                :disabled="disabled"
                label="探测成功后恢复"
                @update:model-value="update({ probeEnabled: $event })"
              />
            </template>
            <ZInput
              :id="probeModelId"
              :model-value="draft.probeModel"
              :disabled="disabled || !draft.probeEnabled"
              aria-label="恢复探测模型"
              placeholder="留空自动选择"
              @update:model-value="update({ probeModel: $event })"
            >
              <template #prefix>
                <Gauge class="size-4" />
              </template>
            </ZInput>
          </ZFormItem>

          <ZFormItem
            label="计数有效期"
            :description="`当前换算：${windowHint}`"
          >
            <div class="grid gap-2">
              <ZInput
                v-model="windowSeconds"
                :disabled="disabled"
                aria-label="计数有效期秒数"
                type="number"
                :min="protectionLimits.windowMin"
                :max="protectionLimits.windowMax"
                step="1"
              >
                <template #prefix>
                  <Timer class="size-4" />
                </template>
                <template #suffix>
                  <span class="text-z-sm">秒</span>
                </template>
              </ZInput>
              <div class="flex flex-wrap gap-1.5" role="group" aria-label="计数有效期快捷选项">
                <button
                  v-for="preset in protectionWindowPresets"
                  :key="preset.value"
                  type="button"
                  :disabled="disabled"
                  class="cursor-pointer rounded-full border-0 px-2.5 py-1 text-z-xs font-emphasis transition-colors disabled:cursor-not-allowed disabled:opacity-50 motion-reduce:transition-none"
                  :class="draft.windowSeconds === preset.value
                    ? 'bg-z-primary-container text-z-primary-on-container'
                    : 'bg-z-bg-container text-z-text-secondary hover:bg-z-fill-tertiary hover:text-z-text'"
                  @click="update({ windowSeconds: preset.value })"
                >
                  {{ preset.label }}
                </button>
              </div>
            </div>
          </ZFormItem>

          <ZFormItem
            label="冷却时长"
            :description="`当前换算：${durationHint}`"
          >
            <div class="grid gap-2">
              <ZInput
                v-model="durationSeconds"
                :disabled="disabled"
                aria-label="冷却时长秒数"
                type="number"
                :min="protectionLimits.durationMin"
                :max="protectionLimits.durationMax"
                step="1"
              >
                <template #prefix>
                  <Snowflake class="size-4" />
                </template>
                <template #suffix>
                  <span class="text-z-sm">秒</span>
                </template>
              </ZInput>
              <div class="flex flex-wrap gap-1.5" role="group" aria-label="冷却时长快捷选项">
                <button
                  v-for="preset in protectionDurationPresets"
                  :key="preset.value"
                  type="button"
                  :disabled="disabled"
                  class="cursor-pointer rounded-full border-0 px-2.5 py-1 text-z-xs font-emphasis transition-colors disabled:cursor-not-allowed disabled:opacity-50 motion-reduce:transition-none"
                  :class="draft.durationSeconds === preset.value
                    ? 'bg-z-primary-container text-z-primary-on-container'
                    : 'bg-z-bg-container text-z-text-secondary hover:bg-z-fill-tertiary hover:text-z-text'"
                  @click="update({ durationSeconds: preset.value })"
                >
                  {{ preset.label }}
                </button>
              </div>
            </div>
          </ZFormItem>
        </ZForm>
      </section>

      <section class="grid min-w-0 gap-3" aria-label="匹配规则">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex min-w-0 items-center gap-1">
            <span class="text-z-sm font-emphasis text-z-text-secondary">命中任意规则后累计</span>
            <ZPopover trigger="hover-click" placement="top-start" :hover-delay="240">
              <template #reference="{ open: helpOpen }">
                <ZIconButton
                  size="small"
                  aria-label="匹配规则说明"
                  :aria-expanded="helpOpen"
                  :aria-describedby="helpOpen ? helpId : undefined"
                >
                  <CircleAlert class="size-3.5" />
                </ZIconButton>
              </template>
              <div :id="helpId" class="grid max-w-80 gap-2 px-3 py-2 text-z-sm leading-relaxed text-z-text-secondary">
                <p class="m-0">
                  规则内需满足全部条件，每个条件命中任意候选值即可，同一次失败在同组内只累计一次
                </p>
                <p class="m-0">
                  字段缺失与空文本不同，等值比较忽略两端空白，忽略大小写仅适用于 ASCII 字母
                </p>
                <p class="m-0">
                  单组 1～32 条规则，所有组总计最多 64 条规则，全部文本合计不超过 64 KiB UTF-8
                </p>
              </div>
            </ZPopover>
          </div>
          <ZButton size="small" :disabled="disabled || draft.rules.length >= ruleLimit" @click="addRule">
            <template #icon>
              <Plus class="size-3.5" />
            </template>
            添加规则
          </ZButton>
        </div>

        <p v-if="!draft.rules.length" class="m-0 rounded-z bg-z-fill-quaternary px-4 py-4 text-z-sm text-z-text-tertiary">
          暂无规则，每个策略组至少需要 1 条匹配规则
        </p>
        <div v-else class="grid min-w-0 gap-2">
          <template v-for="(rule, index) in draft.rules" :key="rule.id">
            <span v-if="index > 0" class="pl-4 text-z-xs font-emphasis text-z-text-tertiary">或</span>
            <ProtectionRuleRow
              :rule="rule"
              :expanded="expandedRuleId === rule.id"
              :show-errors="showErrors"
              :disabled="disabled"
              @toggle="expandedRuleId = expandedRuleId === rule.id ? null : rule.id"
              @remove="removeRule(rule.id)"
              @update="updateRule"
            />
          </template>
        </div>
      </section>

      <p v-if="showErrors && groupError" role="alert" class="m-0 rounded-z bg-z-error-container px-3 py-2 text-z-sm text-z-error-on-container">
        {{ groupError }}
      </p>
    </div>

    <template #footer>
      <ZButton @click="open = false">
        取消
      </ZButton>
      <ZButton type="primary" :disabled="disabled" @click="confirm">
        应用到草稿
      </ZButton>
    </template>
  </ZDialog>
</template>
