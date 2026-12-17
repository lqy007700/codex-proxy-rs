<script setup lang="ts">
import type { UsageListRecord } from '@/api'
import { ZButton, ZDialog, ZFormItem, ZSelect } from '@codex-proxy/ui'
import { toRef } from 'vue'
import { keyAffinityHint } from '@/utils/affinity'
import { useUsageAffinity } from '../composables/useUsageAffinity'

const props = defineProps<{ record: UsageListRecord | null }>()
const open = defineModel<boolean>({ default: false })
const {
  binding,
  targetAccount,
  action,
  operation,
  saveError,
  rejected,
  accountOptions,
  canSave,
  canCancelTarget,
  title,
  currentLabel,
  accountLabel,
  loading,
  error,
  accountsLoading,
  accountsError,
  saving,
  loadBinding,
  loadAccounts,
  save,
  setAction,
} = useUsageAffinity(toRef(props, 'record'), open)
</script>

<template>
  <ZDialog
    v-model="open"
    :title="title"
    width="32rem"
    :show-close="!saving"
    :close-on-click-modal="!saving"
    :close-on-press-escape="!saving"
  >
    <p v-if="loading" class="m-0 text-z-sm text-z-text-secondary" role="status">
      正在加载此 Key 的指定状态
    </p>
    <div v-else-if="error" class="grid gap-3">
      <p class="m-0 text-z-sm text-z-error-text" role="alert">
        {{ error }}
      </p>
      <ZButton class="justify-self-start" @click="loadBinding">
        重新加载
      </ZButton>
    </div>
    <template v-else-if="binding">
      <dl class="mt-0 mb-4 grid gap-3 text-z-sm">
        <div class="grid grid-cols-[5rem_minmax(0,1fr)] gap-3">
          <dt class="text-z-text-secondary">
            上游 Key
          </dt>
          <dd class="m-0 wrap-anywhere text-z-text">
            {{ record?.callerTokenName || (record?.callerIdentity?.mode === 'newApi' ? record.callerIdentity.tokenId : '—') }}
          </dd>
        </div>
        <div class="grid grid-cols-[5rem_minmax(0,1fr)] gap-3">
          <dt class="text-z-text-secondary">
            当前状态
          </dt>
          <dd class="m-0 wrap-anywhere text-z-text">
            {{ currentLabel }}
          </dd>
        </div>
      </dl>
      <p v-if="binding.directive" class="mb-4 text-z-sm text-z-text-secondary" role="status">
        存在待执行调整，保存后会更新指定状态
      </p>
      <div v-if="canCancelTarget && !operation" class="mb-4 flex flex-wrap gap-2">
        <ZButton size="small" :type="action === 'target' ? 'primary' : 'default'" :disabled="saving" @click="setAction('target')">
          指定账号
        </ZButton>
        <ZButton size="small" :type="action === 'clear' ? 'primary' : 'default'" :disabled="saving" @click="setAction('clear')">
          取消指定
        </ZButton>
      </div>
      <ZFormItem v-if="action === 'target'" label="目标账号" required>
        <ZSelect
          v-model="targetAccount"
          class="w-full"
          aria-label="目标账号"
          placeholder="搜索账号名称、邮箱或 ID"
          filterable
          remote
          :loading="accountsLoading"
          :disabled="saving || !!operation"
          :options="accountOptions"
          @query-change="loadAccounts"
        />
        <div v-if="accountsError" class="mt-2 flex items-center gap-2 text-z-xs text-z-error-text" role="alert">
          {{ accountsError }}
          <ZButton size="small" :disabled="saving || !!operation" @click="loadAccounts()">
            重试
          </ZButton>
        </div>
      </ZFormItem>
      <p class="mt-1 mb-0 text-z-sm text-z-text-secondary">
        {{ keyAffinityHint(action === 'clear') }}
      </p>
      <p v-if="operation" class="mt-2 mb-0 text-z-sm text-z-text-secondary" role="status">
        当前操作：{{ operation.plan.directive.action === 'target' ? `指定 ${accountLabel(operation.plan.directive.accountId ?? '')}` : operation.plan.directive.action === 'reassign' ? '系统重选其他账号' : '取消指定' }}
      </p>
      <p v-if="saveError" class="mb-0 text-z-sm wrap-anywhere text-z-error-text" role="alert">
        {{ saveError }}
      </p>
    </template>
    <div v-else class="grid gap-3">
      <p class="m-0 text-z-sm text-z-text-secondary" role="status">
        此 Key 暂无管理记录，记录可能尚未建立或已过期
      </p>
      <ZButton class="justify-self-start" @click="loadBinding">
        重新加载
      </ZButton>
    </div>
    <template #footer>
      <ZButton :disabled="saving" @click="open = false">
        取消
      </ZButton>
      <ZButton v-if="rejected || (saveError && !operation)" :disabled="saving" @click="loadBinding">
        重新加载
      </ZButton>
      <ZButton v-else-if="binding" type="primary" :disabled="!canSave" :loading="saving" @click="save">
        {{ operation ? '重试保存' : action === 'clear' ? '确认取消指定' : '保存指定' }}
      </ZButton>
    </template>
  </ZDialog>
</template>
