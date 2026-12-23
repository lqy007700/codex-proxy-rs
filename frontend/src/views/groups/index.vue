<script setup lang="ts">
import { ZCard, ZCheckbox, ZConfirmDialog, ZPagination, ZTable } from '@codex-proxy/ui'
import { BotOff, Filter, ImageOff } from '@lucide/vue'
import AppPageHeader from '@/components/AppPageHeader.vue'
import TableWidthControl from '@/components/TableWidthControl.vue'
import { usePageSelection } from '@/composables/usePageSelection'
import { useTableWidths } from '@/composables/useTableWidths'
import AccountGroupActions from './components/AccountGroupActions.vue'
import AccountGroupFilters from './components/AccountGroupFilters.vue'
import AccountGroupFormModal from './components/AccountGroupFormModal.vue'
import AccountGroupMetricsCell from './components/AccountGroupMetricsCell.vue'
import { useAccountGroups } from './composables/useAccountGroups'
import { accountGroupColumns } from './constants'

const {
  groups,
  loading,
  pagination,
  searchQuery,
  showFormModal,
  showDeleteModal,
  showBatchDeleteModal,
  showDisableModal,
  selectedIds,
  editingGroup,
  pendingDeleteGroup,
  pendingDisableGroup,
  deleteCount,
  form,
  saving,
  deleting,
  batchDeleting,
  disabling,
  updatingStatusGroupIds,
  referencedKeyNames,
  openCreate,
  openEdit,
  save,
  requestToggle,
  confirmDisable,
  requestDelete,
  confirmDelete,
  confirmBatchDelete,
  handlePageChange,
  handlePageSizeChange,
} = useAccountGroups()

const { allSelected, indeterminate, selectedRowKeys, toggleSelection, toggleAll }
  = usePageSelection(groups, selectedIds)
const { sizedColumns, widthControl, vTableWidths } = useTableWidths(accountGroupColumns, 'groups')
</script>

