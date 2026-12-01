<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { NAlert, NButton, NCard, NCheckbox, NCheckboxGroup, NDropdown, NIcon, NLayout, NLayoutSider, NList, NListItem, NMenu, NModal, NProgress, NQrCode, NSkeleton, useMessage } from 'naive-ui'
import { HomeOutline, BookOutline, ListOutline, PeopleOutline, BagHandleOutline, CheckmarkCircleOutline, PersonOutline, ChatboxOutline, BarChartOutline, MenuOutline, SunnyOutline, MoonOutline, ExpandOutline, GlobeOutline, TimeOutline, RadioOutline, HelpCircleOutline, GiftOutline, MegaphoneOutline } from '@vicons/ionicons5'
import { h } from 'vue'
import { AccountApiError, createAccountApi, type DashboardServer, type DashboardStat, type DashboardSubscription, type Notice, type UserInfo } from '@sevenboard/api'
import { buildClientLinks, detectPlatform, withTypes, PROTOCOL_OPTIONS } from './clients'
import { renderMarkdown } from './markdown'
import type { Locale } from './i18n'
import './dashboard.css'

const props = defineProps<{ route: string; locale: Locale; title: string; dark: boolean }>()
const emit = defineEmits<{ expired: []; locale: [value: string]; theme: [] }>()
const message = useMessage()
const api = createAccountApi({ baseUrl: import.meta.env.VITE_API_BASE_URL || `${(window.routerBase || '/').replace(/\/$/, '')}/api/v1`, getAuthData: () => sessionStorage.getItem('auth_data') })
const subscription = ref<DashboardSubscription | null>(null)
const user = ref<UserInfo | null>(null)
const notices = ref<Notice[]>([])
const loading = ref(false)
const failed = ref(false)
const secondaryFailed = ref(false)
const leaving = ref(false)
const collapsed = ref(window.innerWidth < 768)
const actionsOpen = ref(false)
const noticeOpen = ref<Notice | null>(null)
const stat = ref<DashboardStat | null>(null)
const servers = ref<DashboardServer[]>([])
const qrOpen = ref(false)
const protocols = ref<string[]>(['auto'])
const resetting = ref(false)
const platform = detectPlatform(navigator.userAgent)
let disposed = false
let generation = 0
let knownSession = sessionStorage.getItem('auth_data')
let sessionTimer: number | undefined
function syncSession() {
  const next = sessionStorage.getItem('auth_data')
  if (next === knownSession) return false
  knownSession = next; generation++; loading.value = false; failed.value = false
  subscription.value = null; user.value = null; notices.value = []; stat.value = null; servers.value = []
  actionsOpen.value = false; noticeOpen.value = null; qrOpen.value = false
  if (!next) emit('expired')
  return true
}
function onSessionChange() { if (syncSession() && knownSession && !leaving.value && props.route === 'dashboard') void load() }
const languages = [{ key: 'zh-CN', label: '简体中文' }, { key: 'zh-TW', label: '繁體中文' }, { key: 'en-US', label: 'English' }, { key: 'fa-IR', label: 'Iran' }, { key: 'ja-JP', label: '日本語' }, { key: 'vi-VN', label: 'Tiếng Việt' }, { key: 'ko-KR', label: '한국어' }, { key: 'ru-RU', label: 'Русский' }]
const icon = (component: typeof HomeOutline) => () => h(NIcon, null, { default: () => h(component) })
const menu = [
  { label: '仪表盘', key: 'dashboard', icon: icon(HomeOutline) }, { label: '使用文档', key: 'knowledge', icon: icon(BookOutline) },
  { type: 'group', label: '财务', key: 'finance', children: [{ label: '我的订单', key: 'order', icon: icon(ListOutline) }, { label: '我的邀请', key: 'invite', icon: icon(PeopleOutline) }, { label: '礼品卡', key: 'giftcard', icon: icon(GiftOutline) }] },
  { type: 'group', label: '订阅', key: 'subscription', children: [{ label: '购买订阅', key: 'plan', icon: icon(BagHandleOutline) }, { label: '节点状态', key: 'node', icon: icon(CheckmarkCircleOutline) }] },
  { type: 'group', label: '用户', key: 'account', children: [{ label: '个人中心', key: 'profile', icon: icon(PersonOutline) }, { label: '我的工单', key: 'ticket', icon: icon(ChatboxOutline) }, { label: '流量明细', key: 'traffic', icon: icon(BarChartOutline) }, { label: '公告', key: 'notice', icon: icon(MegaphoneOutline) }] },
]
const labels: Record<string, string> = { dashboard: '仪表盘', knowledge: '使用文档', order: '我的订单', invite: '我的邀请', giftcard: '礼品卡', plan: '购买订阅', node: '节点状态', profile: '个人中心', ticket: '我的工单', traffic: '流量明细', notice: '公告' }
const routeName = computed(() => labels[props.route.split('/')[0]] || '页面未找到')
const used = computed(() => (subscription.value?.u || 0) + (subscription.value?.d || 0))
const percent = computed(() => subscription.value?.transfer_enable ? Math.min(100, Math.max(0, used.value / subscription.value.transfer_enable * 100)) : 0)
const expired = computed(() => subscription.value?.expired_at != null && subscription.value.expired_at <= Date.now() / 1000)
const expiryText = computed(() => {
  const value = subscription.value?.expired_at
  if (value == null) return '该订阅长期有效'
  if (expired.value) return '已过期'
  return `于 ${new Date(value * 1000).toLocaleDateString('zh-CN')} 到期，距离到期还有 ${Math.ceil((value * 1000 - Date.now()) / 86400000)} 天。`
})
const subscribeUrl = computed(() => subscription.value ? new URL(subscription.value.subscribe_url, window.location.origin).href : '')
const gb = (value: number) => (value / 1024 ** 3).toFixed(2)
function go(value: string) { window.location.hash = `#/${value}` }
function resize() { collapsed.value = window.innerWidth <= 950 }
function isAuthError(error: unknown, endpoint: 'info' | 'subscription' | 'other') {
  return error instanceof AccountApiError && (error.code === 'AUTH_REQUIRED' || error.status === 401 || (endpoint === 'info' && error.status === 403))
}
async function load() {
  if (disposed) return
  syncSession()
  if (!knownSession) { emit('expired'); return }
  if (props.route !== 'dashboard' || loading.value || leaving.value) return
  const session = sessionStorage.getItem('auth_data')
  const current = ++generation
  const active = () => !disposed && current === generation && session === sessionStorage.getItem('auth_data')
  loading.value = true; failed.value = false; secondaryFailed.value = false
  const results = await Promise.allSettled([api.getDashboardSubscription(), api.getUserInfo(), api.getNotices()])
  void loadExtras(current, active)
  if (!active()) { if (!disposed && syncSession() && knownSession && !leaving.value) void load(); return }
  const endpoints = ['subscription', 'info', 'other'] as const
  if (results.some((result, i) => result.status === 'rejected' && isAuthError(result.reason, endpoints[i]))) {
    loading.value = false; generation++; emit('expired'); return
  }
  const [sub, info, news] = results
  if (sub.status === 'fulfilled') subscription.value = sub.value
  else failed.value = true
  if (info.status === 'fulfilled') user.value = info.value
  else secondaryFailed.value = true
  if (news.status === 'fulfilled') {
    notices.value = news.value.data.filter(item => item.show)
    // 上游：带“弹窗”标签的公告在进入仪表盘时自动弹出。
    const popup = notices.value.find(item => item.tags.includes('弹窗'))
    if (popup && !sessionStorage.getItem(`sevenboard.popup.${popup.id}`)) { noticeOpen.value = popup; sessionStorage.setItem(`sevenboard.popup.${popup.id}`, '1') }
  } else secondaryFailed.value = true
  loading.value = false
}
/** 统计与节点列表只影响提示与协议选项，失败不阻断主卡片。 */
async function loadExtras(current: number, active: () => boolean) {
  const [statResult, serverResult] = await Promise.allSettled([api.getDashboardStat(), api.getServers()])
  if (!active() || current !== generation) return
  if (statResult.status === 'fulfilled') stat.value = statResult.value
  if (serverResult.status === 'fulfilled') servers.value = serverResult.value
}
const availableProtocols = computed(() => {
  const present = new Set(servers.value.map(item => (item.type === 'hysteria' && item.version === 2 ? 'hysteria2' : item.type)))
  return PROTOCOL_OPTIONS.filter(item => item.value === 'auto' || item.value === 'all' || present.has(item.value))
})
/** 协议选择：在订阅地址上附加上游 types 参数，后端 client/subscribe 据此过滤节点。 */
const effectiveUrl = computed(() => withTypes(subscribeUrl.value, protocols.value))
const clientLinks = computed(() => buildClientLinks(effectiveUrl.value, props.title, platform))
function onProtocols(values: (string | number)[]) {
  const list = values.map(String)
  const last = list[list.length - 1]
  protocols.value = !list.length || last === 'auto' ? ['auto'] : last === 'all' ? ['all'] : list.filter(item => item !== 'auto' && item !== 'all')
}
async function copyEffective() {
  if (!effectiveUrl.value) return
  try { await navigator.clipboard.writeText(effectiveUrl.value); message.success('复制成功') }
  catch { message.error('复制失败，请手动复制订阅地址') }
}
function openClient(url: string) {
  // 仅打开 buildClientLinks 生成的固定客户端协议链接。
  window.location.href = url
}
/** 上游“重置已用流量”：先确认 → 处理未完成订单 → 以 reset_price 周期下单 → 跳到订单页结账。 */
async function resetTraffic() {
  const planId = subscription.value?.plan_id
  if (resetting.value || !planId) return
  if (!window.confirm('确定重置当前已用流量？点击「确定」将会跳转到收银台，支付订单后系统将会清空您当月已使用流量。')) return
  resetting.value = true
  try {
    const orders = await api.getOrders(0)
    const pendingOrder = orders.find(item => item.status === 0)
    if (pendingOrder) {
      if (!window.confirm('你还有未完成的订单，购买前需要先进行取消，确定取消先前的订单吗？')) { go('order'); return }
      await api.cancelOrder(pendingOrder.trade_no)
    }
    const tradeNo = await api.createOrder({ plan_id: planId, period: 'reset_price' })
    go(`order/${tradeNo}`)
  } catch (error) {
    if (isAuthError(error, 'other')) emit('expired')
    else message.error(error instanceof AccountApiError ? error.message : '下单失败，请重试')
  } finally {
    if (!disposed) resetting.value = false
  }
}
async function logout() {
  if (leaving.value || !window.confirm('确认退出?')) return
  leaving.value = true
  const session = sessionStorage.getItem('auth_data')
  generation++
  try {
    await api.logout()
    if (!disposed && session === sessionStorage.getItem('auth_data')) emit('expired')
  } catch (error) {
    if (disposed || session !== sessionStorage.getItem('auth_data')) return
    if (isAuthError(error, 'other')) emit('expired')
    else { loading.value = false; failed.value = subscription.value === null; message.error('退出失败，请重试'); }
  } finally {
    if (!disposed) {
      leaving.value = false
      const replaced = session !== sessionStorage.getItem('auth_data')
      if (replaced) { syncSession(); if (knownSession && props.route === 'dashboard') void load() }
    }
  }
}
async function copyLink() {
  if (syncSession()) { if (knownSession) void load(); return }
  if (!subscribeUrl.value) return
  try { await navigator.clipboard.writeText(subscribeUrl.value); message.success('复制成功') }
  catch { message.error('复制失败，请手动复制订阅地址') }
}
async function fullscreen() {
  try { if (document.fullscreenElement) await document.exitFullscreen(); else await document.documentElement.requestFullscreen() }
  catch { message.warning('当前环境不支持全屏') }
}
watch(() => props.route, (next, previous) => {
  if (next === 'dashboard' && previous !== 'dashboard') void load()
})

