<script setup lang="ts">
import type { Account, AccountModelTestDetail, AccountModelTestKind } from '@/api'
import { ZButton, ZConfirmDialog, ZDialog, ZFormItem, ZIconButton, ZInput, ZSelect, ZTextarea } from '@codex-proxy/ui'
import { RefreshCw } from '@lucide/vue'
import { useIntervalFn } from '@vueuse/core'
import { computed, ref, shallowRef, watch } from 'vue'

import { getAccountModels, getAccountModelTestDetail, refreshAccountModels, startAccountModelTest } from '@/api'
import { useRequestState } from '@/composables/useRequestState'
import { errorMessage } from '@/utils/operation'
import { isPromptTooLong, useModelTestTemplates } from '../composables/useModelTestTemplates'
import AccountIdentityCell from './AccountIdentityCell.vue'
import AccountModelTestResult from './AccountModelTestResult.vue'

const props = defineProps<{ account: Account, seed?: AccountModelTestDetail }>()
const emit = defineEmits<{ history: [account: Account], started: [] }>()
const open = defineModel<boolean>({ required: true })

const builtInTemplates = [
  {
    value: 'ultraman-sled',
    label: '山姆奥特曼坐雪橇',
    prompt: '请直接返回完整的单文件HTML代码：使用内联SVG绘制山姆奥特曼坐着雪橇在雪山上的2D动画。SVG必须设置viewBox，并用SVG或CSS实现动画；不要使用canvas、JavaScript、外部资源或Markdown代码块。你不需要任何测试',
  },
  {
    value: 'elaina-london',
    label: '伊蕾娜在伦敦',
    prompt: '创建一个HTML，内容是SVG绘制「伊蕾娜的精致插画，地点位于伦敦」的2D动画，你不需要任何测试',
  },
  {
    value: 'rukongai-walk',
    label: '黑崎一护和井上织姬逛流魂街',
    prompt: '创建一个HTML，内容是SVG绘制「黑崎一护和井上织姬在流魂街手牵手逛街」的2D动画，你不需要任何测试',
  },
  {
    value: 'underwater-dance',
    label: '喜羊羊和海绵宝宝在水下跳舞',
    prompt: '创建一个HTML，内容是SVG绘制「喜羊羊和海绵宝宝在珊迪的水下家园里跳舞」的2D动画，你不需要任何测试',
  },
  {
    value: 'pixel-whale-crab',
    label: '像素鲸鱼大战像素螃蟹',
    prompt: '创建一个HTML，内容是SVG绘制「蓝色像素大鲸鱼大战橙色像素小螃蟹」的2D动画，你不需要任何测试',
  },
  {
    value: 'pelican-bicycle',
    label: '鹈鹕在海边骑自行车',
    prompt: `创建一个可直接打开的单文件 HTML，用原生 SVG 绘制鹈鹕在海边骑自行车。风格简约温暖，奶油白、海水绿与橘黄配色，包含沙滩、海浪、太阳和灯塔，不依赖外部素材。

注意：鹈鹕长嘴和喉囊明显，手扶车把、身体坐稳；双脚始终跟随脚蹬，左右相差半圈，膝盖自然弯曲，腿长不变，遮挡正确。车轮、踩踏、海浪与围巾动画协调，支持同步暂停／继续及晴日／落日切换。`,
  },
]
const kinds = [
  { value: 'text', label: '文本' },
  { value: 'image', label: '原生图片' },
  { value: 'animation', label: 'SVG 动画' },
] as const

const templateId = ref<string>()
const kind = ref<AccountModelTestKind>('text')
const prompt = ref('')
const modelId = ref<string>()
const imageModelId = ref('')
const selectedModelId = computed(() => (kind.value === 'image'
  ? imageModelId.value
  : modelId.value || '').trim())
const modelOptions = shallowRef<{ label: string, value: string }[]>([])
const models = useRequestState()
const detailRequest = useRequestState()
const submitting = ref(false)
const submitError = ref('')
const testId = ref('')
const result = shallowRef<AccountModelTestDetail>()
const running = computed(() => Boolean(testId.value) && (!result.value || result.value.status === 'running'))
const canGenerateImage = computed(() => props.account.provider === 'openai'
  && !(props.account.authenticationKind === 'oauth' && props.account.planType?.trim().toLowerCase() === 'free'))
const visibleKinds = computed(() => kinds.filter(item => item.value !== 'image' || canGenerateImage.value))
const promptTooLong = computed(() => isPromptTooLong(prompt.value))
const promptReady = computed(() => !submitting.value && !!prompt.value.trim() && !promptTooLong.value
  && (kind.value !== 'image' || canGenerateImage.value))
