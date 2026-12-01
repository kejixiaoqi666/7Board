<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { NAlert, NButton, NCard, NEmpty, NForm, NFormItem, NInput, NModal, NSelect, NSkeleton, NTag, useMessage } from 'naive-ui'
import type { Ticket } from '@sevenboard/api'
import { api, authExpired, dateTime, errorText } from './shared'
import './user-pages.css'

// 工单：列表 / 新建 / 对话 / 关闭；路由 #/ticket 与 #/ticket/<id>。
// 上游用户端没有“撤回”单条消息的接口；“撤回”对应上游的 ticket/withdraw（佣金提现工单），在“我的邀请”页提交。
const props = defineProps<{ route: string }>()
const emit = defineEmits<{ expired: [] }>()
const message = useMessage()
const LEVELS = [{ label: '低', value: 0 }, { label: '中', value: 1 }, { label: '高', value: 2 }] as const
const ticketId = computed(() => {
  const id = Number(props.route.split('/')[1])
  return Number.isSafeInteger(id) && id > 0 ? id : null
})
const tickets = ref<Ticket[] | null>(null)
const ticket = ref<Ticket | null>(null)
const loading = ref(false)
const failed = ref(false)
const busy = ref(false)
const creating = ref(false)
const form = ref({ subject: '', level: 1 as 0 | 1 | 2, message: '' })
const reply = ref('')
const thread = ref<HTMLElement | null>(null)
let generation = 0
let disposed = false
let poll: number | undefined

function fail(error: unknown, fallback: string) {
  if (authExpired(error)) emit('expired')
  else message.error(errorText(error, fallback))
}
async function load() {
  const current = ++generation
  loading.value = true
  failed.value = false
  const id = ticketId.value
  try {
    if (id) {
      const value = await api.getTicket(id)
      if (disposed || current !== generation) return
      ticket.value = value
      await nextTick()
      thread.value?.scrollTo({ top: thread.value.scrollHeight })
    } else {
      const value = await api.getTickets()
      if (disposed || current !== generation) return
      tickets.value = value
    }
  } catch (error) {
    if (disposed || current !== generation) return
    failed.value = true
    fail(error, '工单读取失败')
  } finally {
    if (!disposed && current === generation) loading.value = false
  }
}
async function create() {
  if (busy.value) return
  if (!form.value.subject.trim()) { message.warning('请输入工单主题'); return }
  if (!form.value.message.trim()) { message.warning('请描述您遇到的问题'); return }
  busy.value = true
  try {
    await api.createTicket({ subject: form.value.subject, level: form.value.level, message: form.value.message })
    if (disposed) return
    message.success('工单已创建')
    creating.value = false
    form.value = { subject: '', level: 1, message: '' }
    await load()
  } catch (error) { if (!disposed) fail(error, '创建失败，请重试') } finally { if (!disposed) busy.value = false }
}
async function send() {
  const id = ticketId.value
  if (!id || busy.value) return
  if (!reply.value.trim()) { message.warning('请输入回复内容'); return }
  busy.value = true
  try {
    await api.replyTicket(id, reply.value)
    if (disposed) return
    reply.value = ''
    await load()
  } catch (error) { if (!disposed) fail(error, '回复失败，请重试') } finally { if (!disposed) busy.value = false }
}
async function close(id: number) {
  if (busy.value || !window.confirm('确认关闭该工单？关闭后无法继续回复。')) return
  busy.value = true
  try {
    await api.closeTicket(id)
    if (disposed) return
    message.success('工单已关闭')
    await load()
  } catch (error) { if (!disposed) fail(error, '关闭失败，请重试') } finally { if (!disposed) busy.value = false }
}
function openTicket(id: number) { window.location.hash = `#/ticket/${id}` }
const statusText = (item: Ticket) => (item.status === 1 ? '已关闭' : item.reply_status === 1 ? '已回复' : '待回复')
const statusType = (item: Ticket) => (item.status === 1 ? 'default' : item.reply_status === 1 ? 'success' : 'warning')
const levelText = (level: number) => LEVELS.find(item => item.value === level)?.label ?? '—'
watch(ticketId, () => { ticket.value = null; reply.value = ''; void load() })
onMounted(() => {
  void load()
  // 打开中的对话每 10 秒静默刷新一次，读取管理员新回复。
  poll = window.setInterval(() => { if (ticketId.value && ticket.value?.status === 0 && !busy.value && !loading.value) void load() }, 10_000)
})
onBeforeUnmount(() => { disposed = true; generation++; window.clearInterval(poll) })
</script>

