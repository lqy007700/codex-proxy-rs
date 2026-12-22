<script setup lang="ts">
import { ZButton, ZConfirmDialog, ZEmpty, ZIconButton, ZSegmented, ZSelect } from '@codex-proxy/ui'
import { Save, Undo2 } from '@lucide/vue'

import { computed, nextTick, reactive, shallowRef, useTemplateRef, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import AppPageHeader from '@/components/AppPageHeader.vue'

import AccountAffinityCard from './components/AccountAffinityCard.vue'
import AccountWarmupCard from './components/AccountWarmupCard.vue'
import SettingsAlertsSection from './components/alerts/SettingsAlertsSection.vue'
import SettingsBackupSection from './components/backup/SettingsBackupSection.vue'
import ClientProfileCard from './components/ClientProfileCard.vue'
import ConcurrencyPolicyCard from './components/ConcurrencyPolicyCard.vue'
import SettingsErrorProtectionSection from './components/error-protection/SettingsErrorProtectionSection.vue'
import GuardianReviewCard from './components/GuardianReviewCard.vue'
import ModelAliasesCard from './components/ModelAliasesCard.vue'
import OpenAiRoutingCard from './components/OpenAiRoutingCard.vue'
import OpenAiWebsocketPoolCard from './components/OpenAiWebsocketPoolCard.vue'
import PrivacyPolicyCard from './components/privacy/PrivacyPolicyCard.vue'
import PromptRewriteCard from './components/prompt-rewrite/PromptRewriteCard.vue'
import RequestCountryCard from './components/RequestCountryCard.vue'
import RequestHistoryCard from './components/RequestHistoryCard.vue'
import RequestLocationCard from './components/RequestLocationCard.vue'
import ResetCreditCard from './components/ResetCreditCard.vue'
import RotationStrategyCard from './components/RotationStrategyCard.vue'
import SettingsAccessSection from './components/SettingsAccessSection.vue'
import TokenRefreshCard from './components/TokenRefreshCard.vue'
import { useSettingsForm } from './composables/useSettingsForm'
import { useSettingsLeaveGuard } from './composables/useSettingsLeaveGuard'
import { rotationOptions } from './constants'
import PricingSection from './pricing/index.vue'

const route = useRoute()
const router = useRouter()
const sectionOptions = [
  { label: '运行设置', value: 'runtime' },
  { label: '错误保护', value: 'protection' },
  { label: '上游配置', value: 'upstream' },
  { label: '模型定价', value: 'pricing' },
  { label: '安全与访问', value: 'access' },
  { label: '数据备份', value: 'backup' },
  { label: '告警通知', value: 'alerts' },
]
const section = computed(() => {
  switch (route.name) {
    case 'settings-protection': return 'protection'
    case 'settings-upstream': return 'upstream'
    case 'settings-access': return 'access'
    case 'settings-pricing': return 'pricing'
    case 'settings-backup': return 'backup'
    case 'settings-alerts': return 'alerts'
    default: return 'runtime'
  }
})
const isBasicSection = computed(() => !['pricing', 'backup', 'alerts'].includes(section.value))
const visited = reactive(new Set<string>())
const settingsVisited = shallowRef(false)

function switchSection(value = 'runtime'): void {
  void router.push(value === 'runtime'
    ? '/settings'
    : `/settings/${value}`)
}

const {
  loading,
  saving,
  detectingLocation,
  detectLocation,
  hasChanges,
  resetSettings,
  error,
  form,
  smartSchedulingDefaults,
  quotaResetWindowWeightsDefaults,
  mappings,
  addMapping,
  updateMapping,
  removeMapping,
  refreshMarginSecondsValue,
  refreshConcurrencyValue,
  maxConcurrentPerAccountValue,
  openaiGuardianReservedConcurrencyValue,
  maxAccountRotationsValue,
  recoveryAttemptsValue,
  recoveryRotationAttemptsValue,
  openaiSessionAffinityTtlHoursValue,
  maxWaitingPerKeyValue,
  maxWaitingPerAccountValue,
  concurrencyWaitTimeoutSecondsValue,
  maxRetryAfterSecondsValue,
  responsesMaxDecompressedBodyMiBValue,
  usageRetentionDaysValue,
  resetCreditLeadMinutesValue,
  resetCreditMaxWeeklyRemainingPercentValue,
  minCodexDesktopVersionError,
  minCodexCliVersionError,
  websocketPoolErrors,
  saveSettings,
  loadSettings,
} = useSettingsForm()
const backupSection = useTemplateRef<InstanceType<typeof SettingsBackupSection>>('backupSection')
const alertsSection = useTemplateRef<InstanceType<typeof SettingsAlertsSection>>('alertsSection')
const hasUnsavedChanges = computed(() => hasChanges.value || !!backupSection.value?.hasChanges || !!alertsSection.value?.hasChanges)
const { showLeaveConfirm, confirmLeave } = useSettingsLeaveGuard(hasUnsavedChanges)

watch(() => !loading.value && route.hash === '#reset-credits', async (ready) => {
  if (ready) {
    await nextTick()
    document.getElementById('reset-credits')?.scrollIntoView({ block: 'start' })
  }
}, { immediate: true })

const disabled = computed(() => saving.value || loading.value || detectingLocation.value || !!error.value)
const protectionErrorsVisible = shallowRef(false)

function requestSave() {
  protectionErrorsVisible.value = true
  void saveSettings()
}

watch(() => form.accountErrorProtection, () => {
  protectionErrorsVisible.value = false
})

watch(section, (value) => {
  visited.add(value)
  if (isBasicSection.value && !settingsVisited.value) {
    settingsVisited.value = true
    void loadSettings()
  }
}, { immediate: true })
</script>

<template>
  <div class="w-full" :class="section === 'pricing' ? 'flex h-[calc(100dvh-2rem)] flex-none! flex-col min-[961px]:h-[calc(100dvh-3rem)]' : undefined">
    <AppPageHeader title="系统设置" description="配置网关调度、上游与定价，管理访问安全、历史保留与备份" />

    <div class="mt-4 flex min-h-z-control shrink-0 flex-wrap items-center justify-between gap-3">
      <ZSegmented
        :model-value="section"
        aria-label="设置分区"
        class="hidden! bg-(--z-input-bg)! sm:inline-grid!"
        :options="sectionOptions"
        @update:model-value="switchSection"
      />
      <ZSelect
        :model-value="section"
        aria-label="设置分区"
        class="w-full sm:hidden"
        :options="sectionOptions"
        @update:model-value="switchSection"
      />
      <div v-if="section !== 'alerts' && (isBasicSection || hasChanges)" class="ml-auto flex items-center justify-end gap-2">
        <span v-if="hasChanges" class="mr-1 size-1.5 shrink-0 rounded-full bg-z-warning" aria-hidden="true" />
        <ZIconButton v-if="hasChanges" aria-label="撤销全部基础设置更改" variant="solid" :disabled="saving || loading || detectingLocation" @click="resetSettings">
          <Undo2 class="size-4" />
        </ZIconButton>
        <ZButton type="primary" :loading="saving" :disabled="disabled || !hasChanges" @click="requestSave">
          <template #icon>
            <Save class="size-4" />
          </template>
          {{ saving ? '保存中...' : '保存基础设置' }}
        </ZButton>
      </div>
    </div>

    <div v-if="settingsVisited" v-show="isBasicSection" class="mt-5 grid w-full gap-5">
      <ZEmpty v-if="error" title="设置加载失败" role="alert">
        <template #action>
          <ZButton :loading="loading" @click="loadSettings()">
            重新加载
          </ZButton>
        </template>
      </ZEmpty>

      <SettingsAccessSection
        v-if="visited.has('access')"
        v-show="section === 'access'"
        v-model:min-codex-desktop-version="form.minCodexDesktopVersion"
        v-model:min-codex-cli-version="form.minCodexCliVersion"
        v-model:responses-max-decompressed-body-mi-b="responsesMaxDecompressedBodyMiBValue"
        :disabled="disabled"
        :loading="loading"
        :desktop-error="minCodexDesktopVersionError"
        :cli-error="minCodexCliVersionError"
      />

      <fieldset v-show="section !== 'access'" :disabled="disabled" class="m-0 grid min-w-0 gap-5 border-0 p-0" aria-label="基础设置">
        <template v-if="section === 'runtime'">
          <RotationStrategyCard
            v-model="form.rotationStrategy"
            v-model:smart-scheduling="form.smartScheduling"
            v-model:quota-reset-window-weights="form.quotaResetWindowWeights"
            :smart-defaults="smartSchedulingDefaults"
            :quota-reset-defaults="quotaResetWindowWeightsDefaults"
            :disabled="disabled"
            :options="rotationOptions"
          />
          <AccountAffinityCard
            v-model="form.openaiAccountAffinity"
            v-model:ttl-hours="openaiSessionAffinityTtlHoursValue"
            v-model:max-account-rotations="maxAccountRotationsValue"
            v-model:recovery-attempts="recoveryAttemptsValue"
            v-model:recovery-rotation-attempts="recoveryRotationAttemptsValue"
            v-model:api-key-session-reset-recovery="form.apiKeySessionResetRecovery"
            :disabled="disabled"
          />
          <ConcurrencyPolicyCard
            v-model:max-concurrent-per-account="maxConcurrentPerAccountValue"
            v-model:max-waiting-per-key="maxWaitingPerKeyValue"
            v-model:max-waiting-per-account="maxWaitingPerAccountValue"
            v-model:concurrency-wait-timeout-seconds="concurrencyWaitTimeoutSecondsValue"
            v-model:max-retry-after-seconds="maxRetryAfterSecondsValue"
            v-model:overload-wait-action="form.overloadWaitAction"
            v-model:overload-delays="form.overloadDelays"
            v-model:openai-guardian-reserved-concurrency="openaiGuardianReservedConcurrencyValue"
          />
          <AccountWarmupCard
            v-model:enabled="form.accountWarmupEnabled"
            v-model:cron="form.accountWarmupCron"
            v-model:model="form.accountWarmupModel"
          />
          <ResetCreditCard
            v-model="resetCreditLeadMinutesValue"
            v-model:max-weekly-remaining-percent="resetCreditMaxWeeklyRemainingPercentValue"
          />
          <RequestHistoryCard v-model="usageRetentionDaysValue" />
        </template>

        <SettingsErrorProtectionSection
          v-if="visited.has('protection')"
          v-show="section === 'protection'"
          v-model="form.accountErrorProtection"
          :disabled="disabled"
          :show-errors="protectionErrorsVisible"
        />

        <div v-if="visited.has('upstream')" v-show="section === 'upstream'" class="grid min-w-0 gap-5">
          <TokenRefreshCard v-model:refresh-margin-seconds="refreshMarginSecondsValue" v-model:refresh-concurrency="refreshConcurrencyValue" />
          <ClientProfileCard
            v-model="form.providerRequestProfiles"
            :active="section === 'upstream'"
            :disabled="disabled"
          />
          <RequestLocationCard
            v-model="form.requestLocation"
            v-model:enabled="form.requestLocationEnabled"
            :disabled="disabled"
            :detecting-location="detectingLocation"
            @detect-location="detectLocation"
          />
          <RequestCountryCard v-model="form.openaiRequestCountry" :disabled="disabled" />
          <OpenAiRoutingCard v-model="form.openaiRequestSettings" :disabled="disabled" />
          <OpenAiWebsocketPoolCard v-model="form.openaiWebsocketPool" :disabled="disabled" :errors="websocketPoolErrors" />
          <PromptRewriteCard v-model="form.promptRewriteRules" :disabled="disabled" />
          <PrivacyPolicyCard v-model="form.codexPrivacyPolicy" :disabled="disabled" />
          <GuardianReviewCard v-model="form.openaiOauthGuardianReviewModel" :disabled="disabled" />
          <ModelAliasesCard
            :mappings="mappings"
            :loading="loading"
            @add-mapping="addMapping"
            @update-mapping="updateMapping"
            @remove-mapping="removeMapping"
          />
        </div>
      </fieldset>
    </div>

    <SettingsAlertsSection v-if="visited.has('alerts')" v-show="section === 'alerts'" ref="alertsSection" class="mt-5" :active="section === 'alerts'" />
    <SettingsBackupSection v-if="visited.has('backup')" v-show="section === 'backup'" ref="backupSection" class="mt-5" :active="section === 'backup'" />
    <PricingSection v-if="visited.has('pricing')" v-show="section === 'pricing'" class="mt-5 min-h-0 flex-1" />
    <ZConfirmDialog
      v-model="showLeaveConfirm"
      title="有未保存的修改"
      description="离开后将丢失未保存的设置"
      confirm-text="放弃修改并离开"
      cancel-text="继续编辑"
      @confirm="confirmLeave()"
    />
  </div>
</template>
