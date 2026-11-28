<script setup lang="ts">
import { ZPopover, ZScrollbar } from '@codex-proxy/ui'

import { useEventListener } from '@vueuse/core'
import { computed, shallowRef, useId, useTemplateRef, watch } from 'vue'

const props = withDefaults(defineProps<{
  notes: string
  summary?: string
  label?: string
  textClass?: string
}>(), {
  label: '账号备注',
  textClass: 'text-z-xs leading-4 text-z-text-tertiary',
})

const detailId = `account-notes-${useId()}`
const notesTextRef = useTemplateRef<HTMLSpanElement>('notesText')
const open = shallowRef(false)
const viewportTarget = computed(() => open.value ? window : null)

function updateOpen(nextOpen: boolean) {
  const text = notesTextRef.value
  // 紧凑账号标题省略邮箱域名时也允许查看完整内容。
  const shortened = props.summary !== undefined && props.summary !== props.notes
  open.value = nextOpen && Boolean(text && (shortened || text.scrollWidth > text.clientWidth))
}

function recheckOpen() {
  if (open.value)
    updateOpen(true)
}

useEventListener(viewportTarget, 'resize', recheckOpen)
watch(() => [props.notes, props.summary], recheckOpen, { flush: 'post' })
</script>

<template>
  <ZPopover
    :model-value="open"
    class="min-w-0 max-w-full"
    trigger="hover-click"
    placement="right"
    :offset="12"
    :hover-delay="240"
    @update:model-value="updateOpen"
  >
    <template #reference>
      <button
        type="button"
        class="inline-flex min-w-0 max-w-full touch-manipulation items-center rounded-z-sm border-0 bg-transparent p-0 text-left outline-none transition-colors hover:text-z-primary-text focus-visible:ring-2 focus-visible:ring-z-control-outline motion-reduce:transition-none"
        :class="[textClass, open ? 'text-z-primary-text' : '']"
        :aria-label="`查看${label}`"
        aria-haspopup="dialog"
        :aria-expanded="open"
        :aria-controls="open ? detailId : undefined"
      >
        <span ref="notesText" class="min-w-0 truncate">{{ summary ?? notes }}</span>
      </button>
    </template>

    <section :id="detailId" class="w-max max-w-[min(20rem,calc(100vw-1rem))] overflow-hidden rounded-z-lg" role="dialog" :aria-label="label">
      <ZScrollbar max-height="min(240px, calc(100dvh - 2rem))">
        <div class="px-3 py-2.5 text-z-sm leading-5 whitespace-pre-wrap text-z-text select-text wrap-anywhere">
          {{ notes }}
        </div>
      </ZScrollbar>
    </section>
  </ZPopover>
</template>
