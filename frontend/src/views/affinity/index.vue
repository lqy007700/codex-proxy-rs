<script setup lang="ts">
import type { Account } from '@/api'
import type { AffinityFilters, AffinityOperation, AffinityPage, AffinitySession, BindingDirective, IdentitySource, NewApiTokenIdentity, PermanentAffinity } from '@/api/modules/affinity'
import { defineTableColumns, ZButton, ZCard, ZConfirmDialog, ZDialog, ZFormItem, ZInput, ZSegmented, ZSelect, ZSwitch, ZTable, ZTag } from '@codex-proxy/ui'
import { ChevronDown } from '@lucide/vue'
import { computed, nextTick, onMounted, reactive, ref, shallowRef, useTemplateRef, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { getAccounts } from '@/api'
import { applyAffinity, getAffinityOperations, getAffinitySessions, getIdentitySources, getPermanentAffinity, previewAffinity, saveIdentitySource, savePermanentAffinity } from '@/api/modules/affinity'
import AppPageHeader from '@/components/AppPageHeader.vue'
import { useAsyncAction } from '@/composables/useAsyncAction'
import { useRequestState } from '@/composables/useRequestState'
import { accountIdentityLabel } from '@/utils/accountIdentity'
import { affinityTargetDisabled, keyAffinityHint, tokenKey } from '@/utils/affinity'
import { generateRequestId } from '@/utils/operation'
import NewApiRuleDialog from './components/NewApiRuleDialog.vue'

const route = useRoute()
const router = useRouter()
const view = ref('tokens')
const tabs = [
  { label: '按 K 查看', value: 'tokens' },
  { label: '按账号查看', value: 'accounts' },
  { label: '永久绑定', value: 'permanent' },
]
const managementViews = [
  { label: '操作记录', value: 'operations' },
  { label: '身份来源', value: 'sources' },
]
const views = [
  ...tabs,
  ...managementViews,
]
const filters = reactive<AffinityFilters>({})
const sessions = shallowRef<AffinitySession[]>([])
const sessionWindows = shallowRef<AffinitySession[]>([])
const sources = shallowRef<IdentitySource[]>([])
const sourceNames = computed(() => new Map(sources.value.map(item => [item.id, item.name])))
const operations = shallowRef<AffinityOperation[]>([])
const mutation = useAsyncAction()
const operationSelection = shallowRef<AffinitySession[]>([])
const permanentBindings = shallowRef<PermanentAffinity[]>([])
const permanentSearch = ref('')
const filteredPermanentBindings = computed(() => {
  const term = permanentSearch.value.trim().toLowerCase()
  return permanentBindings.value.filter(item => [
    item.identity.sourceId,
    sourceNames.value.get(item.identity.sourceId),
    item.identity.userId,
    item.identity.tokenId,
    item.clientKeyId,
    item.accountId,
    item.accountName,
  ].some(value => value?.toLowerCase().includes(term)))
})
const permanent = ref(false)
const showPermanent = ref(false)
const confirmRemoval = ref(false)
const permanentDraft = reactive({
  sourceId: '',
  userId: '',
  tokenId: '',
  clientKeyId: '',
  accountId: '',
})
const editingPermanent = shallowRef<PermanentAffinity | null>(null)
const permanentColumns = defineTableColumns<PermanentAffinity>([
  {
    key: 'identity',
    label: '来源 / 用户 / Token',
    kind: 'custom',
    size: '3xl',
  },
  {
    key: 'account',
    label: '固定账号',
    kind: 'custom',
    size: 'xl',
  },
  {
    key: 'clientKeyId',
    label: 'CPR Key',
    kind: 'text',
    size: 'xl',
  },
  { key: 'updatedAtDisplay', label: '更新时间', kind: 'datetime' },
  {
    key: 'actions',
    label: '操作',
    kind: 'actions',
    size: 'lg',
  },
])
const permanentByToken = computed(() => new Map(permanentBindings.value.map(item => [
  tokenKey(item.identity),
  item,
])))
function permanentFor(session: AffinitySession) {
  const caller = session.observation.caller
  return caller.mode === 'newApi' && session.provider === 'openai'
    ? permanentByToken.value.get(tokenKey(caller))
    : undefined
}
function isRecentSpillover(session: AffinitySession) {
  const fixed = permanentFor(session)
  // 保存前的最近请求不代表新配置已分流
  return fixed && fixed.accountId !== session.observation.actualAccountId && Date.parse(session.lastAdmissionAt) >= Date.parse(fixed.updatedAt)
}
function editPermanent(item?: PermanentAffinity) {
  editingPermanent.value = item ?? null
  Object.assign(permanentDraft, item
    ? { ...item.identity, clientKeyId: item.clientKeyId ?? '', accountId: item.accountId }
    : {
        sourceId: '',
        userId: '',
        tokenId: '',
        clientKeyId: '',
        accountId: '',
      })
  showPermanent.value = true
}
async function savePermanent(remove = false) {
  const identity = {
    sourceId: permanentDraft.sourceId.trim(),
    userId: permanentDraft.userId.trim(),
    tokenId: permanentDraft.tokenId.trim(),
  }
  if (!Object.values(identity).every(Boolean) || (!remove && (!permanentDraft.accountId || !permanentDraft.clientKeyId.trim())))
    return
  await mutation.run(async () => {
    await savePermanentAffinity({
      identity,
      clientKeyId: permanentDraft.clientKeyId.trim() || null,
      accountId: remove ? null : permanentDraft.accountId,
      expectedAccountId: editingPermanent.value?.accountId ?? null,
    })
    confirmRemoval.value = false
    showPermanent.value = false
    await load()
  })
}
const nextCursor = shallowRef<string | null>(null)
const cursor = shallowRef<string | undefined>()
const previousCursors = ref<(string | undefined)[]>([])
const query = useRequestState()
const { loading, error } = query
const { loading: saving } = mutation
const operation = shallowRef<AffinityOperation | null>(null)
const showOperation = ref(false)
const operationDialog = useTemplateRef<InstanceType<typeof ZDialog>>('operationDialog')
const action = ref<BindingDirective['action']>('target')
const targetAccount = ref<string>()
const targetAccounts = shallowRef<Account[]>([])
const accountNames = shallowRef(new Map<string, string>())
const accountCatalog = shallowRef<Account[]>([])
const accountNamesQuery = useRequestState()
const accountQuery = useRequestState()
const { loading: accountsLoading, error: accountsError } = accountQuery
const source = reactive<IdentitySource>({ id: '', name: '', enabled: true })
const showSource = ref(false)
const showRule = ref(false)
const ruleMode = ref<'default' | 'token' | 'lookup'>('default')
const ruleIdentity = shallowRef<NewApiTokenIdentity | null>(null)
const ruleClientKeyId = ref<string | null>(null)
const ruleLabel = ref('')
const showSessions = ref(false)
const sessionDetailRow = shallowRef<AffinitySession | null>(null)
interface SessionGroupStats {
  total: number
  active: number
  distribution: { accountId: string, label: string, count: number }[]
}
interface AccountAffinityRow {
  account: Account
  targeted: AffinitySession[]
  sessions: AffinitySession[]
}
const expandedAccountIds = ref(new Set<string>())
const accountRows = computed(() => {
  // 指定目标和当前会话归属分别统计，指定变更不会立即迁移已有会话
  const rows = new Map<string, AccountAffinityRow>()
  for (const account of accountCatalog.value) {
    if (account.schedulingRole !== 'fallback')
      rows.set(account.id, { account, targeted: [], sessions: [] })
  }
  for (const session of sessionWindows.value)
    rows.get(session.accountId)?.sessions.push(session)
  for (const token of sessions.value) {
    const fixed = permanentFor(token)
    if (fixed)
      rows.get(fixed.accountId)?.targeted.push(token)
    else if (token.manualTarget)
      rows.get(token.accountId)?.targeted.push(token)
    else if (token.directive?.action === 'target')
      rows.get(token.directive.accountId)?.targeted.push(token)
  }
  return [
    ...rows.values(),
  ]
})
function callerGroupKey(session: AffinitySession) {
  const caller = session.observation.caller
  return caller.mode === 'newApi'
    ? `newApi:${caller.sourceId}:${caller.userId}:${caller.tokenId}:${session.provider}`
    : ''
}
const sessionStats = computed(() => {
  const stats = new Map<string, SessionGroupStats>()
  for (const session of sessionWindows.value) {
    const group = callerGroupKey(session)
    if (!group)
      continue
    const current = stats.get(group) ?? { total: 0, active: 0, distribution: [] }
    current.total += 1
    if (session.active)
      current.active += 1
    const account = current.distribution.find(item => item.accountId === session.accountId)
    if (account) {
      account.count += 1
    }
    else {
      current.distribution.push({
        accountId: session.accountId,
        label: accountLabel(session.accountId),
        count: 1,
      })
    }
    stats.set(group, current)
  }
  for (const current of stats.values())
    current.distribution.sort((left, right) => right.count - left.count || left.label.localeCompare(right.label))
  return stats
})
function statsFor(session: AffinitySession) {
  return sessionStats.value.get(callerGroupKey(session)) ?? { total: 0, active: 0, distribution: [] }
}
function sessionsFor(session: AffinitySession) {
  return sessionWindows.value
    .filter(item => callerGroupKey(item) === callerGroupKey(session))
    .sort((left, right) => right.lastAdmissionAt.localeCompare(left.lastAdmissionAt))
}
function accountSessionKeys(row: AccountAffinityRow) {
  const counts = new Map<string, { label: string, count: number }>()
  for (const session of row.sessions) {
    const group = callerGroupKey(session)
    const current = counts.get(group)
    if (current)
      current.count += 1
    else
      counts.set(group, { label: `${tokenLabel(session)} · ${session.provider}`, count: 1 })
  }
  return [
    ...counts.values(),
  ]
}
function distributionText(distribution: SessionGroupStats['distribution']) {
  return distribution.map(item => `${item.label} × ${item.count}`).join('、')
}
function maskedReference(reference: string) {
  return reference.length <= 8
    ? `${reference.slice(0, 2)}…`
    : `${reference.slice(0, 6)}…${reference.slice(-4)}`
}
function canManageSession(session: AffinitySession) {
  return !permanentFor(session) && session.observation.bindingScope === 'session' && session.observation.caller.mode === 'newApi'
}
function canCancelTarget(session: AffinitySession) {
  return !permanentFor(session) && session.observation.bindingScope === 'token'
    && session.observation.caller.mode === 'newApi'
    && (session.manualTarget === true || session.directive !== null)
}
function clearKeyActionLabel(session: AffinitySession) {
  if (session.manualTarget)
    return '取消指定'
  return session.directive ? '清除待执行' : '取消指定'
}
const tokenOperation = computed(() => operation.value
  ? operation.value.plan.items.every(item => item.session.observation.bindingScope === 'token')
  : operationSelection.value.every(session => session.observation.bindingScope === 'token'))
const hasResults = computed(() => operation.value !== null && Object.keys(operation.value.results).length > 0)
const canApply = computed(() => {
  const current = operation.value
  return current !== null && current.plan.items.some((item) => {
    const result = current.results[key(item.session)]
    return result
      ? result.status === 'failed' || !result.auditRecorded
      : !item.rejection
  })
})
const canPreview = computed(() => operationSelection.value.length > 0 && !saving.value && (action.value !== 'target' || targetAccount.value?.trim()))
const operationTitle = computed(() => {
  if (hasResults.value)
    return '调整结果'
  if (operation.value)
    return '确认调整'
  if (action.value === 'reassign')
    return tokenOperation.value ? '自动换一个账号' : '排除原账号重选'
  if (action.value === 'clear') {
    return tokenOperation.value
      ? operationSelection.value.every(session => !session.manualTarget && session.directive)
        ? '清除待执行调整'
        : '取消 Key 指定'
      : '清除会话指令'
  }
  if (tokenOperation.value) {
    return operationSelection.value.some(session => session.manualTarget || session.directive)
      ? '更改指定账号'
      : '指定 Key 账号'
  }
  return '指定会话账号'
})
const selectedDirective = computed<BindingDirective>(() => action.value === 'target'
  ? { action: 'target', accountId: targetAccount.value?.trim() ?? '' }
  : { action: action.value })
const operationHint = computed(() => {
  const directive = operation.value?.plan.directive ?? selectedDirective.value
  if (permanent.value && !operation.value)
    return '该 Key 的所有会话共用固定账号，不受亲和有效期和切换规则影响'
  if (tokenOperation.value && directive.action !== 'reassign')
    return keyAffinityHint(directive.action === 'clear')
  if (directive.action === 'clear')
    return '下次可换号时重新选择账号'
  if (directive.action === 'reassign') {
    return tokenOperation.value
      ? '仅对后续安全新链生效，已有会话不会批量改写'
      : '排除当前账号重选，其他会话不变'
  }
  return '仅调整该会话，下次可换号时生效，原生续接仍使用原账号，Key 切换规则优先'
})
function operationResultText(current: AffinityOperation, session: AffinitySession) {
  const result = current.results[key(session)]
  if (!result || result.status !== 'applied')
    return ''
  const directive = current.plan.directive
  const token = session.observation.bindingScope === 'token'
  if (token && directive.action === 'target')
    return '已指定，后续符合条件的新请求优先使用该账号'
  if (token && directive.action === 'clear')
    return '已取消指定，新请求恢复自动调度，已有会话保持当前绑定，本轮切换规则暂停'
  return '操作已保存，等待下次可换号时生效'
}
const columns = defineTableColumns<AffinitySession>([
  {
    key: 'caller',
    label: 'New API Key',
    kind: 'identity',
    size: 'xl',
  },
  {
    key: 'account',
    label: '指定状态 / 最近请求',
    kind: 'custom',
    size: 'xl',
  },
  {
    key: 'sessions',
    label: '会话 / 账号分布',
    kind: 'custom',
    size: 'xl',
  },
  {
    key: 'time',
    label: '最近准入 / 绑定到期',
    kind: 'custom',
    size: 'xl',
  },
  {
    key: 'actions',
    label: '操作',
    kind: 'actions',
    size: 'xl',
  },
])
const sourceColumns = defineTableColumns<IdentitySource>([
  {
    key: 'name',
    label: '来源名称',
    kind: 'identity',
    size: 'xl',
  },
  {
    key: 'id',
    label: '稳定来源 ID',
    kind: 'mono',
    size: '3xl',
  },
  { key: 'enabled', label: '状态', kind: 'status' },
  { key: 'actions', label: '操作', kind: 'actions' },
])
const operationColumns = defineTableColumns<AffinityOperation>([
  {
    key: 'id',
    label: '操作 ID',
    kind: 'mono',
    size: '3xl',
  },
  {
    key: 'directive',
    label: '操作',
    kind: 'text',
    size: 'lg',
  },
  { key: 'count', label: '绑定数', kind: 'numeric' },
  { key: 'time', label: '预览时间', kind: 'datetime' },
  { key: 'actions', label: '结果', kind: 'actions' },
])
const accountColumns = defineTableColumns<AccountAffinityRow>([
  { key: 'expander', kind: 'expander', hideable: false },
  {
    key: 'identity',
    label: '账号',
    kind: 'identity',
    size: '3xl',
  },
  {
    key: 'provider',
    label: '平台/类型',
    kind: 'meta',
    size: 'md',
  },
  {
    key: 'bindings',
    label: '指定 Key',
    kind: 'custom',
    size: '3xl',
  },
  {
    key: 'sessionStats',
    label: '实际会话',
    kind: 'custom',
    size: 'lg',
  },
  {
    key: 'status',
    label: '状态',
    kind: 'custom',
    size: 'lg',
  },
])
function canManage(session: AffinitySession) {
  return session.observation.bindingScope === 'token' && !permanentFor(session)
}
function openRule(mode: 'default' | 'lookup', session?: never): void
function openRule(mode: 'token', session: AffinitySession): void
function openRule(mode: 'default' | 'lookup' | 'token', session?: AffinitySession) {
  const caller = session?.observation.caller
  if (mode === 'token' && (!session || session.observation.bindingScope !== 'token' || caller?.mode !== 'newApi'))
    return
  ruleMode.value = mode
  ruleIdentity.value = caller?.mode === 'newApi'
    ? { sourceId: caller.sourceId, userId: caller.userId, tokenId: caller.tokenId }
    : null
  ruleClientKeyId.value = session?.observation.clientKeyId ?? null
  ruleLabel.value = session
    ? `${callerLabel(session)} · ${bindingContext(session)}`
    : ''
  showRule.value = true
}
function key(session: AffinitySession) {
  return `${session.provider}:${session.reference}`
}
function tokenLabel(session: AffinitySession) {
  const caller = session.observation.caller
  const name = session.tokenName ?? operationSelection.value.find(item => key(item) === key(session))?.tokenName
  return name || (caller.mode === 'newApi'
    ? `Token #${caller.tokenId}`
    : session.observation.clientKeyId)
}
function callerLabel(session: AffinitySession) {
  const caller = session.observation.caller
  return caller.mode === 'newApi'
    ? `${tokenLabel(session)} · 用户 #${caller.userId}`
    : `直连 Key ${session.observation.clientKeyId}`
}
function bindingContext(session: AffinitySession) {
  const caller = session.observation.caller
  const sourceName = caller.mode === 'newApi'
    ? sourceNames.value.get(caller.sourceId) ?? caller.sourceId
    : undefined
  return [
    sourceName,
    session.observation.bindingScope === 'token'
      ? undefined
      : maskedReference(session.reference),
  ].filter(Boolean).join(' · ')
}
function directiveLabel(directive: BindingDirective, token = false) {
  return directive.action === 'clear'
    ? token ? '取消指定' : '清除后重新选号'
    : directive.action === 'reassign'
      ? token ? '自动换一个账号' : '排除原账号重选'
      : `指定账号 ${accountLabel(directive.accountId)}`
}
function pendingLabel(directive: BindingDirective, token = false) {
  return directive.action === 'target'
    ? `${token ? '待生效：指定' : '待切换至'} ${accountLabel(directive.accountId)}`
    : `待执行：${directiveLabel(directive, token)}`
}
function currentTargetLabel(session: AffinitySession) {
  if (session.directive)
    return pendingLabel(session.directive, session.observation.bindingScope === 'token')
  if (session.observation.bindingScope === 'token') {
    return session.manualTarget
      ? `手动指定 ${accountLabel(session.accountId)}`
      : '自动调度'
  }
  return accountLabel(session.accountId)
}
function targetOutcomeLabel(directive: BindingDirective, token: boolean) {
  if (directive.action === 'clear')
    return token ? '自动调度' : '重新选号'
  if (directive.action === 'reassign')
    return '系统重选其他账号'
  return directive.accountId
    ? accountLabel(directive.accountId)
    : '请选择目标账号'
}

function openOperation(items: AffinitySession[], nextAction: BindingDirective['action']) {
  if (saving.value || loading.value)
    return
  // 固定本次操作对象；调用方已按 Key 或单会话限定可管理范围
  operationSelection.value = items.filter(session => canManage(session) || canManageSession(session))
  if (!operationSelection.value.length)
    return
  operation.value = null
  action.value = nextAction
  permanent.value = false
  showSessions.value = false
  showOperation.value = true
}
function accountLabel(id: string) {
  const target = targetAccounts.value.find(account => account.id === id)
  return accountNames.value.get(id) || (target && accountIdentityLabel(target)) || id
}
async function loadAccountNames() {
  const requestId = accountNamesQuery.start()
  const options = { signal: accountNamesQuery.signal, silent: true }
  try {
    const first = await getAccounts({ page: 1, pageSize: 200 }, options)
    if (!accountNamesQuery.isCurrent(requestId))
      return
    const accounts = [...first.items]
    const names = new Map<string, string>()
    for (const account of first.items)
      names.set(account.id, accountIdentityLabel(account))
    for (let page = 2; page <= first.page.totalPages; page += 1) {
      const result = await getAccounts({ page, pageSize: first.page.pageSize }, options)
      if (!accountNamesQuery.isCurrent(requestId))
        return
      for (const account of result.items)
        names.set(account.id, accountIdentityLabel(account))
      accounts.push(...result.items)
    }
    accountNames.value = names
    accountCatalog.value = accounts
  }
  catch {
    // 名称仅辅助展示，目录不可用时保留 ID，不阻断亲和查询或操作
  }
  finally { accountNamesQuery.finish(requestId) }
}
function refresh() {
  void loadAccountNames()
  void load()
}
function toggleAccount(accountId: string) {
  const next = new Set(expandedAccountIds.value)
  if (next.has(accountId))
    next.delete(accountId)
  else
    next.add(accountId)
  expandedAccountIds.value = next
}
async function loadTargetAccounts(search = '') {
  const requestId = accountQuery.start()
  try {
    const providers = new Set(operationSelection.value.map(session => session.provider))
    const page = await getAccounts({
      page: 1,
      pageSize: 50,
      search: search.trim() || undefined,
      provider: showPermanent.value
        ? 'openai'
        : providers.size === 1
          ? [...providers][0]
          : undefined,
    }, { signal: accountQuery.signal })
    if (accountQuery.isCurrent(requestId))
      targetAccounts.value = page.items.filter(account => account.schedulingRole !== 'fallback')
  }
  catch (cause) { accountQuery.fail(requestId, cause) }
  finally { accountQuery.finish(requestId) }
}
watch([
  action,
  operationSelection,
  showOperation,
  showPermanent,
], ([value, items, open, fixed]) => {
  // 弹窗对象决定目标范围，关闭或重开后不接受旧目录响应
  targetAccount.value = undefined
  targetAccounts.value = []
  accountQuery.invalidate()
  if (fixed || (open && value === 'target' && items.length))
    void loadTargetAccounts()
})
watch([operation, saving], async ([, busy]) => {
  if (!showOperation.value || busy)
    return
  // 阶段切换或请求结束后，将失去焦点的位置收回弹窗，失败时也能继续键盘操作
  await nextTick()
  if (showOperation.value && !saving.value)
    operationDialog.value?.focus()
})
async function loadAllAffinity(params: AffinityFilters, signal: AbortSignal) {
  const items: AffinitySession[] = []
  const seenItems = new Set<string>()
  const seenCursors = new Set<string>()
  let next: string | undefined
  for (;;) {
    if (next && seenCursors.has(next))
      throw new Error('会话分页游标重复，请刷新重试')
    if (next)
      seenCursors.add(next)
    // 筛选后可能返回空页并继续给出 nextCursor，不能把空页当作查询结束
    const page = await getAffinitySessions({ ...params, cursor: next }, { signal })
    for (const item of page.items) {
      const id = `${item.provider}:${item.reference}`
      if (!seenItems.has(id)) {
        seenItems.add(id)
        items.push(item)
      }
    }
    next = page.nextCursor ?? undefined
    if (!next)
      break
  }
  return items
}
async function load() {
  const requestId = query.start()
  sessions.value = []
  sessionWindows.value = []
  nextCursor.value = null
  try {
    const filtersParams = Object.fromEntries(Object.entries(filters).map(([name, value]) => [name, value?.trim() || undefined]))
    const [page, sourceList, history, windows, permanentList] = await Promise.all([
      view.value === 'sources' || view.value === 'operations' || view.value === 'permanent'
        ? Promise.resolve<AffinityPage>({ items: [], nextCursor: null, coverage: 'observedOnly' })
        : view.value === 'accounts'
          ? loadAllAffinity({ bindingScope: 'token', mode: 'newApi' }, query.signal!).then(items => ({ items, nextCursor: null }))
          : getAffinitySessions({
              ...filtersParams,
              bindingScope: 'token',
              mode: 'newApi',
              cursor: cursor.value,
            }, { signal: query.signal }),
      view.value === 'operations'
        ? Promise.resolve(sources.value)
        : getIdentitySources({ signal: query.signal }),
      view.value === 'operations'
        ? getAffinityOperations({ signal: query.signal })
        : Promise.resolve(operations.value),
      view.value === 'tokens' || view.value === 'accounts'
        ? loadAllAffinity({ bindingScope: 'session', mode: 'newApi' }, query.signal!)
        : Promise.resolve<AffinitySession[]>([]),
      view.value === 'sources' || view.value === 'operations'
        ? Promise.resolve({ items: [] })
        : getPermanentAffinity({ signal: query.signal }),
    ])
    if (!query.isCurrent(requestId))
      return
    sessions.value = page.items
    nextCursor.value = page.nextCursor
    sources.value = sourceList
    operations.value = history
    sessionWindows.value = windows
    permanentBindings.value = permanentList.items
  }
  catch (cause) { query.fail(requestId, cause) }
  finally { query.finish(requestId) }
}
function search() {
  cursor.value = undefined
  previousCursors.value = []
  void load()
}
function nextPage() {
  if (!nextCursor.value)
    return
  previousCursors.value.push(cursor.value)
  cursor.value = nextCursor.value
  void load()
}
function previousPage() {
  if (!previousCursors.value.length)
    return
  cursor.value = previousCursors.value.pop()
  void load()
}
function viewRequests(session: AffinitySession) {
  const caller = session.observation.caller
  void router.push({
    path: '/',
    query: caller.mode === 'newApi'
      ? {
          callerMode: caller.mode,
          callerSourceId: caller.sourceId,
          callerUserId: caller.userId,
          callerTokenId: caller.tokenId,
        }
      : { requestId: session.observation.requestId },
  })
}
function selectView(value: string) {
  if (saving.value || loading.value)
    return
  // 管理入口显式切换范围，保留路由深链的筛选直到用户主动返回全部
  void router.replace({
    path: '/affinity',
    query: value === 'accounts'
      ? { view: 'accounts' }
      : value === 'tokens'
        ? {}
        : { management: value },
  })
}
function clearFilters() {
  void router.replace({
    path: '/affinity',
    query: view.value === 'accounts'
      ? { view: 'accounts' }
      : {},
  })
}
const filterContext = computed(() => Object.entries(filters)
  .filter(([, value]) => value)
  .map(([name, value]) => `${({
    sourceId: '来源',
    clientKeyId: 'CPR Key',
    userId: '用户',
    tokenId: 'Token',
    provider: '平台',
    accountId: '账号',
    requestId: '请求',
  } as Record<string, string>)[name] ?? name} ${value}`)
  .join(' · '))
async function preview() {
  if (!canPreview.value)
    return
  if (permanent.value) {
    const session = operationSelection.value[0]
    const caller = session?.observation.caller
    if (!session || caller?.mode !== 'newApi' || !targetAccount.value)
      return
    await mutation.run(async () => {
      await savePermanentAffinity({
        identity: { sourceId: caller.sourceId, userId: caller.userId, tokenId: caller.tokenId },
        clientKeyId: session.observation.clientKeyId || null,
        accountId: targetAccount.value!,
        expectedAccountId: null,
      })
      showOperation.value = false
      await load()
    })
    return
  }
  await mutation.run(async () => {
    operation.value = await previewAffinity({
      operationId: generateRequestId(),
      directive: selectedDirective.value,
      selection: operationSelection.value.map(session => ({ provider: session.provider, reference: session.reference, revision: session.revision })),
    })
    showOperation.value = true
  })
}
async function apply() {
  if (!operation.value || !canApply.value)
    return
  await mutation.run(async () => {
    operation.value = await applyAffinity({ operationId: operation.value!.plan.operationId })
    await load()
  })
}
function editSource(item?: IdentitySource) {
  Object.assign(source, item ?? {
    id: generateRequestId(),
    name: '',
    enabled: true,
  })
  showSource.value = true
}
async function saveSource() {
  if (!source.name.trim())
    return
  await mutation.run(async () => {
    await saveIdentitySource({
      ...source,
      name: source.name.trim(),
    })
    showSource.value = false
    await load()
  })
}
function applyRoute() {
  if (route.query.view === 'accounts') {
    view.value = 'accounts'
  }
  else {
    view.value = route.query.management === 'sources' || route.query.management === 'operations' || route.query.management === 'permanent'
      ? route.query.management
      : 'tokens'
  }
  for (const name of [
    'clientKeyId',
    'sourceId',
    'userId',
    'tokenId',
    'provider',
    'accountId',
    'requestId',
  ] as const) {
    filters[name] = typeof route.query[name] === 'string'
      ? route.query[name]
      : undefined
  }
  search()
}
watch(() => route.query, applyRoute)
onMounted(() => {
  void loadAccountNames()
  applyRoute()
})

function bindingStatusLabel(session: AffinitySession) {
  if (permanentFor(session))
    return '永久绑定'
  if (session.directive)
    return pendingLabel(session.directive, true)
  return session.manualTarget ? '手动指定' : '自动调度'
}

function openTokenView(session: AffinitySession) {
  const caller = session.observation.caller
  void router.replace({
    path: '/affinity',
    query: caller.mode === 'newApi'
      ? {
          sourceId: caller.sourceId,
          userId: caller.userId,
          tokenId: caller.tokenId,
          provider: session.provider,
        }
      : { accountId: session.accountId },
  })
}
function openSessions(session: AffinitySession) {
  if (saving.value || loading.value)
    return
  sessionDetailRow.value = session
  showSessions.value = true
}
const sessionDetailToken = computed(() => {
  const row = sessionDetailRow.value
  if (!row)
    return null
  const group = callerGroupKey(row)
  const keyToken = sessions.value.find(session => session.observation.bindingScope === 'token'
    && callerGroupKey(session) === group)
  if (keyToken)
    return keyToken
  return row.observation.bindingScope === 'token'
    ? row
    : null
})
const sessionDetailSessions = computed(() => {
  const row = sessionDetailRow.value
  if (!row)
    return []
  return sessionsFor(row)
})
const sessionDetailKeyBlocked = computed(() => !!(sessionDetailRow.value && permanentFor(sessionDetailRow.value)) || sessionDetailToken.value?.manualTarget === true)
const sessionDetailKeyState = computed(() => {
  const binding = sessionDetailRow.value && permanentFor(sessionDetailRow.value)
  if (binding)
    return `永久绑定 ${accountLabel(binding.accountId)}`
  const token = sessionDetailToken.value
  if (!token)
    return '自动调度'
  if (token.directive)
    return pendingLabel(token.directive, true)
  return token.manualTarget ? 'Key 已手动指定' : '自动调度'
})
function openSessionTarget(session: AffinitySession) {
  if (!sessionDetailRow.value || sessionDetailKeyBlocked.value || !canManageSession(session))
    return
  openOperation([session], 'target')
}
function clearSessionTarget() {
  const token = sessionDetailToken.value
  if (!token || !canCancelTarget(token))
    return
  openOperation([token], 'clear')
}
const sessionDialogTitle = computed(() => sessionDetailRow.value
  ? `会话详情 · ${tokenLabel(sessionDetailRow.value)}`
  : '会话详情')
</script>

<template>
  <div class="w-full">
    <AppPageHeader title="账号亲和" description="管理 New API Key 指定账号并查看已观测会话">
      <template #actions>
        <ZButton :disabled="saving" @click="openRule('lookup')">
          查询 Token 规则
        </ZButton>
        <ZButton :disabled="saving" @click="openRule('default')">
          全局切换规则
        </ZButton>
        <ZButton :loading="loading" :disabled="saving" @click="refresh">
          刷新
        </ZButton>
      </template>
    </AppPageHeader>
    <ZCard class="mt-5">
      <template #header>
        <div class="flex flex-wrap items-center justify-start gap-3">
          <ZSegmented v-model="view" aria-label="账号亲和视图" :options="views" :disabled="saving || loading" @update:model-value="selectView" />
        </div>
      </template>
      <template #body>
        <div v-if="filterContext && view !== 'sources' && view !== 'operations' && view !== 'accounts'" class="mb-4 flex flex-wrap items-center gap-2 text-z-xs text-z-text-secondary">
          <span class="break-all">当前范围：{{ filterContext }}</span>
          <ZButton size="small" :disabled="saving || loading" @click="clearFilters">
            查看全部 Key
          </ZButton>
        </div>
        <div v-if="error" class="my-4 flex items-center gap-3 text-z-error" role="alert">
          {{ error }}<ZButton @click="load">
            重试
          </ZButton>
        </div>
        <template v-else-if="view === 'sources'">
          <div class="mb-4 flex flex-wrap items-center justify-between gap-3">
            <p class="m-0 text-z-sm text-z-text-secondary">
              同一 New API 实例复用稳定来源，轮换 CPR Key 不改变调用方归属
            </p><ZButton type="primary" @click="editSource()">
              新增来源
            </ZButton>
          </div>
          <ZTable :columns="sourceColumns" :data="sources" :loading="loading" empty-text="暂无来源，可在此处或创建 Key 时新增">
            <template #enabled="{ row }">
              <ZTag :type="row.enabled ? 'success' : 'default'">
                {{ row.enabled ? '已启用' : '已停用' }}
              </ZTag>
            </template>
            <template #actions="{ row }">
              <ZButton size="small" @click="editSource(row)">
                编辑
              </ZButton>
            </template>
          </ZTable>
        </template>
        <ZTable v-else-if="view === 'operations'" :columns="operationColumns" :data="operations" :row-key="row => row.plan.operationId" :loading="loading" empty-text="暂无亲和操作记录">
          <template #id="{ row }">
            {{ row.plan.operationId }}
          </template><template #directive="{ row }">
            <span :title="row.plan.directive.action === 'target' ? row.plan.directive.accountId : undefined">{{ directiveLabel(row.plan.directive, row.plan.items.every(item => item.session.observation.bindingScope === 'token')) }}</span>
          </template><template #count="{ row }">
            {{ row.plan.items.length }}
          </template><template #time="{ row }">
            {{ row.plan.createdAtDisplay }}
          </template><template #actions="{ row }">
            <ZButton size="small" @click="operationSelection = []; operation = row; showOperation = true">
              查看 / 重试
            </ZButton>
          </template>
        </ZTable>
        <template v-else-if="view === 'permanent'">
          <div class="mb-4 flex justify-between gap-3">
            <p class="m-0 text-z-sm text-z-text-secondary">
              固定账号不随会话到期，账号不可用时临时分流，恢复后自动回切
            </p>
            <ZButton type="primary" @click="editPermanent()">
              新增绑定
            </ZButton>
          </div>
          <ZInput v-model="permanentSearch" class="mb-4" aria-label="查询永久绑定" placeholder="搜索来源、用户、Token、CPR Key 或账号" />
          <ZTable :columns="permanentColumns" :data="filteredPermanentBindings" :loading="loading" empty-text="暂无永久绑定">
            <template #identity="{ row }">
              {{ sourceNames.get(row.identity.sourceId) ?? row.identity.sourceId }} · 用户 #{{ row.identity.userId }} · Token #{{ row.identity.tokenId }}
            </template>
            <template #account="{ row }">
              {{ row.accountName || row.accountId }} <ZTag v-if="!row.accountEnabled" type="warning">
                {{ row.accountName === null ? '已删除' : '已停用' }}
              </ZTag>
            </template>
            <template #clientKeyId="{ row }">
              {{ row.clientKeyId || '—' }}
            </template>
            <template #actions="{ row }">
              <ZButton size="small" @click="editPermanent(row)">
                修改 / 解除
              </ZButton>
            </template>
          </ZTable>
        </template>
        <template v-else-if="view === 'accounts'">
          <p class="mb-4 text-z-sm text-z-text-secondary">
            按账号查看会话归属与 Key 指定，仅展示已观测且未过期的绑定，指定目标不改变会话统计
          </p>
          <ZTable :columns="accountColumns" :data="accountRows" :row-key="row => row.account.id" :expanded-row-keys="[...expandedAccountIds]" :loading="loading" empty-text="暂无账号数据">
            <template #expander="{ row }">
              <button type="button" class="inline-flex size-6 cursor-pointer items-center justify-center rounded-md border-0 bg-transparent text-z-text-secondary transition hover:bg-z-bg-text-hover hover:text-z-text" :title="expandedAccountIds.has(row.account.id) ? '收起绑定 K' : '展开绑定 K'" @click.stop="toggleAccount(row.account.id)">
                <ChevronDown class="size-3.5 transition-transform" :class="expandedAccountIds.has(row.account.id) ? '' : '-rotate-90'" />
              </button>
            </template>
            <template #identity="{ row }">
              <div class="truncate" :title="accountIdentityLabel(row.account)">
                {{ accountIdentityLabel(row.account) }}
              </div>
              <div class="mt-1 truncate text-z-xs text-z-text-tertiary">
                {{ row.account.email || row.account.id }}
              </div>
            </template>
            <template #provider="{ row }">
              <span>{{ row.account.provider }}</span>
              <span class="mt-1 block text-z-xs text-z-text-tertiary">{{ row.account.authenticationKind }}</span>
            </template>
            <template #bindings="{ row }">
              <template v-if="row.targeted.length">
                <div class="flex flex-wrap gap-1">
                  <ZTag v-for="binding in row.targeted.slice(0, 3)" :key="key(binding)" type="info">
                    {{ tokenLabel(binding) }}
                  </ZTag>
                  <ZTag v-if="row.targeted.length > 3" type="default">
                    +{{ row.targeted.length - 3 }}
                  </ZTag>
                </div>
              </template>
              <span v-else class="text-z-xs text-z-text-tertiary">暂无指定 Key</span>
            </template>
            <template #sessionStats="{ row }">
              <template v-if="row.sessions.length">
                <span>{{ row.sessions.length }} 个实际会话</span>
                <span class="mt-1 block text-z-xs text-z-text-tertiary">进行中 {{ row.sessions.filter(session => session.active).length }}</span>
                <div class="mt-1 flex flex-wrap gap-1">
                  <ZTag v-for="item in accountSessionKeys(row).slice(0, 3)" :key="item.label" size="small" type="info">
                    {{ item.label }} × {{ item.count }}
                  </ZTag>
                </div>
              </template>
              <span v-else class="text-z-xs text-z-text-tertiary">暂无会话</span>
            </template>
            <template #status="{ row }">
              <ZTag :type="row.targeted.length ? 'primary' : 'default'">
                {{ row.targeted.length ? `${row.targeted.length} 个指定 K` : '无指定' }}
              </ZTag>
            </template>
            <template #expanded="{ row }">
              <div class="grid gap-2 p-4">
                <div v-if="!row.sessions.length && !row.targeted.length" class="text-z-sm text-z-text-tertiary">
                  当前账号没有已观测且未过期的会话或指定 Key
                </div>
                <div v-if="row.targeted.length" class="mb-1 text-z-xs text-z-text-tertiary">
                  已指定或待切换到此账号的 Key
                </div>
                <div v-for="binding in row.targeted" :key="key(binding)" class="grid gap-2 rounded-z bg-z-fill-quaternary p-3 md:grid-cols-[minmax(0,1.4fr)_minmax(0,1fr)_minmax(0,1fr)_auto] md:items-center">
                  <div class="min-w-0">
                    <div class="truncate text-z-sm" :title="tokenLabel(binding)">
                      {{ tokenLabel(binding) }}
                    </div>
                    <div class="mt-1 truncate text-z-xs text-z-text-tertiary">
                      Token #{{ binding.observation.caller.mode === 'newApi' ? binding.observation.caller.tokenId : '-' }} · 用户 #{{ binding.observation.caller.mode === 'newApi' ? binding.observation.caller.userId : '-' }}
                    </div>
                  </div>
                  <div class="text-z-xs text-z-text-secondary">
                    {{ binding.provider }} · 最近请求 {{ accountLabel(binding.observation.actualAccountId) }}
                  </div>
                  <div>
                    <ZTag :type="binding.directive ? 'warning' : binding.manualTarget ? 'primary' : 'default'">
                      {{ bindingStatusLabel(binding) }}
                    </ZTag>
                    <div class="mt-1 text-z-xs text-z-text-tertiary">
                      到期 {{ binding.expiresAtDisplay }}
                    </div>
                  </div>
                  <ZButton size="small" @click="openTokenView(binding)">
                    查看 K
                  </ZButton>
                </div>
                <div v-if="row.sessions.length" class="mt-1 text-z-xs text-z-text-tertiary">
                  实际绑定到此账号的会话
                </div>
                <div v-for="session in row.sessions" :key="key(session)" class="grid gap-2 rounded-z border border-z-border p-3 md:grid-cols-[minmax(0,1.2fr)_minmax(0,1fr)_minmax(0,1fr)_minmax(0,0.8fr)_auto] md:items-center">
                  <div class="min-w-0">
                    <div class="truncate text-z-sm" :title="tokenLabel(session)">
                      {{ tokenLabel(session) }}
                    </div>
                    <div class="mt-1 truncate text-z-xs text-z-text-tertiary">
                      {{ maskedReference(session.reference) }}
                    </div>
                  </div>
                  <div class="truncate text-z-xs text-z-text-secondary">
                    {{ session.provider }} · {{ sourceNames.get(session.observation.caller.mode === 'newApi' ? session.observation.caller.sourceId : '') ?? '' }}
                  </div>
                  <div class="text-z-xs text-z-text-secondary">
                    最近请求：{{ accountLabel(session.observation.actualAccountId) }}
                    <span class="mt-1 block text-z-text-tertiary">
                      <ZTag v-if="session.directive" size="small" type="warning">
                        {{ pendingLabel(session.directive, false) }}
                      </ZTag>
                      <ZTag v-else size="small" type="default">
                        已绑定
                      </ZTag>
                    </span>
                  </div>
                  <div class="text-z-xs text-z-text-secondary">
                    <span>进行中 {{ session.active ? '是' : '否' }}</span>
                    <span class="mt-1 block text-z-text-tertiary">到期 {{ session.expiresAtDisplay }}</span>
                  </div>
                  <ZButton size="small" @click="openSessions(session)">
                    会话
                  </ZButton>
                </div>
              </div>
            </template>
          </ZTable>
        </template>
        <template v-else>
          <ZTable :columns="columns" :data="sessions" :row-key="key" :loading="loading" empty-text="当前筛选没有已观测且未过期的绑定">
            <template #caller="{ row }">
              <div class="truncate" :title="callerLabel(row)">
                {{ row.observation.caller.mode === 'newApi' ? tokenLabel(row) : callerLabel(row) }}
              </div><div class="mt-1 truncate text-z-xs text-z-text-tertiary">
                {{ row.observation.caller.mode === 'newApi' ? `Token #${row.observation.caller.tokenId} · 用户 #${row.observation.caller.userId}` : '直连 CPR' }}
              </div>
              <div v-if="row.observation.caller.mode === 'newApi'" class="mt-1 truncate text-z-xs text-z-text-tertiary" :title="sourceNames.get(row.observation.caller.sourceId) ?? row.observation.caller.sourceId">
                {{ sourceNames.get(row.observation.caller.sourceId) ?? row.observation.caller.sourceId }} · {{ row.provider }}
              </div>
              <div class="mt-2 grid gap-1 whitespace-normal text-z-xs sm:hidden">
                <span v-if="permanentFor(row)">永久绑定 {{ accountLabel(permanentFor(row)!.accountId) }}</span>
                <span v-else-if="row.directive">{{ pendingLabel(row.directive, true) }}</span>
                <span v-else-if="row.manualTarget">手动指定：{{ accountLabel(row.accountId) }}</span>
                <span v-else>自动调度</span>
                <span>最近请求：{{ accountLabel(row.observation.actualAccountId) }}</span>
                <span class="min-w-0 break-words">最近准入：{{ row.lastAdmissionAtDisplay }}</span>
                <span class="min-w-0 break-words">{{ permanentFor(row) ? '观测到期' : '绑定到期' }}：{{ row.expiresAtDisplay }}</span>
              </div>
            </template>
            <template #account="{ row }">
              <div v-if="permanentFor(row)" class="text-z-xs">
                <ZTag type="primary">
                  永久绑定
                </ZTag> 固定账号：{{ accountLabel(permanentFor(row)!.accountId) }}
              </div>
              <div v-else-if="row.directive" class="text-z-xs">
                <ZTag type="warning">
                  {{ pendingLabel(row.directive, true) }}
                </ZTag>
              </div>
              <div v-else-if="row.manualTarget" class="flex flex-wrap items-center gap-1">
                <ZTag type="primary">
                  手动指定
                </ZTag>
                <span class="truncate text-z-sm" :title="row.accountId">{{ accountLabel(row.accountId) }}</span>
              </div>
              <div v-else class="text-z-xs">
                <ZTag type="default">
                  自动调度
                </ZTag>
              </div>
              <div class="mt-1 flex min-w-0 items-center gap-1 text-z-xs text-z-text-secondary">
                <ZTag v-if="isRecentSpillover(row)" type="warning" size="small">
                  临时分流
                </ZTag>
                <span class="truncate" :title="accountLabel(row.observation.actualAccountId)">最近请求：{{ accountLabel(row.observation.actualAccountId) }}</span>
              </div>
            </template>
            <template #sessions="{ row }">
              <span>{{ statsFor(row).total }} 个会话</span>
              <span class="mt-1 block text-z-xs text-z-text-tertiary">进行中 {{ statsFor(row).active }}</span>
              <div v-if="statsFor(row).distribution.length" class="mt-1 flex flex-wrap gap-1" :title="distributionText(statsFor(row).distribution)">
                <ZTag v-for="item in statsFor(row).distribution.slice(0, 2)" :key="item.accountId" size="small" type="info">
                  {{ item.label }} × {{ item.count }}
                </ZTag>
                <ZTag v-if="statsFor(row).distribution.length > 2" size="small" type="default">
                  +{{ statsFor(row).distribution.length - 2 }} 账号
                </ZTag>
              </div>
            </template>
            <template #time="{ row }">
              <span class="block whitespace-nowrap font-mono text-z-xs" :title="`最近准入 ${row.lastAdmissionAtDisplay}`">{{ row.lastAdmissionAtDisplay }}</span>
              <span class="mt-1 block whitespace-nowrap text-z-xs text-z-text-tertiary">{{ permanentFor(row) ? '永久有效' : `到期 ${row.expiresAtDisplay}` }}</span>
            </template>
            <template #actions="{ row }">
              <div class="flex flex-wrap gap-1">
                <ZButton size="small" :disabled="saving || loading" :aria-label="`查看 ${callerLabel(row)} 的会话详情`" @click="openSessions(row)">
                  查看会话
                </ZButton>
                <ZButton v-if="permanentFor(row)" size="small" :disabled="saving || loading" @click="editPermanent(permanentFor(row))">
                  修改永久绑定
                </ZButton>
                <ZButton v-if="canManage(row) && row.observation.caller.mode === 'newApi'" size="small" :disabled="saving || loading" :aria-label="`指定 ${callerLabel(row)} 的 Key 账号`" @click="openOperation([row], 'target')">
                  {{ row.manualTarget ? '更改指定' : '指定账号' }}
                </ZButton>
                <ZButton v-if="canCancelTarget(row)" size="small" :disabled="saving || loading" :aria-label="`${clearKeyActionLabel(row)} ${callerLabel(row)}`" @click="openOperation([row], 'clear')">
                  {{ clearKeyActionLabel(row) }}
                </ZButton>
                <ZButton v-if="canManage(row) && row.observation.caller.mode === 'newApi'" size="small" :disabled="saving || loading" :aria-label="`配置 ${callerLabel(row)} 的切换规则`" @click="openRule('token', row)">
                  切换规则
                </ZButton>
                <ZButton size="small" @click="viewRequests(row)">
                  查看请求
                </ZButton>
              </div>
            </template>
          </ZTable>
          <div class="mt-4 flex flex-wrap items-center justify-between gap-2">
            <span class="text-z-xs text-z-text-tertiary">仅展示已观测且未过期的绑定，会话按来源、用户、Token 与平台聚合</span>
            <div class="flex gap-2">
              <ZButton :disabled="!previousCursors.length || loading || saving" @click="previousPage">
                上一页
              </ZButton><ZButton :disabled="!nextCursor || loading || saving" @click="nextPage">
                下一页
              </ZButton>
            </div>
          </div>
        </template>
      </template>
    </ZCard>
    <NewApiRuleDialog v-model="showRule" :mode="ruleMode" :identity="ruleIdentity" :client-key-id="ruleClientKeyId" :label="ruleLabel" />
    <ZDialog v-model="showSessions" :title="sessionDialogTitle" width="56rem" :show-close="!saving" :close-on-click-modal="!saving" :close-on-press-escape="!saving">
      <template v-if="sessionDetailRow">
        <div class="flex flex-wrap items-center gap-2 text-z-sm text-z-text-secondary">
          <span class="break-all">{{ callerLabel(sessionDetailRow) }}</span>
          <span v-if="sessionDetailRow.observation.caller.mode === 'newApi'">
            · {{ sourceNames.get(sessionDetailRow.observation.caller.sourceId) ?? sessionDetailRow.observation.caller.sourceId }} · {{ sessionDetailRow.provider }}
          </span>
        </div>
        <div class="mt-3 flex flex-wrap items-center gap-2 text-z-xs text-z-text-secondary">
          <span>{{ statsFor(sessionDetailRow).total }} 个已观测未过期会话</span>
          <span>进行中 {{ statsFor(sessionDetailRow).active }}</span>
          <ZTag v-if="(sessionDetailRow && permanentFor(sessionDetailRow)) || (sessionDetailToken && (sessionDetailToken.manualTarget || sessionDetailToken.directive))" type="warning">
            {{ sessionDetailKeyState }}
          </ZTag>
          <ZTag v-else type="default">
            自动调度
          </ZTag>
          <span v-if="sessionDetailKeyBlocked">先解除 Key 指定或永久绑定后再调整单会话</span>
        </div>
        <div v-if="statsFor(sessionDetailRow).distribution.length" class="mt-2 flex flex-wrap items-center gap-1 text-z-xs text-z-text-secondary">
          <span>绑定账号分布</span>
          <ZTag v-for="item in statsFor(sessionDetailRow).distribution" :key="item.accountId" size="small" type="info">
            {{ item.label }} × {{ item.count }}
          </ZTag>
        </div>
        <div v-if="!sessionDetailSessions.length" class="mt-4 text-z-sm text-z-text-tertiary">
          当前 Key 没有已观测且未过期的会话绑定
        </div>
        <div v-else class="mt-4 grid max-h-96 gap-2 overflow-auto pr-1">
          <div v-for="session in sessionDetailSessions" :key="key(session)" class="grid gap-2 rounded-z-lg border border-z-border p-3 md:grid-cols-[minmax(0,1.1fr)_minmax(0,1fr)_minmax(0,1.2fr)_minmax(0,0.9fr)_auto] md:items-center">
            <div class="min-w-0">
              <div class="truncate font-mono text-z-xs text-z-text-secondary" :title="maskedReference(session.reference)">
                {{ maskedReference(session.reference) }}
              </div>
              <div class="mt-1 truncate text-z-xs text-z-text-tertiary">
                会话绑定
              </div>
              <ZTag v-if="session.directive" size="small" type="warning" class="mt-1">
                {{ pendingLabel(session.directive) }}
              </ZTag>
            </div>
            <div class="min-w-0">
              <div class="text-z-xs text-z-text-tertiary">
                绑定账号
              </div>
              <div class="truncate text-z-sm" :title="session.accountId">
                {{ accountLabel(session.accountId) }}
              </div>
            </div>
            <div class="min-w-0">
              <div class="text-z-xs text-z-text-tertiary">
                最近请求
              </div>
              <div class="truncate text-z-sm" :title="session.observation.actualAccountId">
                {{ accountLabel(session.observation.actualAccountId) }}
              </div>
              <div class="mt-1 truncate font-mono text-z-xs text-z-text-tertiary" :title="session.observation.requestId">
                {{ session.observation.requestId }}
              </div>
            </div>
            <div class="min-w-0">
              <div class="text-z-xs text-z-text-tertiary">
                最近准入
              </div>
              <div class="font-mono text-z-xs text-z-text-secondary">
                {{ session.lastAdmissionAtDisplay }}
              </div>
              <div class="mt-1 text-z-xs text-z-text-tertiary">
                到期 {{ session.expiresAtDisplay }}
              </div>
            </div>
            <div class="flex flex-wrap gap-1">
              <ZButton v-if="!sessionDetailKeyBlocked && canManageSession(session)" size="small" :disabled="saving || loading" aria-label="为会话指定账号" @click="openSessionTarget(session)">
                指定账号
              </ZButton>
              <ZButton size="small" @click="viewRequests(session)">
                查看 Key 请求
              </ZButton>
            </div>
          </div>
        </div>
      </template>
      <template #footer>
        <ZButton v-if="sessionDetailToken && canCancelTarget(sessionDetailToken)" :disabled="saving || loading" @click="clearSessionTarget">
          {{ clearKeyActionLabel(sessionDetailToken) }}
        </ZButton>
        <ZButton :disabled="saving" @click="showSessions = false">
          关闭
        </ZButton>
      </template>
    </ZDialog>
    <ZDialog ref="operationDialog" v-model="showOperation" :title="operationTitle" width="48rem" :show-close="!saving" :close-on-click-modal="!saving" :close-on-press-escape="!saving">
      <template v-if="!operation">
        <p class="mt-0 text-z-sm text-z-text-secondary">
          本次调整 {{ operationSelection.length }} 个{{ tokenOperation ? ' New API Key' : '会话绑定' }}
        </p>
        <ZFormItem v-if="action === 'target'" :label="tokenOperation ? '目标账号' : '目标会话账号'" required>
          <ZSelect v-model="targetAccount" class="w-full" aria-label="目标账号" :title="targetAccount" placeholder="搜索账号名称、邮箱或 ID" filterable remote :loading="accountsLoading" :disabled="saving" :options="targetAccounts.map(account => ({ label: accountLabel(account.id), value: account.id, disabled: affinityTargetDisabled(account) }))" @query-change="loadTargetAccounts">
            <template #option="{ option }">
              <span :title="String(option.value)">{{ option.label }}</span>
            </template>
          </ZSelect>
          <div v-if="accountsError" role="alert" class="mt-2 flex items-center gap-2 text-z-xs text-z-error">
            {{ accountsError }}<ZButton size="small" :disabled="saving" @click="loadTargetAccounts()">
              重试
            </ZButton>
          </div>
        </ZFormItem>
        <ZFormItem v-if="tokenOperation && action === 'target'" class="my-3" label="永久绑定">
          <ZSwitch v-model="permanent" aria-label="永久绑定" :disabled="saving" />
          <p v-if="permanent" class="mb-0 text-z-xs text-z-text-secondary">
            并发满时按配置排队，无法等待或超时后临时分流，恢复后自动回切
          </p>
        </ZFormItem>
        <ul class="m-0 grid max-h-72 list-none gap-3 overflow-auto p-0">
          <li v-for="session in operationSelection" :key="key(session)" class="rounded-z-lg bg-z-bg-layout p-3">
            <p class="m-0 text-z-sm">
              {{ callerLabel(session) }}
            </p>
            <p class="my-1 break-all text-z-xs text-z-text-tertiary">
              {{ bindingContext(session) }}
            </p>
            <p class="mb-0 mt-1 break-all text-z-sm text-z-text-secondary">
              {{ currentTargetLabel(session) }} → {{ targetOutcomeLabel(selectedDirective, tokenOperation) }}
            </p>
          </li>
        </ul>
      </template>
      <template v-if="operation">
        <p class="mt-0" :title="operation.plan.directive.action === 'target' ? operation.plan.directive.accountId : undefined">
          {{ directiveLabel(operation.plan.directive, tokenOperation) }} · {{ operation.plan.items.length }} 个{{ tokenOperation ? ' New API Key' : '会话绑定' }}
        </p>
        <p class="text-z-sm text-z-text-secondary">
          预览有效至 {{ operation.plan.expiresAtDisplay }}，执行时复核账号范围和绑定版本，冲突项不会覆盖
        </p>
        <ul class="m-0 grid max-h-96 list-none gap-3 overflow-auto p-0">
          <li v-for="item in operation.plan.items" :key="key(item.session)" class="rounded-z-lg border border-z-border p-3">
            <p class="m-0 text-z-sm">
              {{ callerLabel(item.session) }}
            </p><p class="my-1 break-all text-z-xs text-z-text-tertiary">
              {{ bindingContext(item.session) }}
            </p><p class="my-1 break-all text-z-sm text-z-text-secondary">
              {{ currentTargetLabel(item.session) }} → {{ targetOutcomeLabel(operation.plan.directive, tokenOperation) }}
            </p>
            <p v-if="operation.results[key(item.session)]" class="m-0 text-z-sm" :class="operation.results[key(item.session)]!.status === 'applied' ? 'text-z-success' : 'text-z-error'" role="status">
              {{ operation.results[key(item.session)]!.status === 'applied' ? operationResultText(operation, item.session) : operation.results[key(item.session)]!.message }}{{ operation.results[key(item.session)]!.auditRecorded ? '' : '（审计待补写，请重试）' }}
            </p>
            <p v-else class="m-0 text-z-sm" :class="item.rejection ? 'text-z-error' : 'text-z-text-secondary'">
              {{ item.rejection ?? '待执行' }}
            </p>
          </li>
        </ul>
      </template>
      <p class="mb-0 text-z-sm text-z-text-secondary">
        {{ operationHint }}
      </p>
      <template #footer>
        <ZButton v-if="operation && !hasResults && operationSelection.length" :disabled="saving" @click="operation = null">
          返回修改
        </ZButton>
        <ZButton :disabled="saving" @click="showOperation = false">
          {{ hasResults ? '关闭' : '取消' }}
        </ZButton><ZButton v-if="!operation" type="primary" :loading="saving" :disabled="!canPreview" @click="preview">
          {{ permanent ? '保存永久绑定' : '预览变更' }}
        </ZButton><ZButton v-else-if="canApply" type="primary" :loading="saving" @click="apply">
          {{ hasResults ? '重试 / 补写审计' : '确认调整' }}
        </ZButton>
      </template>
    </ZDialog>
    <ZDialog v-model="showPermanent" :title="editingPermanent ? '修改永久绑定' : '新增永久绑定'" width="36rem" :show-close="!saving" :close-on-click-modal="!saving" :close-on-press-escape="!saving">
      <ZFormItem label="身份来源" required>
        <ZSelect v-model="permanentDraft.sourceId" aria-label="身份来源" class="w-full" filterable :options="sources.map(source => ({ label: source.name, value: source.id, disabled: !source.enabled }))" :disabled="!!editingPermanent || saving" />
      </ZFormItem>
      <ZFormItem label="New API 用户 ID" required>
        <ZInput v-model="permanentDraft.userId" :disabled="!!editingPermanent || saving" />
      </ZFormItem>
      <ZFormItem label="New API Token ID" required>
        <ZInput v-model="permanentDraft.tokenId" :disabled="!!editingPermanent || saving" />
      </ZFormItem>
      <ZFormItem label="当前 CPR Key ID" required>
        <ZInput v-model="permanentDraft.clientKeyId" placeholder="填写该来源的 CPR Key ID，用于校验账号范围" :disabled="saving" />
      </ZFormItem>
      <ZFormItem label="目标账号" required>
        <ZSelect v-model="permanentDraft.accountId" class="w-full" placeholder="搜索账号名称、邮箱或 ID" filterable remote :loading="accountsLoading" :disabled="saving" :options="targetAccounts.map(account => ({ label: accountLabel(account.id), value: account.id, disabled: affinityTargetDisabled(account) }))" @query-change="loadTargetAccounts" />
        <div v-if="accountsError" role="alert" class="text-z-error">
          {{ accountsError }} <ZButton size="small" @click="loadTargetAccounts()">
            重试
          </ZButton>
        </div>
      </ZFormItem>
      <template #footer>
        <ZButton v-if="editingPermanent" :disabled="saving" @click="confirmRemoval = true">
          解除绑定
        </ZButton>
        <ZButton :disabled="saving" @click="showPermanent = false">
          取消
        </ZButton>
        <ZButton type="primary" :loading="saving" :disabled="!permanentDraft.sourceId.trim() || !permanentDraft.userId.trim() || !permanentDraft.tokenId.trim() || !permanentDraft.clientKeyId.trim() || !permanentDraft.accountId" @click="savePermanent()">
          保存
        </ZButton>
      </template>
    </ZDialog>
    <ZConfirmDialog v-model="confirmRemoval" title="解除永久绑定" destructive confirm-text="确认解除" :loading="saving" @confirm="savePermanent(true)">
      <p v-if="editingPermanent" class="m-0 break-all">
        解除 Token #{{ editingPermanent.identity.tokenId }} 与 {{ editingPermanent.accountName || editingPermanent.accountId }} 的绑定，恢复普通亲和并重新开始切换计数
      </p>
    </ZConfirmDialog>
    <ZDialog v-model="showSource" title="身份来源" width="32rem" :show-close="!saving" :close-on-click-modal="!saving" :close-on-press-escape="!saving">
      <ZFormItem label="名称" required>
        <ZInput v-model="source.name" aria-label="来源名称" :disabled="saving" maxlength="128" />
      </ZFormItem><ZFormItem label="启用">
        <ZSwitch v-model="source.enabled" aria-label="启用来源" :disabled="saving" />
      </ZFormItem><p class="break-all font-mono text-z-xs text-z-text-tertiary">
        {{ source.id }}
      </p><p class="text-z-sm text-z-text-secondary">
        停用后，关联 CPR Key 的新请求将无法通过认证；重新启用后恢复
      </p>
      <template #footer>
        <ZButton :disabled="saving" @click="showSource = false">
          取消
        </ZButton><ZButton type="primary" :loading="saving" :disabled="!source.name.trim()" @click="saveSource">
          保存
        </ZButton>
      </template>
    </ZDialog>
  </div>
</template>
