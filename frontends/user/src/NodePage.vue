<script setup lang="ts">
import { computed, onMounted } from 'vue'
import { NAlert, NButton, NCard, NEmpty, NSkeleton, NTag } from 'naive-ui'
import { api, dateTime, useLoader } from './shared'
import './user-pages.css'

// 节点状态：GET /user/server/fetch，仅展示服务端给出的九项公开字段。
const emit = defineEmits<{ expired: [] }>()
const { data, loading, failed, load } = useLoader(() => api.getServers(), () => emit('expired'))
const servers = computed(() => data.value ?? [])
const STATUS = { 2: { text: '在线', type: 'success' }, 1: { text: '异常', type: 'warning' }, 0: { text: '离线', type: 'error' } } as const
const protocolName = (type: string, version: number | null) => (type === 'hysteria' && version === 2 ? 'hysteria2' : type)
onMounted(() => { void load() })
</script>

<template>
  <section class="user-page">
    <NCard title="节点状态" class="user-card">
      <template #header-extra><NButton size="small" :loading="loading" @click="load(true)">刷新</NButton></template>
      <NSkeleton v-if="loading && !data" text :repeat="4" />
      <NAlert v-else-if="failed && !data" type="error">节点列表读取失败。<NButton text type="primary" @click="load(true)">重试</NButton></NAlert>
      <NEmpty v-else-if="!servers.length" description="当前没有可用节点，请确认订阅是否有效" />
      <div v-else class="node-grid">
        <div v-for="server in servers" :key="server.id" class="node-item">
          <div class="node-head"><strong class="node-name">{{ server.name }}</strong><NTag size="small" :type="STATUS[server.is_online].type" round>{{ STATUS[server.is_online].text }}</NTag></div>
          <div class="node-meta">
            <NTag size="small" :bordered="false">{{ protocolName(server.type, server.version) }}</NTag>
            <NTag size="small" :bordered="false" type="info">{{ server.rate }}x 倍率</NTag>
            <NTag v-for="tag in server.tags" :key="tag" size="small" :bordered="false">{{ tag }}</NTag>
          </div>
          <small class="muted">最后检查：{{ dateTime(server.last_check_at) }}</small>
        </div>
      </div>
    </NCard>
  </section>
</template>
