<script setup lang="ts">
import type { ProtectionDraft, ProtectionGroupDraft } from './form'
import type { ProtectionPresetKey } from './presets'
import { ZButton, ZCard, ZEmpty, ZMenuItem, ZPopover, ZSwitch } from '@codex-proxy/ui'
import { ChevronDown, Play, Plus } from '@lucide/vue'
import { computed, shallowRef } from 'vue'
import {
  createEmptyProtectionGroup,
  duplicateProtectionGroup,
  protectionLimits,
  protectionTotalRules,
} from './form'
import { createProtectionGroupFromPreset, protectionPresets } from './presets'
import ProtectionGroupCard from './ProtectionGroupCard.vue'
import ProtectionGroupEditorModal from './ProtectionGroupEditorModal.vue'
import ProtectionTestModal from './ProtectionTestModal.vue'

const props = defineProps<{ disabled: boolean, showErrors: boolean }>()
const policy = defineModel<ProtectionDraft>({ required: true })

const presetOpen = shallowRef(false)
const emptyPresetOpen = shallowRef(false)
const editorOpen = shallowRef(false)
const testOpen = shallowRef(false)
const editingGroup = shallowRef<ProtectionGroupDraft | null>(null)
const isNew = shallowRef(false)

const enabledCount = computed(() => policy.value.groups.filter(group => group.enabled).length)
const totalRules = computed(() => protectionTotalRules(policy.value))
const canAddGroup = computed(() => policy.value.groups.length < protectionLimits.groups && totalRules.value < protectionLimits.totalRules)
const duplicateGroupIds = computed(() => {
  const seen = new Set<string>()
  const duplicates = new Set<string>()
  for (const group of policy.value.groups) {
    if (seen.has(group.id))
      duplicates.add(group.id)
    seen.add(group.id)
  }
  return duplicates
})
const otherGroupIds = computed(() => {
  const ids = new Set<string>()
  for (const group of policy.value.groups) {
    if (isNew.value || group.id !== editingGroup.value?.id)
      ids.add(group.id)
  }
  return ids
})
const maxRulesAllowed = computed(() => {
  const usedByOthers = totalRules.value - (isNew.value
    ? 0
    : editingGroup.value?.rules.length ?? 0)
  return Math.max(0, protectionLimits.totalRules - usedByOthers)
})
const topLevelError = computed(() => {
  if (!props.showErrors)
    return ''
  if (policy.value.groups.length > protectionLimits.groups)
    return `最多添加 ${protectionLimits.groups} 个策略组`
  if (policy.value.enabled && !enabledCount.value)
    return '启用错误保护前，请至少启用一个策略组'
  if (totalRules.value > protectionLimits.totalRules)
    return `所有策略组规则总数不能超过 ${protectionLimits.totalRules} 条`
  return ''
})

function updatePolicy(patch: Partial<ProtectionDraft>) {
  if (!props.disabled) {
    policy.value = {
      ...policy.value,
      ...patch,
    }
  }
}

function openCreate(presetKey?: ProtectionPresetKey) {
  presetOpen.value = false
  emptyPresetOpen.value = false
  if (props.disabled || !canAddGroup.value)
    return
  editingGroup.value = presetKey
    ? createProtectionGroupFromPreset(presetKey)
    : createEmptyProtectionGroup()
  isNew.value = true
  editorOpen.value = true
}

function openEdit(group: ProtectionGroupDraft) {
  if (props.disabled)
    return
  editingGroup.value = group
  isNew.value = false
  editorOpen.value = true
}

function applyGroup(group: ProtectionGroupDraft) {
  updatePolicy({
    groups: isNew.value
      ? [...policy.value.groups, group]
      : policy.value.groups.map(item => item.id === group.id
          ? group
          : item),
  })
}

function toggleGroup(id: string, enabled: boolean) {
  updatePolicy({
    groups: policy.value.groups.map(group => group.id === id
      ? { ...group, enabled }
      : group),
  })
}

function duplicateGroup(group: ProtectionGroupDraft) {
  if (props.disabled || !canAddGroup.value || totalRules.value + group.rules.length > protectionLimits.totalRules)
    return
  updatePolicy({
    groups: [
      ...policy.value.groups,
      duplicateProtectionGroup(group),
    ],
  })
}

function removeGroup(id: string) {
  updatePolicy({
    groups: policy.value.groups.filter(group => group.id !== id),
  })
}

function canAddPreset(ruleCount: number): boolean {
  return canAddGroup.value && totalRules.value + ruleCount <= protectionLimits.totalRules
}
</script>

