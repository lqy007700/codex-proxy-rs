<script setup lang="ts">
import type { Account, AccountModelTestDetail } from '@/api'
import { useTableColumns, ZCard, ZCheckbox, ZConfirmDialog, ZIconButton, ZPagination, ZSegmented, ZTable, ZTableColumnSettings } from '@codex-proxy/ui'
import { Activity, ChevronDown } from '@lucide/vue'
import { ref, shallowRef } from 'vue'

import AccountPlanBadge from '@/components/account/AccountPlanBadge.vue'
import AccountGroupMarks from '@/components/AccountGroupMarks.vue'
import AppPageHeader from '@/components/AppPageHeader.vue'
import LastUsedAtCell from '@/components/LastUsedAtCell.vue'
import ProviderIconGroup from '@/components/ProviderIconGroup.vue'
import TableWidthControl from '@/components/TableWidthControl.vue'
import { useAccountGroupCatalog } from '@/composables/useAccountGroupCatalog'
import { useTableWidths } from '@/composables/useTableWidths'
import { accountCompactIdentityLabel } from '@/utils/accountIdentity'
import AccountCreateModal from './components/account-create-modal/index.vue'
import AccountImportTasks from './components/account-import-tasks/index.vue'
import AccountQuotaPanel from './components/account-quota-panel/index.vue'
import AccountQuotaSummaryCell from './components/account-quota-summary-cell/index.vue'
import AccountStatusBadge from './components/account-status-badge/index.vue'
import AccountBatchEditModal from './components/AccountBatchEditModal.vue'
import AccountConcurrencyModal from './components/AccountConcurrencyModal.vue'
import AccountConnectionTestModal from './components/AccountConnectionTestModal.vue'
import AccountEditModal from './components/AccountEditModal.vue'
import AccountFilters from './components/AccountFilters.vue'
import AccountIdentityCell from './components/AccountIdentityCell.vue'
import AccountModelTestHistory from './components/AccountModelTestHistory.vue'
import AccountModelTestModal from './components/AccountModelTestModal.vue'
import AccountProxyCell from './components/AccountProxyCell.vue'
import AccountSchedulingSwitch from './components/AccountSchedulingSwitch.vue'
import AccountTableActions from './components/AccountTableActions.vue'
import AccountUsagePanel from './components/AccountUsagePanel.vue'
import AccountWebSocketDegradedIndicator from './components/AccountWebSocketDegradedIndicator.vue'
import { useAccountBatchEditor } from './composables/useAccountBatchEditor'
import { useAccountConnectionTest } from './composables/useAccountConnectionTest'
import { useAccountEditor } from './composables/useAccountEditor'
import { useAccountImportTasks } from './composables/useAccountImportTasks'
import { useAccountMutations } from './composables/useAccountMutations'
import { useAccountsQuery } from './composables/useAccountsQuery'
import { useAccountsTable } from './composables/useAccountsTable'
import { accountColumns } from './constants'

const section = ref('accounts')
const sectionOptions = [
  { label: '账号列表', value: 'accounts' },
  { label: '降智测试', value: 'model-tests' },
]
const modelTestAccount = shallowRef<Account>()
const modelTestSeed = shallowRef<AccountModelTestDetail>()
const modelTestOpen = ref(false)
const modelTestDialogKey = ref(0)
const modelTestSubmitted = ref(0)
const historyAccountId = ref<string>()
const historyAccountName = ref('')

function openModelTest(account: Account, seed?: AccountModelTestDetail) {
  modelTestAccount.value = account
  modelTestSeed.value = seed
  modelTestDialogKey.value += 1
  modelTestOpen.value = true
}

function openModelTestHistory(account: Account) {
  modelTestOpen.value = false
  historyAccountId.value = account.id
  historyAccountName.value = accountCompactIdentityLabel(account)
  section.value = 'model-tests'
}

const concurrencyAccount = shallowRef<Account | null>(null)
const showConcurrency = shallowRef(false)
function openConcurrency(account: Account) {
  concurrencyAccount.value = account
  showConcurrency.value = true
}

