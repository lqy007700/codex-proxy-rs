<script setup lang="ts">
import type { EChartsOption } from 'echarts'
import type { EChartsType } from 'echarts/core'
import { useElementVisibility, useResizeObserver } from '@vueuse/core'
import { init } from 'echarts/core'
import { computed, onBeforeUnmount, useTemplateRef, watch } from 'vue'

import '@/plugins/echarts'

const props = withDefaults(
  defineProps<{
    option: EChartsOption
    height?: number
  }>(),
  {
    height: 240,
  },
)

const chartElement = useTemplateRef<HTMLElement>('chart')
const visible = useElementVisibility(chartElement, { initialValue: true })
let instance: EChartsType | undefined

const style = computed(() => ({
  height: `${props.height}px`,
}))

function applyOption(option: EChartsOption) {
  // 切换指标时完整替换配置，避免沿用上一组坐标轴、图例或提示信息
  instance?.setOption(option, true)
}

watch(() => props.option, applyOption, { flush: 'post' })

// 只跟踪可见图表。重新进入视口时 ResizeObserver 会报告当前尺寸。
useResizeObserver(() => visible.value ? chartElement.value : null, ([entry]) => {
  const element = chartElement.value
  if (!element || !entry || entry.target !== element)
    return

  const width = Math.round(entry.contentRect.width)
  const height = Math.round(entry.contentRect.height)
  if (!width || !height)
    return

  if (!instance) {
    instance = init(element, undefined, { renderer: 'canvas', width, height })
    applyOption(props.option)
    return
  }

  if (instance.getWidth() === width && instance.getHeight() === height)
    return

  instance.resize({ width, height })
  // resize 先调整画布，坐标轴默认到下一帧才绘制，缩小时会短暂裁掉末端刻度。
  instance.getZr().flush()
})

onBeforeUnmount(() => instance?.dispose())
</script>

<template>
  <div ref="chart" class="w-full min-w-0" :style="style" />
</template>
