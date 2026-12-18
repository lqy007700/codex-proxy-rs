import type { Ref } from 'vue'
import type { Account, UsageListRecord } from '@/api'
import type { AffinityOperation, AffinitySession, BindingDirective } from '@/api/modules/affinity'
import { computed, shallowRef, watch } from 'vue'
import { getAccounts } from '@/api'
import { applyAffinity, getAffinitySessions, getPermanentAffinity, previewAffinity } from '@/api/modules/affinity'
import { usageAccountText } from '@/components/usage/shared/presenter'
import { useAsyncAction } from '@/composables/useAsyncAction'
import { useRequestState } from '@/composables/useRequestState'
import { accountIdentityLabel } from '@/utils/accountIdentity'
import { affinityTargetDisabled, tokenKey } from '@/utils/affinity'
import { notification } from '@/utils/notification'
import { errorMessage, generateRequestId } from '@/utils/operation'

type KeyTargetAction = 'target' | 'clear'

export function useUsageAffinity(record: Readonly<Ref<UsageListRecord | null>>, open: Ref<boolean>) {
  const binding = shallowRef<AffinitySession | null>(null)
  const permanentlyBound = shallowRef(false)
  const accounts = shallowRef<Account[]>([])
  const targetAccount = shallowRef<string>()
  const action = shallowRef<KeyTargetAction>('target')
  const operation = shallowRef<AffinityOperation | null>(null)
  const saveError = shallowRef('')
  const bindingQuery = useRequestState()
  const accountQuery = useRequestState()
  const mutation = useAsyncAction({
    onError: cause => saveError.value = errorMessage(cause),
  })
  const result = computed(() => binding.value && operation.value
    ? operation.value.results[`${binding.value.provider}:${binding.value.reference}`]
    : undefined)
  const rejected = computed(() => operation.value?.plan.items.some(item => item.rejection)
    || (result.value?.auditRecorded && ['conflict', 'rejected'].includes(result.value.status)))
  const accountOptions = computed(() => accounts.value.map(account => ({
    label: accountIdentityLabel(account),
    value: account.id,
    disabled: affinityTargetDisabled(account),
  })))
  const canSave = computed(() => !permanentlyBound.value && binding.value !== null
    && !rejected.value
    && !bindingQuery.loading.value
    && !accountQuery.loading.value
    && !mutation.loading.value
    && (action.value !== 'target' || !!targetAccount.value))
  const canCancelTarget = computed(() => !permanentlyBound.value && binding.value !== null
    && (binding.value.manualTarget === true || binding.value.directive !== null))
  const directive = computed<BindingDirective>(() => action.value === 'target'
    ? { action: 'target', accountId: targetAccount.value ?? '' }
    : { action: 'clear' })
  const title = computed(() => binding.value?.manualTarget ? '更改 Key 指定账号' : '指定 Key 账号')
  const currentLabel = computed(() => {
    const current = binding.value
    if (permanentlyBound.value)
      return '已永久绑定，请前往账号亲和管理'
    if (!current)
      return ''
    if (current.directive) {
      return current.directive.action === 'target'
        ? `待指定 ${accountLabel(current.directive.accountId)}`
        : '待执行调整'
    }
    if (current.manualTarget)
      return `手动指定 ${accountLabel(current.accountId)}`
    return '自动调度'
  })

  function accountLabel(id: string) {
    const account = accounts.value.find(account => account.id === id)
    if (account)
      return accountIdentityLabel(account)
    return record.value?.accountId === id
      ? usageAccountText(record.value)
      : id
  }

  async function loadAccounts(search = '') {
    const provider = binding.value?.provider
    if (!open.value || !provider)
      return
    const requestId = accountQuery.start()
    try {
      const page = await getAccounts({
        page: 1,
        pageSize: 50,
        provider,
        search: search.trim() || undefined,
      }, { signal: accountQuery.signal, silent: true })
      if (accountQuery.isCurrent(requestId))
        accounts.value = page.items.filter(account => account.schedulingRole !== 'fallback')
    }
    catch (cause) { accountQuery.fail(requestId, cause) }
    finally { accountQuery.finish(requestId) }
  }

  async function loadBinding() {
    if (!open.value || mutation.loading.value)
      return
    binding.value = null
    permanentlyBound.value = false
    accounts.value = []
    targetAccount.value = undefined
    operation.value = null
    action.value = 'target'
    saveError.value = ''
    accountQuery.invalidate()
    const requestId = bindingQuery.start()
    const caller = record.value?.callerIdentity
    const provider = record.value?.provider
    try {
      if (caller?.mode !== 'newApi' || !provider)
        return
      const permanent = await getPermanentAffinity({ signal: bindingQuery.signal, silent: true })
      if (!bindingQuery.isCurrent(requestId))
        return
      permanentlyBound.value = provider === 'openai' && permanent.items.some(item => tokenKey(item.identity) === tokenKey(caller))
      let cursor: string | undefined
      const seen = new Set<string>()
      do {
        if (cursor) {
          if (seen.has(cursor))
            return
          seen.add(cursor)
        }
        // 以稳定调用方身份定位 Key 管理记录，历史请求及临时分流账号不能缩小该范围
        const page = await getAffinitySessions({
          bindingScope: 'token',
          mode: 'newApi',
          sourceId: caller.sourceId,
          userId: caller.userId,
          tokenId: caller.tokenId,
          provider,
          cursor,
        }, { signal: bindingQuery.signal, silent: true })
        if (!bindingQuery.isCurrent(requestId))
          return
        if (page.items[0]) {
          binding.value = page.items[0]
          void loadAccounts()
          return
        }
        cursor = page.nextCursor ?? undefined
      } while (cursor)
    }
    catch (cause) { bindingQuery.fail(requestId, cause) }
    finally { bindingQuery.finish(requestId) }
  }

  async function save() {
    const session = binding.value
    if (!canSave.value || !session)
      return
    saveError.value = ''
    await mutation.run(async () => {
      if (!operation.value) {
        operation.value = await previewAffinity({
          operationId: generateRequestId(),
          directive: directive.value,
          selection: [
            { provider: session.provider, reference: session.reference, revision: session.revision },
          ],
        })
      }
      const rejection = operation.value.plan.items.find(item => item.rejection)?.rejection
      if (rejection) {
        saveError.value = rejection
        return
      }
      // 结果未知或审计待补写时复用原操作，避免重新预览覆盖已经生效的指令
      operation.value = await applyAffinity({ operationId: operation.value.plan.operationId })
      const applied = result.value
      if (applied?.status === 'applied' && applied.auditRecorded) {
        notification.success({
          message: operation.value.plan.directive.action === 'clear'
            ? '已取消指定，新请求恢复自动调度，已有会话保持当前绑定，本轮切换规则暂停'
            : '已指定，后续符合条件的新请求优先使用该账号，本轮切换规则暂停',
        })
        open.value = false
        return
      }
      saveError.value = applied?.status === 'applied'
        ? '调整已保存，操作记录待补写，请重试保存'
        : `${applied?.message || '未收到操作结果，请重试保存'}${applied && !applied.auditRecorded
          ? '（操作记录待补写，请重试保存）'
          : ''}`
    })
  }

  function setAction(next: KeyTargetAction) {
    if (mutation.loading.value || operation.value)
      return
    action.value = next
    if (next !== 'target')
      targetAccount.value = undefined
    operation.value = null
    saveError.value = ''
  }

  watch([
    open,
    () => record.value?.id,
  ], ([visible]) => {
    if (visible) {
      void loadBinding()
    }
    else {
      bindingQuery.invalidate({ resetLoading: false })
      accountQuery.invalidate({ resetLoading: false })
    }
  }, { immediate: true, flush: 'sync' })

  return {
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
    loading: bindingQuery.loading,
    error: bindingQuery.error,
    accountsLoading: accountQuery.loading,
    accountsError: accountQuery.error,
    saving: mutation.loading,
    loadBinding,
    loadAccounts,
    save,
    setAction,
  }
}