const selectedIds = ref<Set<string>>(new Set())
const { visibleColumns, columnOptions, setColumnVisible, setColumnOrder, resetColumns } = useTableColumns(accountColumns, 'accounts')
const { sizedColumns, widthControl, vTableWidths } = useTableWidths(visibleColumns, 'accounts')
const {
  loading,
  accounts,
  loadAccounts,
  refreshAccountsSilently,
  searchQuery,
  providerQuery,
  statusQuery,
  groupQuery,
  sort,
  accountPagination,
  replaceAccount,
  handlePageChange,
  handlePageSizeChange,
  handleSortChange,
} = useAccountsQuery()

const {
  groups,
  loading: groupsLoading,
  loadGroups,
} = useAccountGroupCatalog()

const importTasks = useAccountImportTasks({
  reload: () => Promise.all([
    loadAccounts(),
    loadGroups(),
  ]),
})
const {
  open: showImportTasks,
  tasks: recentImportTasks,
  selectedId: importTaskId,
  detail: importTaskDetail,
  loading: loadingImportTasks,
  stopping: stoppingImportTask,
  error: importTaskError,
  activeCount: activeImportCount,
} = importTasks

const {
  showCreateModal,
  showDeleteModal,
  showSingleDeleteModal,
  pendingDeleteAccount,
  deleteCount,
  recoveringAccountIds,
  refreshingAccountIds,
  refreshingQuotaAccountIds,
  downloadingCatalogAccountIds,
  togglingSchedulingAccountIds,
  deletingAccount,
  creatingAccount,
  authorizingOAuth,
  authorization,
  authorizationCallback,
  batchDeleting,
  exportingAccounts,
  exportDisabledReason,
  reauthorizingAccount,
  createForm,
  handleCreate,
  handleAuthorizeOAuth,
  openCreateAccount,
  clearCreate,
  openReauthorizeAccount,
  requestDeleteAccount,
  handleDelete,
  handleBatchDelete,
  handleExportAccounts,
  handleDownloadModelCatalog,
  handleRecover,
  handleRefresh,
  handleRefreshQuota,
  handleQuotaReset,
  handleToggleScheduling,
} = useAccountMutations({
  onImportTaskCreated: importTasks.created,
  accounts,
  selectedIds,
  reload: () => Promise.all([
    loadAccounts(),
    loadGroups(),
  ]),
  replaceAccount,
})

const {
  showConnectionTestModal,
  testingAccount,
  connectionTestStatus,
  connectionTestModel,
  connectionTestLogs,
  connectionTestError,
  connectionTestStartedAt,
  connectionTestFinishedAt,
  connectionTestDurationMs,
  testingConnectionIds,
  loadingConnectionTestModels,
  refreshingConnectionTestModels,
  connectionTestSelectedModel,
  connectionTestModelOptions,
  connectionTestStatusView,
  quickTestConnection,
  openConnectionTest,
  handleRefreshConnectionTestModels,
  handleTestConnection,
} = useAccountConnectionTest({ reload: refreshAccountsSilently })

const {
  expandedAccountIds,
  allSelected,
  indeterminate,
  selectedRowKeys,
  expandedRowKeys,
  toggleSelection,
  toggleExpanded,
  toggleAll,
} = useAccountsTable(accounts, selectedIds)

const {
  showBatchEditModal,
  schedulingEnabled: batchSchedulingEnabled,
  schedulingRole: batchSchedulingRole,
  concurrencyLimit: batchConcurrencyLimit,
  weight: batchWeight,
  modelAccess: batchModelAccess,
  catalogAccountId: batchCatalogAccountId,
  editingCount: batchEditingCount,
  proxyMode: batchProxyMode,
  proxyId: batchProxyId,
  selectedGroupIds: batchGroupIds,
  saving: savingBatchEdit,
  open: openBatchEdit,
  save: saveBatchEdit,
} = useAccountBatchEditor({
  accounts,
  selectedIds,
  reloadAccounts: loadAccounts,
  reloadGroups: loadGroups,
})

const {
  apiKey: editingApiKey,
  oauthTransport: editingOAuthTransport,
  configurationLoading,
  configurationReady,
  showEditModal,
  editingAccount,
  displayName: editingDisplayName,
  fastMode: editingFastMode,
  notes: editingNotes,
  platformIcon: editingPlatformIcon,
  schedulingEnabled,
  schedulingRole: editingSchedulingRole,
  concurrencyLimit: editingConcurrencyLimit,
  weight: editingWeight,
  modelAccess: editingModelAccess,
  modelMappings: editingModelMappings,
  proxyMode: editingProxyMode,
  proxyId: editingProxyId,
  selectedGroupIds: editingGroupIds,
  saving: savingAccountEdit,
  open: openAccountEdit,
  save: saveAccountEdit,
  clearCredentials,
} = useAccountEditor({
  reloadAccounts: loadAccounts,
  reloadGroups: loadGroups,
})
</script>

