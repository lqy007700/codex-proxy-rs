<script setup lang="ts">
import type { WidthControl } from '@/composables/useTableWidths'
import { ZIconButton } from '@codex-proxy/ui'
import { Check, RotateCcw, Ruler, X } from '@lucide/vue'
import { onKeyStroke, useResizeObserver } from '@vueuse/core'
import { shallowRef, watch } from 'vue'
import { maxColumnWidth } from '@/composables/useTableWidths'

const props = defineProps<{ control: WidthControl }>()
type Handle = WidthControl['handles'][number]
const drag = shallowRef<{ handle: Handle, pointer: number, x: number, left: number, top: number, height: number, initial: number, width: number }>()

function clamp(handle: Handle, width: number) {
  return Math.round(Math.max(handle.min, Math.min(width, maxColumnWidth)))
}

function start(event: PointerEvent, handle: Handle) {
  if (event.button !== 0 || drag.value)
    return
  const target = event.currentTarget as HTMLElement
  target.setPointerCapture(event.pointerId)
  const { top, left, width } = handle.cell.getBoundingClientRect()
  const bottom = Math.min(handle.viewport.getBoundingClientRect().bottom, handle.cell.closest('table')!.getBoundingClientRect().bottom)
  drag.value = {
    handle,
    pointer: event.pointerId,
    x: event.clientX,
    left,
    top,
    height: bottom - top,
    initial: width,
    width,
  }
}

function move(event: PointerEvent) {
  const current = drag.value
  if (current?.pointer === event.pointerId) {
    drag.value = {
      ...current,
      width: clamp(current.handle, current.initial + event.clientX - current.x),
    }
  }
}

function end(event: PointerEvent) {
  move(event)
  const current = drag.value
  if (current?.pointer === event.pointerId) {
    if (event.clientX !== current.x)
      props.control.resize(current.handle.key, current.width)
    drag.value = undefined
  }
}

function adjust(handle: Handle, delta: number) {
  props.control.resize(handle.key, clamp(handle, handle.cell.offsetWidth + delta))
}

const measured = shallowRef(new Map<Element, number>())
useResizeObserver(() => props.control.editing
  ? props.control.handles.map(handle => handle.cell)
  : [], (entries) => {
  const next = new Map(measured.value)
  for (const entry of entries)
    next.set(entry.target, Math.round(entry.borderBoxSize[0]!.inlineSize))
  measured.value = next
})

onKeyStroke('Escape', () => {
  if (props.control.editing)
    props.control.cancel()
})
watch(() => props.control.editing, () => {
  drag.value = undefined
  measured.value = new Map()
})
</script>

<template>
  <ZIconButton v-if="!control.editing" aria-label="调整列宽" :disabled="!control.handles.length" @click="control.start">
    <Ruler class="size-4" />
  </ZIconButton>
  <div v-else class="inline-flex shrink-0 items-center gap-1" role="group" aria-label="调整列宽">
    <ZIconButton aria-label="保存列宽" class="text-z-primary-text" @click="control.finish">
      <Check class="size-4" />
    </ZIconButton>
    <ZIconButton aria-label="恢复默认列宽" @click="control.reset">
      <RotateCcw class="size-4" />
    </ZIconButton>
    <ZIconButton aria-label="取消调整列宽" @click="control.cancel">
      <X class="size-4" />
    </ZIconButton>
    <Teleport v-for="handle in control.handles" :key="handle.key" :to="handle.cell">
      <span
        role="slider" tabindex="0" aria-orientation="horizontal"
        :aria-label="`调整${handle.label}列宽`" :aria-valuenow="measured.get(handle.cell) ?? handle.cell.offsetWidth" :aria-valuemin="handle.min" :aria-valuemax="maxColumnWidth"
        class="absolute inset-y-0 right-0 flex w-3 touch-none items-center justify-center cursor-col-resize select-none text-z-primary-text hover:bg-z-primary/10 focus-visible:outline"
        @pointerdown.prevent.stop="start($event, handle)"
        @pointermove="move"
        @pointerup="end"
        @lostpointercapture="drag = undefined"
        @keydown.left.prevent.stop="adjust(handle, -8)"
        @keydown.right.prevent.stop="adjust(handle, 8)"
        @keydown.home.prevent.stop="control.resize(handle.key, handle.min)"
        @keydown.end.prevent.stop="control.resize(handle.key, maxColumnWidth)"
      >
        <span class="h-5 w-1 border-x border-current" />
      </span>
    </Teleport>
    <Teleport v-if="drag" to="body">
      <div class="pointer-events-none fixed z-50 w-px bg-z-primary" :style="{ top: `${drag.top}px`, left: `${drag.left + drag.width}px`, height: `${drag.height}px` }">
        <span class="absolute bottom-full -translate-x-1/2 rounded-z bg-z-primary px-2 py-1 text-z-xs whitespace-nowrap text-white">{{ Math.round(drag.width) }} px</span>
      </div>
    </Teleport>
  </div>
</template>
