import type { TableColumn } from '@codex-proxy/ui'
import type { MaybeRefOrGetter, ObjectDirective } from 'vue'
import { useStorage } from '@vueuse/core'
import { computed, reactive, shallowRef, toValue } from 'vue'

type Widths = Map<string, number>
export const maxColumnWidth = 1600

function readWidths(value: string) {
  const widths: Widths = new Map()
  try {
    const parsed: unknown = JSON.parse(value)
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      for (const [key, width] of Object.entries(parsed)) {
        if (typeof width === 'number' && Number.isSafeInteger(width) && width > 0 && width <= maxColumnWidth)
          widths.set(key, width)
      }
    }
  }
  catch {
    // 列宽偏好损坏时仍使用原始列定义和独立的显隐、顺序偏好。
  }
  return widths
}

function resizable<Row extends object>(column: TableColumn<Row>) {
  return !column.fixed && ![
    'selection',
    'expander',
    'index',
    'actions',
  ].includes(column.kind ?? '')
}

function minimum<Row extends object>(column: TableColumn<Row>) {
  return Math.max(64, column.minWidth ?? 0, column.kind === 'datetime'
    ? 160
    : 0)
}

export function useTableWidths<Row extends object>(source: MaybeRefOrGetter<TableColumn<Row>[]>, id: string) {
  const saved = useStorage(`codex-proxy:table-column-widths:${id}`, new Map<string, number>(), undefined, {
    shallow: true,
    writeDefaults: false,
    serializer: {
      read: readWidths,
      write: value => JSON.stringify(Object.fromEntries(value)),
    },
  })
  const draft = shallowRef<Widths>()
  const columns = computed(() => toValue(source))
  const sizedColumns = computed(() => {
    const widths = draft.value ?? saved.value
    if (!widths.size)
      return columns.value
    // 全部弹性列都被调整后，仍用另一列吸收多余空间，防止右侧操作区缩进表格中间。
    const flexible = columns.value.filter(column => resizable(column) && !column.fixedWidth && column.width === undefined)
    const last = [
      ...widths.keys(),
    ].at(-1)
    const fill = flexible.every(column => widths.has(column.key))
      ? flexible.find(column => column.key !== last) ?? flexible[0]
      : undefined
    return columns.value.map((column) => {
      const width = widths.get(column.key)
      if (!width || !resizable(column))
        return column
      const pixels = Math.max(minimum(column), width)
      return column === fill
        ? { ...column, minWidth: pixels }
        : { ...column, width: pixels }
    })
  })

  // 本地 ZTable 的空态会卸载表头。只跟踪当前表头，手柄随列移动，不进入排序按钮。
  const viewport = shallowRef<HTMLElement>()
  const headers = shallowRef<HTMLTableCellElement[]>([])
  function bindHeaders(root: HTMLElement) {
    viewport.value = root
    const cells = Array.from(root.querySelector('table')?.tHead?.rows[0]?.cells ?? [])
    if (cells.length !== headers.value.length || cells.some((cell, index) => cell !== headers.value[index]))
      headers.value = cells
  }
  const vTableWidths: ObjectDirective<HTMLElement> = {
    mounted: bindHeaders,
    updated: bindHeaders,
    beforeUnmount() {
      viewport.value = undefined
      headers.value = []
      draft.value = undefined
    },
  }
  const handles = computed(() => columns.value.flatMap((column, index) => {
    const cell = headers.value[index]
    if (!cell || !viewport.value || !resizable(column))
      return []
    return [
      {
        cell,
        viewport: viewport.value,
        key: column.key,
        label: column.label || column.key,
        min: minimum(column),
      },
    ]
  }))
  const widthControl = reactive({
    editing: computed(() => !!draft.value),
    handles,
    start() {
      draft.value = new Map(saved.value)
    },
    resize(key: string, width: number) {
      if (!draft.value)
        return
      const next = new Map(draft.value)
      next.delete(key)
      draft.value = next.set(key, width)
    },
    finish() {
      if (draft.value)
        saved.value = draft.value
      draft.value = undefined
    },
    cancel() {
      draft.value = undefined
    },
    reset() {
      saved.value = new Map()
      draft.value = undefined
    },
  })
  return { sizedColumns, widthControl, vTableWidths }
}

export type WidthControl = ReturnType<typeof useTableWidths>['widthControl']
