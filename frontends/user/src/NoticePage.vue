<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { NAlert, NButton, NCard, NEmpty, NModal, NSkeleton, NTag } from 'naive-ui'
import type { Notice } from '@sevenboard/api'
import { api, date, useLoader } from './shared'
import { renderMarkdown } from './markdown'
import './user-pages.css'

// 公告：GET /user/notice/fetch；正文经受限 Markdown 渲染（先整体转义，不执行原文 HTML）。
const emit = defineEmits<{ expired: [] }>()
const { data, loading, failed, load } = useLoader(() => api.getNotices(), () => emit('expired'))
const notices = computed(() => (data.value?.data ?? []).filter(item => item.show))
const open = ref<Notice | null>(null)
onMounted(() => { void load() })
</script>

<template>
  <section class="user-page">
    <NCard title="公告" class="user-card">
      <NSkeleton v-if="loading && !data" text :repeat="4" />
      <NAlert v-else-if="failed && !data" type="error">公告读取失败。<NButton text type="primary" @click="load(true)">重试</NButton></NAlert>
      <NEmpty v-else-if="!notices.length" description="暂无公告" />
      <div v-else class="user-list">
        <button v-for="notice in notices" :key="notice.id" type="button" class="user-list-item" @click="open = notice">
          <span class="user-list-title">{{ notice.title }}</span>
          <span class="user-list-extra"><NTag v-for="tag in notice.tags" :key="tag" size="small" :bordered="false">{{ tag }}</NTag><small class="muted">{{ date(notice.created_at) }}</small></span>
        </button>
      </div>
    </NCard>
    <NModal :show="Boolean(open)" preset="card" :title="open?.title" class="user-modal" @update:show="value => { if (!value) open = null }">
      <img v-if="open?.img_url" :src="open.img_url" alt="" class="notice-image">
      <!-- eslint-disable-next-line vue/no-v-html -- renderMarkdown 先整体转义，仅输出自身生成的受限标签 -->
      <div class="markdown-body" v-html="renderMarkdown(open?.content || '')" />
    </NModal>
  </section>
</template>