<template>
  <section class="user-page">
    <NCard v-if="ticketId" :title="ticket ? `#${ticket.id} ${ticket.subject}` : '工单对话'" class="user-card">
      <template #header-extra>
        <div class="user-actions">
          <NButton v-if="ticket && ticket.status === 0" size="small" type="error" ghost :disabled="busy" @click="close(ticket.id)">关闭工单</NButton>
          <a href="#/ticket" class="user-link">返回工单列表</a>
        </div>
      </template>
      <NSkeleton v-if="loading && !ticket" text :repeat="6" />
      <NAlert v-else-if="failed && !ticket" type="error">工单读取失败。<NButton text type="primary" @click="load">重试</NButton></NAlert>
      <template v-else-if="ticket">
        <div ref="thread" class="ticket-thread">
          <div v-for="item in ticket.message ?? []" :key="item.id" class="ticket-bubble" :class="{ mine: item.is_me }">
            <div class="ticket-text">{{ item.message }}</div>
            <small class="muted">{{ item.is_me ? '我' : '客服' }} · {{ dateTime(item.created_at) }}</small>
          </div>
        </div>
        <NAlert v-if="ticket.status === 1" type="info" class="user-gap">该工单已关闭，如需继续沟通请新建工单。</NAlert>
        <form v-else class="ticket-reply" @submit.prevent="send">
          <NInput v-model:value="reply" type="textarea" :autosize="{ minRows: 2, maxRows: 6 }" placeholder="输入回复内容" :maxlength="10000" />
          <NButton attr-type="submit" type="primary" :loading="busy" :disabled="busy">回复</NButton>
        </form>
      </template>
    </NCard>
    <NCard v-else title="我的工单" class="user-card">
      <template #header-extra><NButton type="primary" size="small" @click="creating = true">新的工单</NButton></template>
      <NSkeleton v-if="loading && !tickets" text :repeat="4" />
      <NAlert v-else-if="failed && !tickets" type="error">工单列表读取失败。<NButton text type="primary" @click="load">重试</NButton></NAlert>
      <NEmpty v-else-if="!tickets?.length" description="暂无工单" />
      <div v-else class="user-table" role="table" aria-label="工单列表">
        <div class="user-row user-row-head ticket-row" role="row"><span>#</span><span>主题</span><span>级别</span><span>状态</span><span>创建时间</span><span>最后回复</span><span>操作</span></div>
        <div v-for="item in tickets" :key="item.id" class="user-row ticket-row" role="row">
          <span data-label="#">{{ item.id }}</span>
          <span data-label="主题" class="user-ellipsis">{{ item.subject }}</span>
          <span data-label="级别">{{ levelText(item.level) }}</span>
          <span data-label="状态"><NTag size="small" :type="statusType(item)">{{ statusText(item) }}</NTag></span>
          <span data-label="创建时间">{{ dateTime(item.created_at) }}</span>
          <span data-label="最后回复">{{ dateTime(item.updated_at) }}</span>
          <span data-label="操作" class="user-actions">
            <NButton text type="primary" @click="openTicket(item.id)">查看</NButton>
            <NButton v-if="item.status === 0" text type="error" :disabled="busy" @click="close(item.id)">关闭</NButton>
          </span>
        </div>
      </div>
    </NCard>
    <NModal v-model:show="creating" preset="card" title="新的工单" class="user-modal">
      <NForm label-placement="top" @submit.prevent="create">
        <NFormItem label="主题"><NInput v-model:value="form.subject" placeholder="请输入工单主题" :maxlength="160" /></NFormItem>
        <NFormItem label="工单级别"><NSelect v-model:value="form.level" :options="LEVELS.map(item => ({ ...item }))" /></NFormItem>
        <NFormItem label="消息"><NInput v-model:value="form.message" type="textarea" :autosize="{ minRows: 4, maxRows: 10 }" placeholder="请描述您遇到的问题" :maxlength="10000" /></NFormItem>
        <div class="user-actions user-actions-end"><NButton @click="creating = false">取消</NButton><NButton type="primary" attr-type="submit" :loading="busy" :disabled="busy">确认</NButton></div>
      </NForm>
    </NModal>
  </section>
</template>