const canSubmit = computed(() => promptReady.value && !!selectedModelId.value && !running.value
  && (kind.value === 'image' || !models.loading.value))

const { customTemplates, storageError, storageReadable, persist } = useModelTestTemplates()
const canSavePrompt = computed(() => storageReadable && promptReady.value)
const templates = computed(() => [
  ...customTemplates.value.map(item => ({
    ...item,
    value: `custom:${item.label}`,
    disabled: item.kind === 'image' && !canGenerateImage.value,
    description: `自定义 · ${kinds.find(option => option.value === item.kind)?.label}`,
  })),
  ...builtInTemplates.map(item => ({ ...item, kind: 'animation' as const, disabled: false })),
])
const selectedCustom = computed(() => customTemplates.value.find(item => `custom:${item.label}` === templateId.value))
const saveOpen = ref(false)
const deleteOpen = ref(false)
const updating = ref(false)
const templateName = ref('')
const duplicateName = computed(() => templates.value.some(item => item.label === templateName.value.trim()
  && (!updating.value || item.value !== templateId.value)))

function openSave(update: boolean) {
  updating.value = update
  templateName.value = update
    ? selectedCustom.value?.label ?? ''
    : ''
  saveOpen.value = true
}

function saveTemplate() {
  const label = templateName.value.trim()
  if (!canSavePrompt.value || !label || duplicateName.value)
    return
  const template = { label, kind: kind.value, prompt: prompt.value }
  const items = updating.value
    ? customTemplates.value.map(item => item === selectedCustom.value
        ? template
        : item)
    : [template, ...customTemplates.value]
  if (persist(items)) {
    templateId.value = `custom:${label}`
    saveOpen.value = false
  }
}

function deleteTemplate() {
  if (persist(customTemplates.value.filter(item => item !== selectedCustom.value))) {
    templateId.value = undefined
    deleteOpen.value = false
  }
}

function applyTemplate(value?: string) {
  const item = templates.value.find(item => item.value === value)
  if (item?.disabled)
    return
  templateId.value = value
  if (!item)
    return
  kind.value = item.kind
  prompt.value = item.prompt
}

async function loadModels(refresh = false) {
  const requestId = models.start()
  try {
    const response = await (refresh ? refreshAccountModels : getAccountModels)(
      { accountId: props.account.id },
      { signal: models.signal, silent: true },
    )
    if (!models.isCurrent(requestId))
      return
    const ids = new Set(response.models.map(model => model.id))
    if (modelId.value)
      ids.add(modelId.value)
    modelOptions.value = [...ids].map(value => ({ value, label: value }))
  }
  catch (cause) {
    models.fail(requestId, cause)
  }
  finally {
    models.finish(requestId)
  }
}

async function loadResult(background = false) {
  if (!testId.value || detailRequest.loading.value)
    return
  const requestId = detailRequest.start()
  try {
    const detail = await getAccountModelTestDetail(testId.value, { signal: detailRequest.signal, silent: true })
    if (detailRequest.isCurrent(requestId))
      result.value = detail
  }
  catch (cause) {
    detailRequest.fail(requestId, cause, background)
  }
  finally {
    detailRequest.finish(requestId)
  }
}

async function start() {
  if (!canSubmit.value)
    return
  submitting.value = true
  submitError.value = ''
  try {
    const response = await startAccountModelTest({
      accountId: props.account.id,
      kind: kind.value,
      prompt: prompt.value,
      modelId: selectedModelId.value,
    })
    testId.value = response.testId
    result.value = undefined
    emit('started')
    if (open.value)
      void loadResult()
  }
  catch (cause) {
    submitError.value = errorMessage(cause)
  }
  finally {
    submitting.value = false
  }
}

useIntervalFn(() => {
  if (open.value && running.value)
    void loadResult(true)
}, 2000)

watch(open, (value) => {
  if (!value) {
    models.invalidate()
    detailRequest.invalidate()
  }
})

if (props.seed) {
  kind.value = props.seed.kind
  prompt.value = props.seed.prompt
  if (props.seed.kind === 'image') {
    imageModelId.value = props.seed.modelId
  }
  else {
    modelId.value = props.seed.modelId
    modelOptions.value = [
      { value: modelId.value, label: modelId.value },
    ]
  }
}
void loadModels()
</script>

