<script setup lang="ts">
import type { AccountModelMappingRow } from '../utils/modelMappings'
import type { ApiKeyAccountForm } from '../utils/upstreamApiKey'

import type { Account, AccountGroupRef, AccountModelAccess } from '@/api'

import { ZButton, ZDialog, ZEmpty, ZFormItem, ZInput, ZSegmented, ZTextarea } from '@codex-proxy/ui'
import AccountPlanBadge from '@/components/account/AccountPlanBadge.vue'
import HelpPopover from '@/components/HelpPopover.vue'
import PlatformIconField from '@/components/PlatformIconField.vue'
import ProviderIconGroup from '@/components/ProviderIconGroup.vue'
import { isOpenAiApiKeyAccount, isOpenAiOAuthAccount, isXaiApiKeyAccount } from '../utils/upstreamApiKey'
import AccountApiKeyFields from './AccountApiKeyFields.vue'
import AccountIdentityCell from './AccountIdentityCell.vue'
import AccountModelMappingsField from './AccountModelMappingsField.vue'
import AccountSettingsFields from './AccountSettingsFields.vue'

defineProps<{
  account: Account | null
  groups: AccountGroupRef[]
  groupsLoading: boolean
  saving: boolean
  configurationLoading: boolean
  configurationReady: boolean
}>()

const emit = defineEmits<{
  save: []
  afterLeave: []
}>()

const open = defineModel<boolean>({ required: true })
const displayName = defineModel<string>('displayName', { required: true })
const fastMode = defineModel<Account['fastMode']>('fastMode', { required: true })
const apiKey = defineModel<ApiKeyAccountForm>('apiKey', { required: true })
const oauthTransport = defineModel<ApiKeyAccountForm['transport']>('oauthTransport', { required: true })
const transportOptions = [
  { label: 'WS', value: 'prefer_websocket' },
  { label: 'SSE', value: 'http' },
]
const notes = defineModel<string>('notes', { required: true })
const platformIcon = defineModel<string | null>('platformIcon', { required: true })
const enabled = defineModel<boolean>('enabled', { required: true })
const concurrencyLimit = defineModel<string>('concurrencyLimit', { required: true })
const modelAccess = defineModel<AccountModelAccess | undefined>('modelAccess', { required: true })
const modelMappings = defineModel<AccountModelMappingRow[]>('modelMappings', { required: true })
const weight = defineModel<string>('weight', { required: true })
const schedulingRole = defineModel<Account['schedulingRole']>('schedulingRole', { required: true })
const proxyMode = defineModel<string>('proxyMode', { required: true })
const proxyId = defineModel<string>('proxyId', { required: true })
const selectedGroupIds = defineModel<string[]>('selectedGroupIds', { required: true })
</script>

<template>
  <ZDialog
    v-model="open"
    title="编辑账号"
    width="42rem"
    :show-close="!saving"
    :close-on-click-modal="!saving" :close-on-press-escape="!saving" @closed="emit('afterLeave')"
  >
    <div v-if="account" class="grid gap-5">
      <div
        class="flex flex-wrap items-center justify-between gap-4 rounded-z bg-z-fill-quaternary px-4 py-3.5"
      >
        <AccountIdentityCell
          class="min-w-0 flex-1"
          :account="account"
          size="lg"
        />
        <div class="flex shrink-0 items-center gap-3">
          <AccountPlanBadge :authentication-kind="account.authenticationKind" :plan-type="account.planType" :plan-type-display="account.planTypeDisplay" size="sm" />
          <ProviderIconGroup
            :platform-icon="account.platformIcon"
            :provider="account.provider"
            :authentication-kind="account.authenticationKind"
          />
        </div>
      </div>

      <PlatformIconField v-model="platformIcon" :disabled="saving" />
      <ZFormItem label="显示名称">
        <ZInput v-model="displayName" aria-label="显示名称" placeholder="留空恢复默认显示" :disabled="saving" />
      </ZFormItem>

      <ZFormItem v-if="isOpenAiOAuthAccount(account)" label="上游传输方式">
        <p v-if="configurationLoading" role="status" class="m-0 text-z-sm text-z-text-secondary">
          正在读取上游设置…
        </p>
        <ZEmpty v-else-if="!configurationReady" title="传输方式读取失败" description="其他设置仍可保存" size="small" surface="none" role="alert" />
        <ZSegmented v-else v-model="oauthTransport" aria-label="上游传输方式" :options="transportOptions" :disabled="saving" />
      </ZFormItem>

      <section v-if="isOpenAiApiKeyAccount(account) || isXaiApiKeyAccount(account)" class="grid gap-4">
        <h3 class="m-0 text-z font-heavy text-z-text">
          上游连接
        </h3>
        <p v-if="configurationLoading" role="status" class="m-0 text-z-sm text-z-text-secondary">
          正在读取上游设置…
        </p>
        <ZEmpty v-else-if="!configurationReady" title="上游设置读取失败" description="请关闭后重试" size="small" surface="none" role="alert" />
        <AccountApiKeyFields v-else v-model="apiKey" :provider="account?.provider" editing :disabled="saving" />
      </section>

      <ZFormItem v-if="account.provider === 'openai'" label="快速模式">
        <template #label-extra>
          <HelpPopover
            label="快速模式说明"
            content="默认跟随客户端。关闭会将加速请求降为标准档。选择快速或超快速时，若模型支持该档位，账号设置会覆盖客户端选择"
          />
        </template>
        <ZSegmented
          v-model="fastMode"
          class="w-80 max-w-full"
          aria-label="快速模式"
          :options="[
            { label: '跟随客户端', value: 'default' },
            { label: '关闭', value: 'disabled' },
            { label: '快速', value: 'enabled' },
            { label: '超快速', value: 'ultrafast' },
          ]"
          :disabled="saving"
        />
      </ZFormItem>

      <AccountSettingsFields
        v-model:enabled="enabled"
        v-model:concurrency-limit="concurrencyLimit"
        v-model:weight="weight"
        v-model:scheduling-role="schedulingRole"
        v-model:model-access="modelAccess"
        v-model:selected-group-ids="selectedGroupIds"
        v-model:proxy-mode="proxyMode"
        v-model:proxy-id="proxyId"
        show-scheduling-role
        :groups="groups"
        :groups-loading="groupsLoading"
        :disabled="saving"
        :show-scheduling="false"
        :current-proxy-id="account.outboundProxyId"
        :endpoint="account.outboundProxyEndpoint"
        :account-id="account.id"
      >
        <template #model-mappings="{ models }">
          <AccountModelMappingsField v-model="modelMappings" :models="models" :disabled="saving" />
        </template>
      </AccountSettingsFields>

      <ZFormItem label="备注">
        <ZTextarea
          v-model="notes"
          :rows="3"
          :maxlength="500"
          placeholder="最多 500 字，留空可清除备注"
          :disabled="saving"
        />
      </ZFormItem>
    </div>

    <template #footer>
      <ZButton :disabled="saving" @click="open = false">
        取消
      </ZButton>
      <ZButton
        type="primary"
        :loading="saving"
        :disabled="!account || groupsLoading || ((isOpenAiApiKeyAccount(account) || isXaiApiKeyAccount(account)) && !configurationReady)"
        @click="emit('save')"
      >
        保存更改
      </ZButton>
    </template>
  </ZDialog>
</template>