<template>
  <div class="flex h-[calc(100dvh-3rem)] min-h-min! w-full flex-none! flex-col">
    <AppPageHeader
      title="账号管理"
      description="维护账号池，查看可用性、配额与使用状态"
    />

    <ZSegmented v-model="section" class="mt-4 self-start bg-(--z-input-bg)!" aria-label="账号管理分区" :options="sectionOptions" />

    <ZCard
      v-if="section === 'accounts'"
      class="mt-4 flex min-h-min flex-1 basis-0 flex-col"
    >
      <template #header>
        <AccountFilters
          v-model:search="searchQuery"
          v-model:status="statusQuery"
          v-model:provider="providerQuery"
          v-model:group="groupQuery"
          :groups="groups"
          :groups-loading="groupsLoading"
          :selected-count="selectedIds.size"
          :batch-deleting="batchDeleting"
          :exporting-accounts="exportingAccounts"
          :export-disabled-reason="exportDisabledReason"
          :has-import-tasks="recentImportTasks.length > 0"
          :active-import-count="activeImportCount"
          @import-tasks="showImportTasks = true"
          @delete-selected="showDeleteModal = true"
          @export-selected="handleExportAccounts"
          @create="openCreateAccount"
          @edit-selected="openBatchEdit"
        >
          <template #actions>
            <TableWidthControl :control="widthControl" />
            <ZTableColumnSettings
              :options="columnOptions"
              @change="setColumnVisible"
              @reorder="setColumnOrder"
              @reset="resetColumns(); widthControl.reset()"
            />
          </template>
        </AccountFilters>
      </template>

      <template #body>
        <div class="flex h-full min-h-0 flex-col">
          <ZTable
            v-table-widths
            class="min-h-48 flex-1 [--z-table-row-height:72px] contain-size"
            :columns="sizedColumns"
            :data="accounts"
            :loading="loading"
            :selected-row-keys="selectedRowKeys"
            :expanded-row-keys="expandedRowKeys"
            :sort="sort"
            empty-text="暂无账号数据"
            @sort-change="handleSortChange"
          >
            <template #expander="{ row }">
              <button
                type="button"
                class="inline-flex size-6 cursor-pointer items-center justify-center rounded-md border-0 bg-transparent text-z-text-secondary transition hover:bg-z-bg-text-hover hover:text-z-text"
                :title="expandedAccountIds.has(row.id) ? '收起统计' : '展开统计'"
                @click.stop="toggleExpanded(row.id)"
              >
                <ChevronDown
                  class="size-3.5 transition-transform"
                  :class="expandedAccountIds.has(row.id) ? '' : '-rotate-90'"
                />
              </button>
            </template>

            <template #header-selection>
              <ZCheckbox
                :model-value="allSelected"
                :indeterminate="indeterminate"
                aria-label="选择当前页账号"
                @update:model-value="toggleAll"
              />
            </template>

            <template #selection="{ row }">
              <ZCheckbox
                :model-value="selectedIds.has(row.id)"
                aria-label="选择账号"
                @update:model-value="toggleSelection(row.id)"
              />
            </template>

            <template #identity="{ row }">
              <AccountIdentityCell :account="row" show-notes name-only>
                <template #meta>
                  <span
                    class="shrink-0 whitespace-nowrap font-mono text-[10px] font-emphasis tabular-nums text-z-text-quaternary"
                    :title="`并发 ${row.concurrencyLimit ?? '默认'} · 权重 ${row.weight}`"
                  >
                    {{ row.concurrencyLimit ?? '默认' }}/{{ row.weight }}
                  </span>
                </template>
              </AccountIdentityCell>
            </template>

            <template #provider="{ row }">
              <ProviderIconGroup
                :platform-icon="row.platformIcon"
                :provider="row.provider"
                :authentication-kind="row.authenticationKind"
              />
            </template>

            <template #outboundProxy="{ row }">
              <AccountProxyCell :proxy="row.outboundProxySummary" :endpoint="row.outboundProxyEndpoint" />
            </template>

            <template #status="{ row }">
              <div class="-mr-3 flex items-center gap-1">
                <AccountSchedulingSwitch
                  :enabled="row.enabled"
                  :pending="togglingSchedulingAccountIds.has(row.id)"
                  :account-label="accountCompactIdentityLabel(row)"
                  @toggle="handleToggleScheduling(row)"
                />
                <AccountStatusBadge
                  :status="row.status"
                  :error-reason="row.errorReason"
                  :error-message="row.errorMessage"
                  :rate-limit-recovery-display="row.quota.rateLimitRecoveryDisplay"
                  :rate-limit-reason="row.quota.rateLimitReason"
                  :protection-rules="row.quota.protectionRules"
                  :recovery-probe-required="row.quota.recoveryProbeRequired"
                  :next-refresh-at="row.nextRefreshAt"
                  :next-refresh-at-display="row.nextRefreshAtDisplay"
                />
                <ZIconButton
                  size="small"
                  title="测试连接"
                  :aria-label="`${accountCompactIdentityLabel(row)} 的测试连接`"
                  :loading="testingConnectionIds.has(row.id)"
                  @click.stop="quickTestConnection(row)"
                >
                  <Activity class="size-4 text-z-link" />
                </ZIconButton>
                <AccountWebSocketDegradedIndicator v-if="row.websocketDegraded" />
              </div>
            </template>

            <template #planType="{ row }">
              <div class="flex min-w-0 justify-center">
                <AccountPlanBadge :authentication-kind="row.authenticationKind" :plan-type="row.planType" :plan-type-display="row.planTypeDisplay" />
              </div>
            </template>

            <template #usage="{ row }">
              <AccountQuotaSummaryCell :account="row" @show-concurrency="openConcurrency(row)" />
            </template>

            <template #groups="{ row }">
              <div class="flex w-full justify-center">
                <AccountGroupMarks :groups="row.groups" />
              </div>
            </template>

            <template #lastUsedAt="{ row }">
              <LastUsedAtCell :value="row.usage.lastUsedAt" :display="row.usage.lastUsedAtDisplay" :full-display="row.usage.lastUsedAtFullDisplay" />
            </template>

            <template #actions="{ row }">
              <AccountTableActions
                :account="row"
                :deleting="deletingAccount"
                :downloading-catalog="downloadingCatalogAccountIds.has(row.id)"
                :recovering="recoveringAccountIds.has(row.id)"
                :refreshing="refreshingAccountIds.has(row.id)"
                :testing="testingConnectionIds.has(row.id)"
                @edit="openAccountEdit"
                @delete="requestDeleteAccount"
                @download-model-catalog="handleDownloadModelCatalog"
                @recover="handleRecover"
                @refresh="handleRefresh"
                @reauthorize="openReauthorizeAccount"
                @test="openConnectionTest"
                @model-test="openModelTest"
              />
            </template>

            <template #expanded="{ row }">
              <div class="grid items-stretch gap-3 p-4 lg:grid-cols-[1.05fr_2.45fr] xl:min-h-77">
                <AccountQuotaPanel
                  :account="row"
                  :refreshing="refreshingQuotaAccountIds.has(row.id)"
                  @account-updated="void replaceAccount($event)"
                  @quota-reset="handleQuotaReset"
                  @refresh-quota="handleRefreshQuota"
                />
                <AccountUsagePanel :account="row" />
              </div>
            </template>
          </ZTable>
          <ZPagination
            v-bind="accountPagination"
            :disabled="loading"
            @current-change="handlePageChange"
            @size-change="handlePageSizeChange"
          />
        </div>
      </template>
    </ZCard>

    <AccountModelTestHistory
      v-else
      v-model:account-id="historyAccountId"
      :account-name="historyAccountName"
      :submitted="modelTestSubmitted"
      @rerun="openModelTest"
    />
    <AccountModelTestModal
      v-if="modelTestAccount"
      :key="modelTestDialogKey"
      v-model="modelTestOpen"
      :account="modelTestAccount"
      :seed="modelTestSeed"
      @history="openModelTestHistory"
      @started="modelTestSubmitted += 1"
    />

    <AccountConcurrencyModal v-model="showConcurrency" :account="concurrencyAccount" />

    <AccountConnectionTestModal
      v-model="showConnectionTestModal"
      v-model:selected-model="connectionTestSelectedModel"
      :account="testingAccount"
      :duration-ms="connectionTestDurationMs"
      :error="connectionTestError"
      :finished-at="connectionTestFinishedAt"
      :loading-models="loadingConnectionTestModels"
      :refreshing-models="refreshingConnectionTestModels"
      :logs="connectionTestLogs"
      :model="connectionTestModel"
      :model-options="connectionTestModelOptions"
      :started-at="connectionTestStartedAt"
      :status="connectionTestStatus"
      :status-view="connectionTestStatusView"
      @refresh-models="handleRefreshConnectionTestModels()"
      @test="handleTestConnection()"
    />

    <AccountImportTasks
      v-model="showImportTasks"
      :tasks="recentImportTasks"
      :selected-id="importTaskId"
      :detail="importTaskDetail"
      :loading="loadingImportTasks"
      :stopping="stoppingImportTask"
      :error="importTaskError"
      @select="importTasks.select"
      @stop="importTasks.stop"
      @after-leave="importTasks.refresh(true)"
      @view-accounts="showImportTasks = false; loadAccounts()"
    />

    <AccountCreateModal
      v-model="showCreateModal"
      v-model:form="createForm"
      v-model:callback="authorizationCallback"
      :authorization="authorization"
      :account="reauthorizingAccount"
      :groups="groups"
      :groups-loading="groupsLoading"
      :oauth-loading="authorizingOAuth"
      :reauthorizing="Boolean(reauthorizingAccount)"
      :saving="creatingAccount"
      @create="handleCreate"
      @generate-oauth="handleAuthorizeOAuth"
      @after-leave="clearCreate"
    />

    <AccountEditModal
      v-model="showEditModal"
      v-model:display-name="editingDisplayName"
      v-model:fast-mode="editingFastMode"
      v-model:api-key="editingApiKey"
      v-model:oauth-transport="editingOAuthTransport"
      v-model:notes="editingNotes"
      v-model:platform-icon="editingPlatformIcon"
      v-model:enabled="schedulingEnabled"
      v-model:concurrency-limit="editingConcurrencyLimit"
      v-model:weight="editingWeight"
      v-model:scheduling-role="editingSchedulingRole"
      v-model:model-access="editingModelAccess"
      v-model:model-mappings="editingModelMappings"
      v-model:proxy-mode="editingProxyMode"
      v-model:proxy-id="editingProxyId"
      v-model:selected-group-ids="editingGroupIds"
      :configuration-loading="configurationLoading"
      :configuration-ready="configurationReady"
      :account="editingAccount"
      :groups="groups"
      :groups-loading="groupsLoading"
      :saving="savingAccountEdit"
      @save="saveAccountEdit"
      @after-leave="clearCredentials"
    />

    <AccountBatchEditModal
      v-model="showBatchEditModal"
      v-model:enabled="batchSchedulingEnabled"
      v-model:concurrency-limit="batchConcurrencyLimit"
      v-model:weight="batchWeight"
      v-model:scheduling-role="batchSchedulingRole"
      v-model:model-access="batchModelAccess"
      v-model:proxy-mode="batchProxyMode"
      v-model:proxy-id="batchProxyId"
      v-model:selected-group-ids="batchGroupIds"
      :catalog-account-id="batchCatalogAccountId"
      :selected-count="batchEditingCount"
      :groups="groups"
      :groups-loading="groupsLoading"
      :saving="savingBatchEdit"
      @save="saveBatchEdit"
    />

    <ZConfirmDialog
      v-model="showDeleteModal"
      title="确认删除"
      description="删除后该账号将不再参与调度，此操作不可撤销"
      destructive
      confirm-text="确认删除"
      :loading="batchDeleting"
      @confirm="handleBatchDelete"
    >
      <p class="m-0">
        确定要删除选中的 {{ deleteCount }} 个账号吗？此操作不可撤销
      </p>
    </ZConfirmDialog>

    <ZConfirmDialog
      v-model="showSingleDeleteModal"
      title="删除账号"
      description="删除后该账号将不再参与调度，此操作不可撤销"
      destructive
      confirm-text="确认删除"
      :loading="deletingAccount"
      @confirm="handleDelete"
    >
      <p class="m-0 wrap-anywhere">
        确定要删除
        {{
          pendingDeleteAccount?.email
            || pendingDeleteAccount?.accountId
            || pendingDeleteAccount?.id
            || '该账号'
        }}
        吗？
      </p>
    </ZConfirmDialog>
  </div>
</template>
