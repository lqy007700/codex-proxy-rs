<script setup lang="ts">
import type { AccountModelTestPreview as Preview } from '../utils/modelTestPreview'
import type { AccountModelTestSummary } from '@/api'
import { useElementVisibility } from '@vueuse/core'
import { computed, shallowRef, useTemplateRef, watch } from 'vue'

import { getAccountModelTestDetail } from '@/api'
import { useRequestState } from '@/composables/useRequestState'
import { accountModelTestPreview } from '../utils/modelTestPreview'
import AccountModelTestPreview from './AccountModelTestPreview.vue'

const { record } = defineProps<{ record: AccountModelTestSummary }>()
const emit = defineEmits<{ enlarge: [preview: Preview] }>()
const container = useTemplateRef('container')
const visible = useElementVisibility(container)
const request = useRequestState()
const fetched = shallowRef(false)
const detailPreview = shallowRef<Preview>()
const preview = computed(() => record.status === 'succeeded' && record.kind === 'image'
  ? accountModelTestPreview({ id: record.id, hasImage: true, text: null })
  : detailPreview.value)

watch([
  visible,
  () => record.status,
], async ([inView, status]) => {
  if (!inView || status !== 'succeeded' || record.kind === 'image' || fetched.value)
    return

  fetched.value = true
  const requestId = request.start()
  try {
    const result = await getAccountModelTestDetail(record.id, { signal: request.signal, silent: true })
    if (request.isCurrent(requestId))
      detailPreview.value = accountModelTestPreview(result, { includeText: true })
  }
  catch {
    // 记录详情仍可单独打开，缩略图加载失败不打断列表
  }
  finally {
    request.finish(requestId)
  }
})
</script>

<template>
  <div ref="container" class="flex min-h-8 min-w-0 items-center">
    <button
      v-if="preview?.kind === 'text'"
      type="button"
      aria-label="查看完整结果"
      title="查看完整结果"
      class="block w-full min-w-0 cursor-pointer overflow-hidden rounded-z border-0 bg-z-fill-tertiary px-2.5 py-1.5 text-left outline-none transition-colors hover:bg-z-fill-secondary focus-visible:ring-2 focus-visible:ring-z-control-outline motion-reduce:transition-none [html[data-theme=light]_&]:bg-z-fill-quaternary [html[data-theme=light]_&]:hover:bg-z-fill-tertiary"
      @click="emit('enlarge', preview)"
    >
      <AccountModelTestPreview :preview="preview" thumbnail />
    </button>
    <div v-else-if="preview" class="relative h-[72px] w-32">
      <AccountModelTestPreview v-if="visible" :preview="preview" thumbnail />
      <button
        type="button"
        aria-label="放大预览"
        title="放大预览"
        class="absolute inset-0 cursor-zoom-in rounded-z border-0 bg-transparent p-0 outline-none focus-visible:ring-2 focus-visible:ring-z-control-outline"
        @click="emit('enlarge', preview)"
      />
    </div>
    <span v-else class="text-z-sm text-z-text-quaternary">—</span>
  </div>
</template>
