<script setup lang="ts">
import { ZButton, ZDialog, ZSegmented } from '@codex-proxy/ui'
import { computed } from 'vue'
import { RouterLink } from 'vue-router'
import { useUsageRecordDetail } from '../composables/useUsageRecordDetail'
import UsageDetailState from './UsageDetailState.vue'
import UsageErrorDetail from './UsageErrorDetail.vue'
import UsageRecordDetail from './UsageRecordDetail.vue'
import UsageReplayDiagnosis from './UsageReplayDiagnosis.vue'

const { visible, activeId, record, replay, isError, loading, error, open, load, cancel } = useUsageRecordDetail()
const options = computed(() => {
  const pair = replay.value
  if (!pair?.recovery)
    return []
  return [
    {
      value: pair.failure.id,
      label: '续写失败',
    },
    {
      value: pair.recovery.id,
      label: pair.verified
        ? '恢复请求'
        : '候选请求',
    },
  ]
})

const title = computed(() => {
  if (options.value.length)
    return '请求详情'
  return isError.value
    ? '错误详情'
    : '使用记录详情'
})

function switchRequest(value: string | number) {
  void load(String(value))
}

defineExpose({ open })
</script>

<template>
  <ZDialog
    v-model="visible"
    :title="title"
    description="请求状态、耗时与上下文"
    :type="isError && !options.length ? 'danger' : 'info'"
    width="64rem"
    @close="cancel"
  >
    <div class="grid min-w-0">
      <div v-if="replay?.verified" class="min-w-0 pb-4">
        <UsageReplayDiagnosis :replay="replay" />
      </div>
      <div v-if="options.length" class="sticky top-0 z-10 flex min-w-0 justify-end bg-z-modal-bg pb-4">
        <ZSegmented class="w-full sm:w-auto" :model-value="activeId" aria-label="切换关联请求" :options="options" @update:model-value="switchRequest" />
      </div>
      <UsageDetailState v-if="loading || error" :variant="isError ? 'error' : 'request'" :loading="loading" :error="error" @retry="load(activeId)" />
      <UsageErrorDetail v-else-if="record && isError" :record="record" :active="visible && !loading" />
      <UsageRecordDetail v-else-if="record" :record="record" :active="visible && !loading" />
    </div>

    <template #footer>
      <RouterLink
        v-if="record?.callerIdentity?.mode === 'newApi'"
        :to="{ path: '/affinity', query: { sourceId: record.callerIdentity.sourceId, userId: record.callerIdentity.userId, tokenId: record.callerIdentity.tokenId, ...(record.provider ? { provider: record.provider } : {}) } }"
        class="mr-auto text-z-sm text-z-link"
      >
        查看调用方亲和
      </RouterLink>
      <ZButton type="primary" @click="visible = false">
        关闭
      </ZButton>
    </template>
  </ZDialog>
</template>
