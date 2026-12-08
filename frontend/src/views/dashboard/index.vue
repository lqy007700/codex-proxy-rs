<script setup lang="ts">
import type { DashboardHealthTimelinePoint } from '@/api'
import { shallowRef, useTemplateRef } from 'vue'
import { useDashboardSummary } from '@/composables/useDashboardSummary'
import DashboardContent from './components/DashboardContent.vue'
import RequestRecordsCard from './components/RequestRecordsCard.vue'

const {
  analytics,
  analyticsError,
  healthTimeline,
} = useDashboardSummary('overview')

const healthPoint = shallowRef<DashboardHealthTimelinePoint | null>(null)
const requestRecords = useTemplateRef<InstanceType<typeof RequestRecordsCard>>('requestRecords')

function viewRequests(point: DashboardHealthTimelinePoint) {
  // 再次打开同一时段也回到明细第一页
  healthPoint.value = { ...point }
  requestRecords.value?.focusRecords()
}
</script>

<template>
  <DashboardContent
    :analytics="analytics"
    :analytics-error="analyticsError"
    :health-timeline="healthTimeline"
    :view-requests="viewRequests"
  >
    <template #requests>
      <RequestRecordsCard ref="requestRecords" v-model:health-point="healthPoint" class="mt-6" />
    </template>
  </DashboardContent>
</template>