onMounted(() => {
  window.addEventListener('resize', resize)
  window.addEventListener('storage', onSessionChange)
  window.addEventListener('focus', onSessionChange)
  sessionTimer = window.setInterval(onSessionChange, 250)
  void load()
})
onBeforeUnmount(() => {
  disposed = true; generation++; window.clearInterval(sessionTimer)
  window.removeEventListener('resize', resize)
  window.removeEventListener('storage', onSessionChange)
  window.removeEventListener('focus', onSessionChange)
  subscription.value = null; user.value = null; actionsOpen.value = false; noticeOpen.value = null; qrOpen.value = false
})
</script>

<template>
  <NLayout class="user-layout" has-sider :class="{ 'user-dark': dark }">
    <NLayoutSider bordered collapse-mode="transform" :collapsed="collapsed" :collapsed-width="0" :width="220" native-scrollbar>
      <div class="user-sider-top"><strong>{{ title }}</strong><NButton v-if="collapsed === false" text aria-label="收起菜单" @click="collapsed = true">×</NButton></div>
      <NMenu :value="route.split('/')[0]" :options="menu" :indent="20" @update:value="go" />
    </NLayoutSider>
    <article class="user-article">
      <header class="user-header">
        <NButton text aria-label="展开或收起菜单" @click="collapsed = !collapsed"><NIcon size="20"><MenuOutline /></NIcon></NButton>
        <span class="user-breadcrumb"><NIcon><HomeOutline /></NIcon>{{ routeName }}</span>
        <div class="user-tools">
          <NButton text aria-label="切换深浅色" @click="emit('theme')"><NIcon size="18"><MoonOutline v-if="dark" /><SunnyOutline v-else /></NIcon></NButton>
          <NDropdown trigger="click" :options="languages" @select="value => emit('locale', String(value))"><NButton text aria-label="语言"><NIcon size="18"><GlobeOutline /></NIcon></NButton></NDropdown>
          <NButton text aria-label="全屏" @click="fullscreen"><NIcon size="18"><ExpandOutline /></NIcon></NButton>
          <NDropdown trigger="click" :options="[{ key: 'profile', label: '个人中心' }, { key: 'logout', label: '登出' }]" @select="value => value === 'logout' ? logout() : go('profile')">
            <NButton text :loading="leaving"><NIcon size="28"><PersonOutline /></NIcon><span class="user-email">{{ user?.email || subscription?.email || '账户' }}</span></NButton>
          </NDropdown>
        </div>
      </header>
      <section class="user-content">
        <NAlert v-if="locale !== 'zh-CN'" type="info" class="dashboard-alert">登录后页面目前仅提供简体中文。</NAlert>
        <template v-if="route === 'dashboard'">
          <NAlert v-if="secondaryFailed" type="warning" class="dashboard-alert">部分账户或公告信息读取失败。<NButton text @click="load">重试</NButton></NAlert>
          <NAlert v-if="stat && stat[0] > 0" type="warning" class="dashboard-alert">您还有 {{ stat[0] }} 个待支付的订单。<NButton text type="primary" @click="go('order')">立即支付</NButton></NAlert>
          <NAlert v-if="stat && stat[1] > 0" type="info" class="dashboard-alert">您有 {{ stat[1] }} 个工单正在处理中。<NButton text type="primary" @click="go('ticket')">立即查看</NButton></NAlert>
          <NCard v-for="notice in notices" :key="notice.id" class="dashboard-notice" @click="noticeOpen = notice"><NButton text>{{ notice.title }}</NButton></NCard>
          <NCard title="我的订阅" class="subscription-card">
            <template v-if="loading && !subscription"><NSkeleton text :repeat="4" /></template>
            <NAlert v-else-if="failed" type="error">订阅信息读取失败。<NButton :loading="loading" @click="load">重试</NButton></NAlert>
            <template v-else-if="subscription?.plan_id && subscription.plan">
              <div class="subscription-plan">{{ subscription.plan.name }}</div>
              <p class="subscription-expiry">{{ expiryText }}</p>
              <NProgress type="line" :percentage="percent" :height="8" :status="percent >= 100 ? 'error' : percent >= 70 ? 'warning' : 'success'">{{ Math.round(percent) }}%</NProgress>
              <div>已用 {{ gb(used) }} GB / 总计 {{ gb(subscription.transfer_enable) }} GB</div>
              <p v-if="subscription.next_reset_at" class="subscription-expiry">已用流量将在 {{ new Date(subscription.next_reset_at * 1000).toLocaleString('zh-CN') }} 重置</p>
              <NButton v-if="expired" @click="go(`plan/${subscription.plan_id}`)">续费订阅</NButton>
              <NButton v-else-if="percent >= 70" :loading="resetting" :disabled="resetting" @click="resetTraffic">重置已用流量</NButton>
            </template>
            <div v-else class="subscription-empty"><NButton size="large" @click="go('plan')">购买订阅</NButton></div>
          </NCard>
          <NCard title="捷径" class="shortcut-card" content-style="padding:0">
            <NList hoverable clickable>
              <NListItem @click="go('knowledge')"><div class="shortcut-row"><div><div>查看教程</div><small>学习如何使用 {{ title }}</small></div><NIcon size="32"><BookOutline /></NIcon></div></NListItem>
              <NListItem @click="actionsOpen = true"><div class="shortcut-row"><div><div>一键订阅</div><small>快速将节点导入对应客户端进行使用</small></div><NIcon size="32"><RadioOutline /></NIcon></div></NListItem>
              <NListItem @click="go(subscription?.plan_id ? `plan/${subscription.plan_id}` : 'plan')"><div class="shortcut-row"><div><div>续费订阅</div><small>对您当前的订阅进行购买</small></div><NIcon size="32"><TimeOutline /></NIcon></div></NListItem>
              <NListItem @click="go('ticket')"><div class="shortcut-row"><div><div>遇到问题</div><small>遇到问题可以通过工单与我们沟通</small></div><NIcon size="32"><HelpCircleOutline /></NIcon></div></NListItem>
            </NList>
          </NCard>
        </template>
        <template v-else-if="labels[route.split('/')[0]]">
          <slot />
        </template>
        <NCard v-else :title="routeName" class="subscription-card"><NAlert type="warning">页面不存在。</NAlert><NButton class="dashboard-return" @click="go('dashboard')">返回仪表盘</NButton></NCard>
      </section>
    </article>
  </NLayout>
  <NModal v-model:show="actionsOpen" preset="card" title="一键订阅" class="subscription-modal">
    <template v-if="subscription && subscribeUrl">
      <div class="protocol-picker">
        <div class="period-title">协议选择</div>
        <NCheckboxGroup :value="protocols" @update:value="onProtocols">
          <NCheckbox v-for="item in availableProtocols" :key="item.value" :value="item.value" :label="item.label" />
        </NCheckboxGroup>
      </div>
      <NList hoverable clickable class="client-list">
        <NListItem @click="copyEffective"><div class="shortcut-row"><span>复制订阅链接</span></div></NListItem>
        <NListItem @click="qrOpen = true"><div class="shortcut-row"><span>扫描二维码订阅</span></div></NListItem>
        <NListItem v-for="client in clientLinks" :key="client.name" @click="openClient(client.url)"><div class="shortcut-row"><span>导入到 {{ client.name }}</span></div></NListItem>
      </NList>
      <p class="subscription-link">{{ effectiveUrl }}</p>
    </template>
    <NAlert v-else type="warning">订阅信息不可用，请关闭后重试读取。</NAlert>
  </NModal>
  <NModal v-model:show="qrOpen" preset="card" title="扫描二维码订阅" class="subscription-modal"><NQrCode v-if="effectiveUrl" :value="effectiveUrl" :size="220" class="subscription-qr" /><p class="muted">使用支持扫码导入的客户端扫描上方二维码。</p></NModal>
  <!-- eslint-disable-next-line vue/no-v-html -- renderMarkdown 先整体转义，仅输出自身生成的受限标签 -->
  <NModal :show="Boolean(noticeOpen)" preset="card" :title="noticeOpen?.title" class="subscription-modal" @update:show="value => { if (!value) noticeOpen = null }"><div class="markdown-body notice-text" v-html="renderMarkdown(noticeOpen?.content || '')" /></NModal>
</template>