<template>
  <ZDialog v-model="open" title="降智测试" width="46rem">
    <div class="grid gap-4">
      <div class="rounded-z-card bg-z-fill-quaternary px-4 py-3">
        <AccountIdentityCell :account="account" show-plan />
      </div>
      <div class="grid gap-3 sm:grid-cols-2">
        <ZFormItem label="题目模板">
          <ZSelect :model-value="templateId" :options="templates" aria-label="题目模板" placeholder="选择题目" clearable :disabled="submitting" @update:model-value="applyTemplate" />
        </ZFormItem>
        <ZFormItem label="请求类型">
          <ZSelect :model-value="kind" :options="visibleKinds" aria-label="请求类型" :disabled="submitting" @update:model-value="value => kind = value || 'text'" />
        </ZFormItem>
      </div>
      <ZFormItem label="上游模型 ID">
        <div class="flex min-w-0 gap-2">
          <ZSelect v-if="kind !== 'image'" v-model="modelId" :options="modelOptions" class="min-w-0 flex-1" aria-label="上游模型 ID" placeholder="选择上游模型" filterable :loading="models.loading.value" :disabled="submitting" />
          <ZInput v-else v-model="imageModelId" class="min-w-0 flex-1" aria-label="上游图片模型 ID" placeholder="输入上游图片模型 ID" :disabled="submitting" />
          <ZIconButton v-if="kind !== 'image'" aria-label="刷新上游模型" :disabled="submitting || models.loading.value" @click="loadModels(true)">
            <RefreshCw class="size-4" />
          </ZIconButton>
        </div>
        <p v-if="models.error.value && kind !== 'image'" class="m-0 text-z-sm text-z-error-text">
          {{ models.error.value }}
        </p>
      </ZFormItem>
      <ZFormItem label="提示词">
        <ZTextarea v-model="prompt" aria-label="提示词" :rows="5" :disabled="submitting" placeholder="输入要发送给模型的内容" />
        <p v-if="promptTooLong" class="m-0 text-z-sm text-z-error-text">
          提示词不能超过 32 KiB
        </p>
        <div class="flex flex-wrap items-center gap-2">
          <ZButton size="small" :disabled="!canSavePrompt" @click="openSave(false)">
            保存为新题
          </ZButton>
          <ZButton v-if="selectedCustom" size="small" :disabled="!canSavePrompt" @click="openSave(true)">
            更新题目
          </ZButton>
          <ZButton v-if="templateId" size="small" :disabled="submitting" @click="applyTemplate(templateId)">
            恢复原题
          </ZButton>
          <ZButton v-if="selectedCustom" size="small" type="danger" variant="text" :disabled="submitting" @click="deleteOpen = true">
            删除题目
          </ZButton>
        </div>
        <p v-if="storageError && !saveOpen && !deleteOpen" class="m-0 text-z-sm text-z-error-text" role="alert">
          {{ storageError }}
        </p>
      </ZFormItem>
      <p v-if="submitError || detailRequest.error.value" class="m-0 text-z-sm text-z-error-text" role="alert">
        {{ submitError || detailRequest.error.value }}
      </p>
      <AccountModelTestResult v-if="result" :result="result" />
      <p v-else-if="testId" class="m-0 text-z-sm text-z-text-secondary" role="status">
        已提交，关闭弹窗后测试会继续运行
      </p>
      <p v-else class="m-0 text-z-sm text-z-text-secondary">
        使用所选账号发送真实请求，消耗上游额度
      </p>
    </div>
    <template #footer>
      <ZButton @click="emit('history', account)">
        查看此账号历史
      </ZButton>
      <ZButton @click="open = false">
        关闭
      </ZButton>
      <ZButton type="primary" :loading="submitting" :disabled="!canSubmit" @click="start">
        {{ running ? '测试中' : result ? '再次测试' : '开始测试' }}
      </ZButton>
    </template>
  </ZDialog>
  <ZDialog v-model="saveOpen" :title="updating ? '更新题目' : '保存为新题'" description="仅在当前浏览器保存题目名称、请求类型和提示词" width="28rem">
    <form @submit.prevent="saveTemplate">
      <ZFormItem label="题目名称">
        <ZInput v-model="templateName" aria-label="题目名称" placeholder="输入题目名称" maxlength="80" />
        <p v-if="duplicateName || storageError" class="m-0 text-z-sm text-z-error-text" role="alert">
          {{ duplicateName ? '题目名称已存在' : storageError }}
        </p>
      </ZFormItem>
    </form>
    <template #footer>
      <ZButton @click="saveOpen = false">
        取消
      </ZButton>
      <ZButton type="primary" :disabled="!templateName.trim() || duplicateName" @click="saveTemplate">
        保存
      </ZButton>
    </template>
  </ZDialog>
  <ZConfirmDialog v-model="deleteOpen" title="删除题目" confirm-text="删除" destructive @confirm="deleteTemplate">
    确定删除「{{ selectedCustom?.label }}」吗？
    <p v-if="storageError" class="m-0 text-z-sm text-z-error-text" role="alert">
      {{ storageError }}
    </p>
  </ZConfirmDialog>
</template>
