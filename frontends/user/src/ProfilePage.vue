<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue'
import { NAlert, NButton, NCard, NForm, NFormItem, NInput, NModal, NSkeleton, NSwitch, NTag, useMessage } from 'naive-ui'
import type { ActiveSession, UserCommConfig, UserInfo } from '@sevenboard/api'
import { api, authExpired, copyText, dateTime, errorText, yuan } from './shared'
import { safeHref } from './markdown'
import './user-pages.css'

// 个人中心：钱包、修改密码、邮件提醒、Telegram 绑定入口、重置订阅/安全信息、活跃会话、快捷登录链接。
const emit = defineEmits<{ expired: [] }>()
const message = useMessage()
const user = ref<UserInfo | null>(null)
const config = ref<UserCommConfig | null>(null)
const sessions = ref<ActiveSession[]>([])
const loading = ref(false)
const failed = ref(false)
const busy = ref(false)
const password = ref({ old: '', next: '', confirm: '' })
const remind = ref({ expire: false, traffic: false })
const telegramOpen = ref(false)
const telegramState = ref<{ loading: boolean; error: string; username: string }>({ loading: false, error: '', username: '' })
const quickUrl = ref('')
let disposed = false

function fail(error: unknown, fallback: string) {
  if (authExpired(error)) emit('expired')
  else message.error(errorText(error, fallback))
}
async function load() {
  loading.value = true
  failed.value = false
  try {
    const [info, comm, active] = await Promise.all([api.getUserInfo(), api.getUserCommConfig(), api.getActiveSessions()])
    if (disposed) return
    user.value = info
    config.value = comm
    sessions.value = active
    remind.value = { expire: info.remind_expire === 1, traffic: info.remind_traffic === 1 }
  } catch (error) {
    if (disposed) return
    failed.value = true
    fail(error, '账户信息读取失败')
  } finally { if (!disposed) loading.value = false }
}
async function changePassword() {
  if (busy.value) return
  const { old, next, confirm } = password.value
  if (!old || !next) { message.warning('请填写旧密码与新密码'); return }
  if (next.length < 8) { message.warning('新密码至少 8 位'); return }
  if (next !== confirm) { message.warning('两次新密码输入不同'); return }
  if (next === old) { message.warning('新密码不能与旧密码相同'); return }
  busy.value = true
  try {
    await api.changePassword({ old_password: old, new_password: next })
    if (disposed) return
    password.value = { old: '', next: '', confirm: '' }
    message.success('密码已修改，其他设备上的登录已失效')
    sessions.value = await api.getActiveSessions()
  } catch (error) {
    if (disposed) return
    // 旧密码错误时服务端返回 401 invalid_credentials，这里不能当作会话过期处理。
    message.error(errorText(error, '修改失败，请确认旧密码是否正确'))
  } finally { if (!disposed) busy.value = false }
}
async function toggleRemind(kind: 'expire' | 'traffic', value: boolean) {
  const previous = remind.value[kind]
  remind.value[kind] = value
  try {
    await api.updateRemind(kind === 'expire' ? { remind_expire: value ? 1 : 0 } : { remind_traffic: value ? 1 : 0 })
    if (!disposed) message.success('更新成功')
  } catch (error) {
    if (disposed) return
    remind.value[kind] = previous
    fail(error, '更新失败')
  }
}
async function resetSecurity() {
  if (busy.value || !window.confirm('确定要重置订阅信息？重置后旧的订阅地址与节点凭据将立即失效，需要在客户端重新导入。')) return
  busy.value = true
  try {
    await api.resetSecurity()
    if (!disposed) message.success('重置成功，请重新导入订阅')
  } catch (error) { if (!disposed) fail(error, '重置失败') } finally { if (!disposed) busy.value = false }
}
async function removeSession(item: ActiveSession) {
  if (busy.value || !window.confirm(item.current ? '确认移除当前会话？移除后需要重新登录。' : '确认移除该会话？该设备将需要重新登录。')) return
  busy.value = true
  try {
    await api.removeActiveSession(item.id)
    if (disposed) return
    if (item.current) { emit('expired'); return }
    sessions.value = sessions.value.filter(session => session.id !== item.id)
    message.success('已移除')
  } catch (error) { if (!disposed) fail(error, '移除失败') } finally { if (!disposed) busy.value = false }
}
async function openTelegram() {
  telegramOpen.value = true
  telegramState.value = { loading: true, error: '', username: '' }
  try {
    const info = await api.getTelegramBotInfo()
    if (!disposed) telegramState.value = { loading: false, error: '', username: info.username }
  } catch (error) {
    if (disposed) return
    if (authExpired(error)) { emit('expired'); return }
    telegramState.value = { loading: false, error: errorText(error, 'Telegram 机器人信息读取失败'), username: '' }
  }
}
async function createQuickLogin() {
  if (busy.value) return
  busy.value = true
  try {
    const url = await api.getQuickLoginUrl('dashboard')
    if (disposed) return
    quickUrl.value = url
    if (await copyText(url)) message.success('一次性登录链接已复制，60 秒内有效')
  } catch (error) { if (!disposed) fail(error, '生成失败') } finally { if (!disposed) busy.value = false }
}
const agentText = (agent: string) => agent || '未知设备'
onMounted(() => { void load() })
onBeforeUnmount(() => { disposed = true; password.value = { old: '', next: '', confirm: '' } })
</script>

