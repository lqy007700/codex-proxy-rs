import type { AccountModelMappingRow } from '../utils/modelMappings'
import type { Account, AccountModelAccess, ApiKeyConfiguration } from '@/api'

import { ref, shallowRef, watch } from 'vue'
import { getAccountDetail, updateAccount } from '@/api'
import { useAsyncAction } from '@/composables/useAsyncAction'
import { useRequestState } from '@/composables/useRequestState'
import { notification as ZNotification } from '@/utils/notification'
import { accountModelAccessError } from '../utils/modelAccess'
import { accountModelMappingsError } from '../utils/modelMappings'
import { concurrencyLimitInput, parseAccountSchedulingForm } from '../utils/schedulingForm'
import { apiKeyAccountError, emptyApiKeyAccountForm, isOpenAiApiKeyAccount, isOpenAiOAuthAccount, isXaiApiKeyAccount, parseApiKeyConfiguration } from '../utils/upstreamApiKey'

export function useAccountEditor(options: {
  reloadAccounts: () => Promise<unknown>
  reloadGroups: () => Promise<unknown>
}) {
  const showEditModal = shallowRef(false)
  // 保存后列表可能因筛选移除该账号，编辑窗口的退场仍需保留原账号内容。
  const editingAccount = shallowRef<Account | null>(null)
  const displayName = shallowRef('')
  const fastMode = shallowRef<Account['fastMode']>('default')
  const notes = shallowRef('')
  const platformIcon = shallowRef<string | null>(null)
  const schedulingEnabled = shallowRef(true)
  const concurrencyLimit = shallowRef('')
  const schedulingRole = shallowRef<Account['schedulingRole']>('regular')
  const weight = shallowRef('1')
  const modelAccess = ref<AccountModelAccess | undefined>()
  const modelMappings = ref<AccountModelMappingRow[]>([])
  const proxyMode = shallowRef('preserve')
  const proxyId = shallowRef('')
  const selectedGroupIds = ref<string[]>([])
  const saveAction = useAsyncAction()
  const saving = saveAction.loading
  const apiKey = ref(emptyApiKeyAccountForm())
  const configurationRequest = useRequestState()
  const configurationLoading = configurationRequest.loading
  const configurationReady = shallowRef(false)
  const savedConfiguration = shallowRef<ApiKeyConfiguration>()
  const oauthTransport = shallowRef<ApiKeyConfiguration['transport']>('prefer_websocket')
  const savedOAuthTransport = shallowRef<ApiKeyConfiguration['transport']>('prefer_websocket')

  async function loadConfiguration(accountId: string) {
    const requestId = configurationRequest.start()
    try {
      const detail = await getAccountDetail({ accountId }, { signal: configurationRequest.signal })
      if (!configurationRequest.isCurrent(requestId))
        return
      if (isOpenAiOAuthAccount(detail.account)) {
        const transport = detail.credentialConfiguration?.transport
        if (transport !== 'http' && transport !== 'prefer_websocket')
          throw new Error('该账号没有 OAuth 上游设置')
        oauthTransport.value = transport
        savedOAuthTransport.value = transport
        configurationReady.value = true
        return
      }
      const configuration = parseApiKeyConfiguration(detail.credentialConfiguration)
      if (!configuration)
        throw new Error('该账号没有 API Key 上游设置')
      apiKey.value = {
        ...emptyApiKeyAccountForm(),
        ...configuration,
      }
      savedConfiguration.value = configuration
      configurationReady.value = true
    }
    catch (error) {
      configurationRequest.fail(requestId, error)
    }
    finally {
      configurationRequest.finish(requestId)
    }
  }

  function open(account: Account) {
    configurationRequest.invalidate()
    editingAccount.value = account
    displayName.value = account.displayName ?? ''
    fastMode.value = account.fastMode ?? 'default'
    notes.value = account.notes ?? ''
    platformIcon.value = account.platformIcon ?? null
    proxyMode.value = 'preserve'
    proxyId.value = ''
    schedulingRole.value = account.schedulingRole
    schedulingEnabled.value = account.enabled
    concurrencyLimit.value = concurrencyLimitInput(account.concurrencyLimit)
    weight.value = String(account.weight)
    modelAccess.value = {
      ...account.modelAccess,
      models: [...account.modelAccess.models],
    }
    modelMappings.value = Object.entries(account.modelMappings ?? {}).map(([requestedModel, upstreamModel]) => ({ requestedModel, upstreamModel }))
    selectedGroupIds.value = account.groups.map(group => group.id)
    apiKey.value = emptyApiKeyAccountForm()
    oauthTransport.value = 'prefer_websocket'
    savedOAuthTransport.value = 'prefer_websocket'
    savedConfiguration.value = undefined
    configurationReady.value = false
    showEditModal.value = true
    if (isOpenAiApiKeyAccount(account) || isXaiApiKeyAccount(account) || isOpenAiOAuthAccount(account))
      void loadConfiguration(account.id)
  }

  async function save() {
    const account = editingAccount.value
    if (!account || saving.value)
      return
    const isApiKey = isOpenAiApiKeyAccount(account) || isXaiApiKeyAccount(account)
    const isOAuth = isOpenAiOAuthAccount(account)
    if (isApiKey && !configurationReady.value)
      return
    if (isApiKey) {
      const error = apiKeyAccountError(apiKey.value, true)
      if (error) {
        ZNotification.warning({ message: error })
        return
      }
    }
    const modelError = accountModelAccessError(modelAccess.value) ?? accountModelMappingsError(modelMappings.value)
    if (modelError) {
      ZNotification.warning({ message: modelError })
      return
    }
    const scheduling = parseAccountSchedulingForm(concurrencyLimit.value, weight.value)
    if (proxyMode.value === 'proxy' && !proxyId.value.trim()) {
      ZNotification.warning({ message: '请选择已通过测试的代理' })
      return
    }
    if (!scheduling.valid) {
      ZNotification.warning({ message: scheduling.message })
      return
    }

    await saveAction.run(async () => {
      const name = displayName.value.trim()
      const nameChanged = name !== (account.displayName ?? '')
      const mappings = Object.fromEntries(modelMappings.value.map(row => [row.requestedModel, row.upstreamModel]))
      const originalMappings = account.modelMappings ?? {}
      const mappingsChanged = Object.keys(mappings).length !== Object.keys(originalMappings).length
        || Object.entries(mappings).some(([source, target]) => originalMappings[source] !== target)
      const settings = {
        accountId: account.id,
        platformIcon: platformIcon.value === (account.platformIcon ?? null)
          ? undefined
          : platformIcon.value,
        displayName: nameChanged ? name : undefined,
        fastMode: account.provider === 'openai' && fastMode.value !== (account.fastMode ?? 'default')
          ? fastMode.value
          : undefined,
        notes: notes.value,
        outboundProxyId: proxyMode.value === 'preserve'
          ? undefined
          : proxyMode.value === 'direct'
            ? ''
            : proxyId.value.trim(),
        enabled: schedulingEnabled.value,
        schedulingRole: schedulingRole.value,
        concurrencyLimit: scheduling.values.concurrencyLimit,
        weight: scheduling.values.weight,
        modelAccess: modelAccess.value,
        modelMappings: mappingsChanged ? mappings : undefined,
        groupIds: [
          ...new Set(selectedGroupIds.value),
        ],
      }
      const connectionChanged = isApiKey && (
        apiKey.value.apiKey !== ''
        || apiKey.value.base_url.trim() !== savedConfiguration.value?.base_url
        || apiKey.value.protocol !== savedConfiguration.value?.protocol
        || apiKey.value.transport !== savedConfiguration.value?.transport
      )
      await updateAccount({
        ...settings,
        connection: connectionChanged
          ? {
              baseUrl: apiKey.value.base_url.trim(),
              protocol: apiKey.value.protocol,
              transport: apiKey.value.transport,
              apiKey: apiKey.value.apiKey || undefined,
            }
          : isOAuth && configurationReady.value && oauthTransport.value !== savedOAuthTransport.value
            ? { transport: oauthTransport.value }
            : undefined,
      })
      showEditModal.value = false
      ZNotification.success({ message: '账号已更新' })
      void Promise.allSettled([
        options.reloadAccounts(),
        options.reloadGroups(),
      ])
    })
  }

  watch(showEditModal, (open) => {
    if (!open)
      configurationRequest.invalidate({ resetLoading: false })
  })

  function clearCredentials() {
    configurationRequest.invalidate()
    apiKey.value = emptyApiKeyAccountForm()
    savedConfiguration.value = undefined
  }

  return {
    apiKey,
    oauthTransport,
    configurationLoading,
    configurationReady,
    showEditModal,
    editingAccount,
    displayName,
    fastMode,
    notes,
    platformIcon,
    schedulingEnabled,
    schedulingRole,
    concurrencyLimit,
    weight,
    modelAccess,
    modelMappings,
    proxyMode,
    proxyId,
    selectedGroupIds,
    saving,
    open,
    save,
    clearCredentials,
  }
}
