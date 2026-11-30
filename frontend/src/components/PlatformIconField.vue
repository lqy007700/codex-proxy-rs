<script setup lang="ts">
import { ZFormItem, ZSegmented } from '@codex-proxy/ui'
import { computed } from 'vue'
import { formatProviderLabel, PROVIDER_IDS } from '@/utils/providers'

const props = defineProps<{ disabled?: boolean }>()
const icon = defineModel<string | null>({ required: true })
const value = computed({
  get: () => icon.value ?? '',
  set: (selected: string) => { icon.value = selected || null },
})
const options = computed(() => [
  { label: '默认', value: '' },
  ...PROVIDER_IDS.map(id => ({
    label: formatProviderLabel(id),
    value: id,
  })),
  ...(icon.value && !PROVIDER_IDS.some(id => id === icon.value)
    ? [
        {
          label: formatProviderLabel(icon.value),
          value: icon.value,
        },
      ]
    : []),
])
</script>

<template>
  <ZFormItem label="平台图标">
    <ZSegmented v-model="value" aria-label="平台图标" :options="options" :disabled="props.disabled" />
  </ZFormItem>
</template>
