<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { NAlert, NButton, NCard, NEmpty, NInput, NSkeleton, NTag, useMessage } from 'naive-ui'
import type { KnowledgeArticle, KnowledgeGroups } from '@sevenboard/api'
import { api, authExpired, copyText, dateTime, errorText } from './shared'
import { renderMarkdown } from './markdown'
import './user-pages.css'

// 知识库（使用文档）：分类 + 关键词搜索 + 正文；路由 #/knowledge 与 #/knowledge/<id>。
const props = defineProps<{ route: string }>()
const emit = defineEmits<{ expired: [] }>()
const message = useMessage()
const articleId = computed(() => {
  const id = Number(props.route.split('/')[1])
  return Number.isSafeInteger(id) && id > 0 ? id : null
})
const keyword = ref('')
const category = ref<string | null>(null)
const groups = ref<KnowledgeGroups | null>(null)
const article = ref<KnowledgeArticle | null>(null)
const loading = ref(false)
const failed = ref(false)
let generation = 0
let disposed = false

const categories = computed(() => Object.keys(groups.value ?? {}))
const visible = computed(() => {
  const all = groups.value ?? {}
  return Object.entries(all).filter(([name]) => !category.value || name === category.value)
})

async function run<T>(task: () => Promise<T>, apply: (value: T) => void) {
  const current = ++generation
  loading.value = true
  failed.value = false
  try {
    const value = await task()
    if (!disposed && current === generation) apply(value)
  } catch (error) {
    if (disposed || current !== generation) return
    failed.value = true
    if (authExpired(error)) emit('expired')
    else message.error(errorText(error, '读取失败，请重试'))
  } finally {
    if (!disposed && current === generation) loading.value = false
  }
}
function loadList() {
  const term = keyword.value.trim()
  return run(() => api.getKnowledge(term ? { keyword: term } : {}), value => { groups.value = value })
}
function loadArticle(id: number) {
  article.value = null
  return run(() => api.getKnowledgeArticle(id), value => { article.value = value })
}
function reload() { return articleId.value ? loadArticle(articleId.value) : loadList() }
function open(id: number) { window.location.hash = `#/knowledge/${id}` }
async function onBodyClick(event: MouseEvent) {
  // 正文里的“复制”按钮语义：点击代码块即复制其文本。
  const code = (event.target as HTMLElement | null)?.closest('pre')
  if (code && (await copyText(code.textContent ?? ''))) message.success('已复制')
}
watch(articleId, () => { void reload() })
onMounted(() => { void reload() })
onBeforeUnmount(() => { disposed = true; generation++ })
</script>

<template>
  <section class="user-page">
    <NCard v-if="articleId" :title="article?.title || '使用文档'" class="user-card">
      <template #header-extra><a href="#/knowledge" class="user-link">返回文档列表</a></template>
      <NSkeleton v-if="loading && !article" text :repeat="8" />
      <NAlert v-else-if="failed && !article" type="error">文档读取失败。<NButton text type="primary" @click="reload">重试</NButton></NAlert>
      <template v-else-if="article">
        <div class="muted user-gap"><NTag size="small" :bordered="false">{{ article.category }}</NTag> 最后更新：{{ dateTime(article.updated_at) }}</div>
        <!-- eslint-disable-next-line vue/no-v-html -- renderMarkdown 先整体转义，仅输出自身生成的受限标签 -->
        <div class="markdown-body" @click="onBodyClick" v-html="renderMarkdown(article.body || '')" />
      </template>
    </NCard>
    <NCard v-else title="使用文档" class="user-card">
      <form class="user-toolbar" @submit.prevent="loadList">
        <NInput v-model:value="keyword" placeholder="搜索文档" clearable :maxlength="100" @clear="keyword = ''; loadList()" />
        <NButton attr-type="submit" type="primary" :loading="loading">搜索</NButton>
      </form>
      <div v-if="categories.length > 1" class="user-chips">
        <NTag :type="category === null ? 'primary' : 'default'" checkable :checked="category === null" @update:checked="category = null">全部</NTag>
        <NTag v-for="name in categories" :key="name" checkable :checked="category === name" @update:checked="category = name">{{ name }}</NTag>
      </div>
      <NSkeleton v-if="loading && !groups" text :repeat="5" />
      <NAlert v-else-if="failed && !groups" type="error">文档列表读取失败。<NButton text type="primary" @click="loadList">重试</NButton></NAlert>
      <NEmpty v-else-if="!visible.length" :description="keyword ? '没有匹配的文档' : '暂无文档'" />
      <div v-for="[name, items] in visible" v-else :key="name" class="knowledge-group">
        <h3 class="knowledge-category">{{ name }}</h3>
        <div class="user-list">
          <button v-for="item in items" :key="item.id" type="button" class="user-list-item" @click="open(item.id)">
            <span class="user-list-title">{{ item.title }}</span>
            <small class="muted">{{ dateTime(item.updated_at) }}</small>
          </button>
        </div>
      </div>
    </NCard>
  </section>
</template>
