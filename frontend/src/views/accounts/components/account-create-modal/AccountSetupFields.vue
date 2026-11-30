<script setup lang="ts">
import type { AccountCreateForm } from '../../utils/accountCreate'
import type { AccountGroupRef } from '@/api'
import { ZFormItem, ZTextarea } from '@codex-proxy/ui'
import PlatformIconField from '@/components/PlatformIconField.vue'
import AccountSettingsFields from '../AccountSettingsFields.vue'
import AccountProviderChooser from './AccountProviderChooser.vue'

defineProps<{
  groups: AccountGroupRef[]
  groupsLoading: boolean
  disabled: boolean
  proxyError?: string
}>()
const form = defineModel<AccountCreateForm>({ required: true })
</script>

<template>
  <div class="grid gap-6">
    <fieldset class="m-0 min-w-0 border-0 p-0">
      <legend class="mb-3 p-0 text-z font-medium text-z-text-secondary">
        账号平台
      </legend>
      <AccountProviderChooser v-model="form.source" :disabled="disabled" />
    </fieldset>
    <PlatformIconField v-model="form.platformIcon" :disabled="disabled" />
    <AccountSettingsFields
      v-model:enabled="form.enabled"
      v-model:concurrency-limit="form.concurrencyLimit"
      v-model:weight="form.weight"
      v-model:model-access="form.modelAccess"
      v-model:selected-group-ids="form.groupIds"
      v-model:proxy-mode="form.proxyMode"
      v-model:proxy-id="form.proxyId"
      preserve-model-access
      :groups="groups"
      :groups-loading="groupsLoading"
      :preserve-proxy="false"
      :disabled="disabled"
      :proxy-error="proxyError"
    />
    <ZFormItem label="备注">
      <ZTextarea
        v-model="form.notes"
        :rows="3"
        :maxlength="500"
        placeholder="最多 500 字，可不填"
        :disabled="disabled"
      />
    </ZFormItem>
  </div>
</template>