<template>
  <div class="flex h-full min-h-0 w-full flex-col overflow-hidden">
    <AppPageHeader
      title="分组管理"
      description="将账号归类管理，并为每个 API 密钥指定可使用的账号"
    />

    <ZCard
      class="mt-5 flex h-[calc(100dvh-136px)] min-h-125 flex-col"
    >
      <template #header>
        <AccountGroupFilters
          v-model:search="searchQuery"
          :batch-deleting="batchDeleting"
          :selected-count="selectedIds.size"
          @create="openCreate"
          @delete-selected="showBatchDeleteModal = true"
        >
          <TableWidthControl :control="widthControl" />
        </AccountGroupFilters>
      </template>

      <template #body>
        <div class="flex h-full min-h-0 flex-col">
          <ZTable
            v-table-widths
            class="min-h-0 flex-1"
            :columns="sizedColumns"
            :data="groups"
            :loading="loading"
            :selected-row-keys="selectedRowKeys"
            empty-text="暂无分组，请点击创建分组创建"
          >
            <template #header-selection>
              <ZCheckbox
                :model-value="allSelected"
                :indeterminate="indeterminate"
                aria-label="选择当前页分组"
                @update:model-value="toggleAll"
              />
            </template>
            <template #selection="{ row }">
              <ZCheckbox
                :model-value="selectedIds.has(row.id)"
                aria-label="选择分组"
                @update:model-value="toggleSelection(row.id)"
              />
            </template>
            <template #identity="{ row }">
              <div class="grid min-w-0 gap-1">
                <div class="flex min-w-0 flex-wrap items-center gap-2">
                  <strong class="truncate text-z text-z-text">
                    {{ row.name }}
                  </strong>
                  <span
                    v-if="!row.allowImageGeneration"
                    class="inline-flex size-4 shrink-0 items-center justify-center rounded-full bg-z-fill-tertiary text-z-text-tertiary"
                    title="生图已关闭"
                    role="img"
                    aria-label="生图已关闭"
                  >
                    <ImageOff class="size-3" stroke-width="2.2" aria-hidden="true" />
                  </span>
                  <span
                    v-if="!row.allowSubagents"
                    class="inline-flex size-4 shrink-0 items-center justify-center rounded-full bg-z-fill-tertiary text-z-text-tertiary"
                    title="协作子代理已关闭"
                    role="img"
                    aria-label="协作子代理已关闭"
                  >
                    <BotOff class="size-3" stroke-width="2.2" aria-hidden="true" />
                  </span>
                  <span
                    v-if="row.modelAccess.mode !== 'all'"
                    class="inline-flex size-4 shrink-0 items-center justify-center rounded-full bg-z-fill-tertiary text-z-text-tertiary"
                    :title="row.modelAccess.mode === 'allowlist' ? '已配置模型白名单' : '已配置模型黑名单'"
                    role="img"
                    :aria-label="row.modelAccess.mode === 'allowlist' ? '已配置模型白名单' : '已配置模型黑名单'"
                  >
                    <Filter class="size-3" stroke-width="2.2" aria-hidden="true" />
                  </span>
                </div>
                <span v-if="row.description" class="truncate text-z-xs font-emphasis text-z-text-quaternary">
                  {{ row.description }}
                </span>
              </div>
            </template>

            <template #color="{ row }">
              <span
                class="mx-auto block size-4 rounded-sm"
                :style="{ backgroundColor: row.color }"
                :title="row.color"
                :aria-label="`分组颜色 ${row.color}`"
              />
            </template>

            <template #enabled="{ row }">
              <span
                class="inline-flex h-6 items-center rounded-lg px-2 text-z-xs font-bold"
                :class="row.enabled
                  ? 'bg-z-success-container text-z-success-on-container'
                  : 'bg-z-fill-tertiary text-z-text-quaternary'"
              >
                {{ row.enabled ? '已启用' : '已禁用' }}
              </span>
            </template>

            <template #accountCount="{ row }">
              <AccountGroupMetricsCell :group="row" kind="accounts" />
            </template>

            <template #capacity="{ row }">
              <AccountGroupMetricsCell :group="row" kind="capacity" />
            </template>

            <template #usage="{ row }">
              <AccountGroupMetricsCell :group="row" kind="usage" />
            </template>

            <template #actions="{ row }">
              <AccountGroupActions
                :group="row"
                :deleting="deleting"
                :updating-status="updatingStatusGroupIds.has(row.id)"
                @edit="openEdit"
                @toggle="requestToggle"
                @delete="requestDelete"
              />
            </template>
          </ZTable>
          <ZPagination
            v-bind="pagination"
            :disabled="loading"
            @current-change="handlePageChange"
            @size-change="handlePageSizeChange"
          />
        </div>
      </template>
    </ZCard>

    <AccountGroupFormModal
      v-model="showFormModal"
      v-model:form="form"
      :group="editingGroup"
      :saving="saving"
      @save="save"
    />

    <ZConfirmDialog
      v-model="showBatchDeleteModal"
      title="确认删除"
      description="删除后这些分组将立即失效，此操作不可撤销"
      destructive
      confirm-text="确认删除"
      :loading="batchDeleting"
      @confirm="confirmBatchDelete"
    >
      <p class="m-0">
        确定删除选中的 {{ deleteCount }} 个分组吗？账号本身不会被删除
      </p>
    </ZConfirmDialog>

    <ZConfirmDialog
      v-model="showDisableModal"
      title="禁用账号分组"
      description="禁用后，使用该分组的 API 密钥将无法再使用其中的账号"
      confirm-text="确认禁用"
      :loading="disabling"
      @confirm="confirmDisable"
    >
      <p class="m-0">
        确定禁用“{{ pendingDisableGroup?.name }}”吗？
      </p>
      <p v-if="referencedKeyNames.length > 0" class="mt-2 mb-0 text-z-warning-text">
        将影响 {{ referencedKeyNames.length }} 个 API 密钥：{{ referencedKeyNames.join('、') }}
      </p>
      <p v-else-if="pendingDisableGroup?.clientKeyCount" class="mt-2 mb-0 text-z-warning-text">
        将影响 {{ pendingDisableGroup.clientKeyCount }} 个 API 密钥
      </p>
    </ZConfirmDialog>

    <ZConfirmDialog
      v-model="showDeleteModal"
      title="删除账号分组"
      description="删除后该分组将立即失效，此操作不可撤销"
      destructive
      confirm-text="确认删除"
      :loading="deleting"
      @confirm="confirmDelete"
    >
      <p class="m-0">
        确定删除“{{ pendingDeleteGroup?.name || '该分组' }}”吗？账号本身不会被删除
      </p>
    </ZConfirmDialog>
  </div>
</template>