<template>
  <div class="grid min-w-0 gap-5">
    <ZCard
      title="错误保护"
      description="按策略组独立配置失败阈值、冷却时长、恢复方式与匹配规则，命中后暂停账号调度"
    >
      <template #actions>
        <ZSwitch
          :model-value="policy.enabled"
          :disabled="disabled"
          aria-label="启用错误保护"
          label="启用错误保护"
          @update:model-value="updatePolicy({ enabled: $event })"
        />
      </template>
      <template #body>
        <div class="grid gap-3">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-z-sm text-z-text-secondary">
              <span class="tabular-nums">已启用 {{ enabledCount }} / {{ policy.groups.length }} 个策略组</span>
              <span class="text-z-text-quaternary tabular-nums">规则 {{ totalRules }} / {{ protectionLimits.totalRules }} 条</span>
            </div>
            <div class="flex flex-wrap items-center gap-2">
              <ZButton size="small" variant="text" :disabled="disabled" @click="testOpen = true">
                <template #icon>
                  <Play class="size-3.5" />
                </template>
                测试匹配
              </ZButton>
              <ZPopover v-model="presetOpen" placement="bottom-end">
                <template #reference>
                  <ZButton size="small" :disabled="disabled || !canAddGroup">
                    从预设添加
                    <ChevronDown class="ml-1 size-3.5" />
                  </ZButton>
                </template>
                <div class="w-72 p-1.5">
                  <ZMenuItem
                    v-for="preset in protectionPresets"
                    :key="preset.key"
                    :disabled="disabled || !canAddPreset(preset.group.rules.length)"
                    @click="openCreate(preset.key)"
                  >
                    <div class="grid min-w-0 gap-0.5 py-0.5">
                      <span class="truncate text-z-sm font-emphasis text-z-text">{{ preset.name }}</span>
                      <span class="truncate text-z-xs text-z-text-tertiary">{{ preset.description }}</span>
                    </div>
                  </ZMenuItem>
                </div>
              </ZPopover>
              <ZButton size="small" type="primary" :disabled="disabled || !canAddGroup" @click="openCreate()">
                <template #icon>
                  <Plus class="size-3.5" />
                </template>
                添加策略组
              </ZButton>
            </div>
          </div>

          <p
            v-if="!policy.enabled && policy.groups.length"
            class="m-0 rounded-z bg-z-fill-quaternary px-3 py-2 text-z-xs text-z-text-secondary"
          >
            总开关关闭期间所有策略组均不生效，仍可提前编辑和调试规则
          </p>

          <p v-if="topLevelError" role="alert" class="m-0 rounded-z bg-z-error-container px-3 py-2 text-z-sm text-z-error-on-container">
            {{ topLevelError }}
          </p>
        </div>
      </template>
    </ZCard>

    <ZCard v-if="!policy.groups.length">
      <ZEmpty title="暂无错误保护策略组" description="可从常用预设快速创建，或新建空白策略组" size="small" surface="none">
        <template #action>
          <div class="flex flex-wrap items-center justify-center gap-2">
            <ZPopover v-model="emptyPresetOpen" placement="bottom">
              <template #reference>
                <ZButton :disabled="disabled">
                  从预设添加
                  <ChevronDown class="ml-1 size-3.5" />
                </ZButton>
              </template>
              <div class="w-72 p-1.5">
                <ZMenuItem
                  v-for="preset in protectionPresets"
                  :key="preset.key"
                  :disabled="disabled || !canAddPreset(preset.group.rules.length)"
                  @click="openCreate(preset.key)"
                >
                  <div class="grid min-w-0 gap-0.5 py-0.5">
                    <span class="truncate text-z-sm font-emphasis text-z-text">{{ preset.name }}</span>
                    <span class="truncate text-z-xs text-z-text-tertiary">{{ preset.description }}</span>
                  </div>
                </ZMenuItem>
              </div>
            </ZPopover>
            <ZButton type="primary" :disabled="disabled" @click="openCreate()">
              <template #icon>
                <Plus class="size-4" />
              </template>
              新建空白策略组
            </ZButton>
          </div>
        </template>
      </ZEmpty>
    </ZCard>

    <div v-else class="grid min-w-0 gap-4">
      <ProtectionGroupCard
        v-for="group in policy.groups"
        :key="group.id"
        :group="group"
        :policy-enabled="policy.enabled"
        :disabled="disabled"
        :can-duplicate="canAddPreset(group.rules.length)"
        :show-errors="showErrors"
        :duplicate-id="duplicateGroupIds.has(group.id)"
        @toggle="toggleGroup(group.id, $event)"
        @edit="openEdit(group)"
        @duplicate="duplicateGroup(group)"
        @remove="removeGroup(group.id)"
      />
    </div>

    <ProtectionGroupEditorModal
      v-model="editorOpen"
      :group="editingGroup"
      :is-new="isNew"
      :disabled="disabled"
      :max-rules-allowed="maxRulesAllowed"
      :existing-group-ids="otherGroupIds"
      @apply="applyGroup"
    />

    <ProtectionTestModal v-model="testOpen" :policy="policy" />
  </div>
</template>
