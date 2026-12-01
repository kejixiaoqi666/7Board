<script setup lang="ts">
import { computed, onMounted } from 'vue'
import { NAlert, NButton, NCard, NEmpty, NSkeleton } from 'naive-ui'
import { api, date, traffic, useLoader } from './shared'
import './user-pages.css'

// 流量明细：GET /user/stat/getTrafficLog，近 30 天按日聚合（服务端权威账本）。
const emit = defineEmits<{ expired: [] }>()
const { data, loading, failed, load } = useLoader(() => api.getTrafficLog(), () => emit('expired'))
const rows = computed(() => data.value ?? [])
const total = computed(() => rows.value.reduce((sum, row) => sum + row.u + row.d, 0))
onMounted(() => { void load() })
</script>

<template>
  <section class="user-page">
    <NCard title="流量明细" class="user-card">
      <template #header-extra><NButton size="small" :loading="loading" @click="load(true)">刷新</NButton></template>
      <NAlert type="info" class="user-gap">流量明细仅保留近一个月数据，按日汇总；扣费流量 = (上行 + 下行) × 倍率。</NAlert>
      <NSkeleton v-if="loading && !data" text :repeat="5" />
      <NAlert v-else-if="failed && !data" type="error">流量明细读取失败。<NButton text type="primary" @click="load(true)">重试</NButton></NAlert>
      <NEmpty v-else-if="!rows.length" description="近一个月没有流量记录" />
      <template v-else>
        <div class="muted user-gap">合计 {{ traffic(total) }}</div>
        <div class="user-table" role="table" aria-label="流量明细">
          <div class="user-row user-row-head" role="row"><span>日期</span><span>上行</span><span>下行</span><span>倍率</span><span>合计</span></div>
          <div v-for="row in rows" :key="row.record_at" class="user-row" role="row">
            <span data-label="日期">{{ date(row.record_at) }}</span>
            <span data-label="上行">{{ traffic(row.u) }}</span>
            <span data-label="下行">{{ traffic(row.d) }}</span>
            <span data-label="倍率">{{ row.server_rate }}</span>
            <span data-label="合计">{{ traffic((row.u + row.d) * Number(row.server_rate || 1)) }}</span>
          </div>
        </div>
      </template>
    </NCard>
  </section>
</template>