<template>
  <section class="user-page">
    <NSkeleton v-if="loading && !user" text :repeat="6" />
    <NAlert v-else-if="failed && !user" type="error">账户信息读取失败。<NButton text type="primary" @click="load">重试</NButton></NAlert>
    <template v-else-if="user">
      <NCard title="我的钱包" class="user-card">
        <div class="invite-stats">
          <div><span class="muted">账户余额（仅消费）</span><strong>{{ yuan(user.balance) }}</strong></div>
          <div><span class="muted">推广佣金</span><strong>{{ yuan(user.commission_balance) }}</strong></div>
          <div><span class="muted">邮箱</span><strong class="user-ellipsis">{{ user.email }}</strong></div>
          <div><span class="muted">注册时间</span><strong>{{ dateTime(user.created_at) }}</strong></div>
        </div>
      </NCard>
      <NCard title="修改密码" class="user-card">
        <NForm label-placement="top" class="profile-form" @submit.prevent="changePassword">
          <NFormItem label="旧密码"><NInput v-model:value="password.old" type="password" show-password-on="click" placeholder="请输入旧密码" :maxlength="128" :input-props="{ autocomplete: 'current-password' }" /></NFormItem>
          <NFormItem label="新密码"><NInput v-model:value="password.next" type="password" show-password-on="click" placeholder="请输入新密码（至少 8 位）" :maxlength="128" :input-props="{ autocomplete: 'new-password' }" /></NFormItem>
          <NFormItem label="确认新密码"><NInput v-model:value="password.confirm" type="password" show-password-on="click" placeholder="请再次输入新密码" :maxlength="128" :input-props="{ autocomplete: 'new-password' }" /></NFormItem>
          <NButton type="primary" attr-type="submit" :loading="busy" :disabled="busy">保存</NButton>
        </NForm>
      </NCard>
      <NCard title="通知" class="user-card">
        <div class="profile-switch"><span>到期邮件提醒</span><NSwitch :value="remind.expire" @update:value="value => toggleRemind('expire', value)" /></div>
        <div class="profile-switch"><span>流量邮件提醒</span><NSwitch :value="remind.traffic" @update:value="value => toggleRemind('traffic', value)" /></div>
      </NCard>
      <NCard title="绑定 Telegram" class="user-card">
        <template #header-extra><NButton type="primary" size="small" round :disabled="Boolean(user.telegram_id)" @click="openTelegram">{{ user.telegram_id ? '已绑定' : '立即开始' }}</NButton></template>
        <p class="muted">绑定后可通过 Telegram 机器人接收通知与查询账户信息。</p>
      </NCard>
      <NCard v-if="config?.telegram_discuss_link && safeHref(config.telegram_discuss_link)" title="Telegram 讨论组" class="user-card">
        <a v-if="safeHref(config.telegram_discuss_link)" :href="safeHref(config.telegram_discuss_link)" target="_blank" rel="noopener noreferrer" class="user-link">立即加入</a>
      </NCard>
      <NCard title="快捷登录" class="user-card">
        <p class="muted">生成一次性免密登录链接，可在其他设备打开后直接登录，60 秒内有效且只能使用一次。</p>
        <NButton :loading="busy" :disabled="busy" @click="createQuickLogin">生成登录链接</NButton>
        <p v-if="quickUrl" class="subscription-link user-gap">{{ quickUrl }}</p>
      </NCard>
      <NCard title="重置订阅信息" class="user-card">
        <NAlert type="warning" class="user-gap">当你的订阅地址或账户发生泄漏被他人滥用时，可以在此重置订阅信息，避免带来不必要的损失。</NAlert>
        <NButton type="error" size="small" :disabled="busy" @click="resetSecurity">重置</NButton>
      </NCard>
      <NCard title="活跃会话" class="user-card">
        <div class="user-table" role="table" aria-label="活跃会话">
          <div class="user-row user-row-head invite-row" role="row"><span>设备</span><span>IP</span><span>登录时间</span><span>操作</span></div>
          <div v-for="item in sessions" :key="item.id" class="user-row invite-row" role="row">
            <span data-label="设备" class="user-ellipsis">{{ agentText(item.user_agent) }} <NTag v-if="item.current" size="small" type="success" :bordered="false">当前</NTag></span>
            <span data-label="IP">{{ item.ip || '—' }}</span>
            <span data-label="登录时间">{{ dateTime(item.created_at) }}</span>
            <span data-label="操作"><NButton text type="error" :disabled="busy" @click="removeSession(item)">移除</NButton></span>
          </div>
        </div>
      </NCard>
    </template>
    <NModal v-model:show="telegramOpen" preset="card" title="绑定 Telegram" class="user-modal">
      <NSkeleton v-if="telegramState.loading" text :repeat="2" />
      <NAlert v-else-if="telegramState.error" type="warning">{{ telegramState.error }}。站点尚未配置 Telegram 机器人，暂时无法绑定。</NAlert>
      <template v-else>
        <h3>第一步</h3>
        <p>打开 Telegram 搜索 <a :href="`https://t.me/${telegramState.username}`" target="_blank" rel="noopener noreferrer">@{{ telegramState.username }}</a></p>
        <h3>第二步</h3>
        <p>向机器人发送你的订阅链接完成绑定。</p>
      </template>
      <template #footer><div class="user-actions user-actions-end"><NButton type="primary" @click="telegramOpen = false">我知道了</NButton></div></template>
    </NModal>
  </section>
</template>
