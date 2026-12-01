<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { NAlert, NButton, NCard, NDescriptions, NDescriptionsItem, NEmpty, NList, NListItem, NModal, NQrCode, NRadio, NRadioGroup, NSkeleton, NTag, useMessage } from 'naive-ui'
import { AccountApiError, createAccountApi, type Order, type PaymentMethod } from '@sevenboard/api'
import { safeHref } from './markdown'
import type { Locale } from './i18n'
import './commerce.css'

// 与 DashboardPage 相同的外挂接口，便于 App 统一挂载。
const props = defineProps<{ route: string; locale: Locale; title: string; dark: boolean }>()
const emit = defineEmits<{ expired: []; locale: [value: string]; theme: [] }>()
const message = useMessage()
const api = createAccountApi({
  baseUrl: import.meta.env.VITE_API_BASE_URL || `${(window.routerBase || '/').replace(/\/$/, '')}/api/v1`,
  getAuthData: () => sessionStorage.getItem('auth_data'),
})

/** 订单状态：0=待支付、1=支付确认中、2=取消/失败、3=已支付、4=已退款。 */
const STATUS_TEXT: Record<number, string> = { 0: '待支付', 1: '支付确认中', 2: '已取消', 3: '已支付', 4: '已退款' }
const STATUS_TAG: Record<number, 'default' | 'info' | 'warning' | 'success' | 'error'> = { 0: 'warning', 1: 'info', 2: 'default', 3: 'success', 4: 'error' }
const POLL_INTERVAL_MS = 1500

// SDK 当前只在接口上声明了商业方法，运行时可能尚未挂载；能力守卫保证页面在未就绪时只显示阻断提示。
const commerceReady = computed(() => typeof api.getOrders === 'function' && typeof api.getOrderDetail === 'function' && typeof api.cancelOrder === 'function' && typeof api.checkOrder === 'function')

const routeSegments = computed(() => props.route.split('/').filter(Boolean))
const isDetail = computed(() => routeSegments.value.length > 1)
const tradeNo = computed(() => routeSegments.value[1] ?? '')
const orders = ref<Order[]>([])
const order = ref<Order | null>(null)
const loading = ref(false)
const failed = ref(false)
const cancelling = ref(false)
const pollBusy = ref(false)
let disposed = false
let generation = 0
let knownSession = sessionStorage.getItem('auth_data')
let sessionTimer: number | undefined
let pollTimer: number | undefined
let pollGeneration = 0

function authExpired(error: unknown): boolean {
  return error instanceof AccountApiError && (error.code === 'AUTH_REQUIRED' || error.status === 401 || error.status === 403)
}
function syncSession(): boolean {
  const next = sessionStorage.getItem('auth_data')
  if (next === knownSession) return false
  knownSession = next
  generation++
  stopPolling()
  loading.value = false
  failed.value = false
  cancelling.value = false
  orders.value = []
  order.value = null
  if (!next) emit('expired')
  return true
}
function yuan(cents: number): string {
  return `¥${(cents / 100).toFixed(2)}`
}
function statusText(status: number): string {
  return STATUS_TEXT[status] ?? '未知状态'
}
function periodText(period: string): string {
  const labels: Record<string, string> = {
    month_price: '月付', monthly: '月付',
    quarter_price: '季付', quarterly: '季付',
    half_year_price: '半年付', half_yearly: '半年付',
    year_price: '年付', yearly: '年付',
    two_year_price: '两年付', two_yearly: '两年付',
    three_year_price: '三年付', three_yearly: '三年付',
    onetime_price: '一次性', onetime: '一次性',
    reset_price: '流量重置', reset_traffic: '流量重置',
  }
  return labels[period] ?? period
}
function statusTag(status: number) {
  return STATUS_TAG[status] ?? 'default'
}
function stopPolling() {
  if (pollTimer !== undefined) { window.clearInterval(pollTimer); pollTimer = undefined }
  pollGeneration++
  pollBusy.value = false
}

async function loadOrders(force = false) {
  if (disposed) return
  syncSession()
  if (!knownSession) { emit('expired'); return }
  if (loading.value && !force) return
  const current = ++generation
  const session = knownSession
  const requestedRoute = props.route
  loading.value = true
  failed.value = false
  try {
    const data = await api.getOrders()
    if (disposed || current !== generation || session !== sessionStorage.getItem('auth_data') || props.route !== requestedRoute) return
    orders.value = [...data].sort((a, b) => b.id - a.id)
  } catch (error) {
    if (disposed || current !== generation || session !== sessionStorage.getItem('auth_data') || props.route !== requestedRoute) return
    failed.value = true
    if (authExpired(error)) emit('expired')
  } finally {
    if (!disposed && current === generation) loading.value = false
  }
}

async function loadOrder(force = false) {
  if (disposed) return
  syncSession()
  if (!knownSession) { emit('expired'); return }
  if (loading.value && !force) return
  const current = ++generation
  const session = knownSession
  const requestedRoute = props.route
  const requestedTradeNo = tradeNo.value
  loading.value = true
  failed.value = false
  try {
    if (!requestedTradeNo) { failed.value = true; return }
    const data = await api.getOrderDetail(requestedTradeNo)
    if (disposed || current !== generation || session !== sessionStorage.getItem('auth_data') || props.route !== requestedRoute || tradeNo.value !== requestedTradeNo) return
    order.value = data
    syncPolling(data.status, requestedTradeNo, session)
    if (data.status === 0) void loadMethods()
  } catch (error) {
    if (disposed || current !== generation || session !== sessionStorage.getItem('auth_data') || props.route !== requestedRoute) return
    failed.value = true
    if (authExpired(error)) emit('expired')
  } finally {
    if (!disposed && current === generation) loading.value = false
  }
}

/** 仅当订单仍处于待支付/支付确认中（0/1）时轮询状态，约 1500ms 一次，卸载即清理。 */
function syncPolling(status: number, requestedTradeNo: string, session: string) {
  stopPolling()
  if (disposed || !requestedTradeNo || (status !== 0 && status !== 1)) return
  const tick = ++pollGeneration
  pollTimer = window.setInterval(async () => {
    if (disposed || tick !== pollGeneration || pollBusy.value || tradeNo.value !== requestedTradeNo || session !== sessionStorage.getItem('auth_data')) return
    pollBusy.value = true
    try {
      const current = await api.checkOrder(requestedTradeNo)
      if (disposed || tick !== pollGeneration || tradeNo.value !== requestedTradeNo || session !== sessionStorage.getItem('auth_data')) return
      if (current !== 0 && current !== 1) {
        stopPolling()
        if (order.value?.trade_no === requestedTradeNo) order.value.status = current
        void loadOrder(true)
      }
    } catch (error) {
      if (disposed || tick !== pollGeneration) return
      // 轮询失败保持静默，下一轮继续；鉴权失效则退出。
      if (authExpired(error)) { stopPolling(); emit('expired') }
    } finally {
      if (tick === pollGeneration) pollBusy.value = false
    }
  }, POLL_INTERVAL_MS)
}

async function cancelOrder() {
  if (cancelling.value || !order.value || !tradeNo.value) return
  if (!window.confirm('确认取消该订单？取消后无法恢复。')) return
  const requestedTradeNo = tradeNo.value
  const session = sessionStorage.getItem('auth_data')
  if (!session || session !== knownSession) { syncSession(); return }
  const current = ++generation
  stopPolling()
  loading.value = false
  cancelling.value = true
  try {
    await api.cancelOrder(requestedTradeNo)
    if (disposed || current !== generation || session !== sessionStorage.getItem('auth_data') || tradeNo.value !== requestedTradeNo) return
    message.success('订单已取消')
    await loadOrder(true)
  } catch (error) {
    if (disposed || current !== generation || session !== sessionStorage.getItem('auth_data') || tradeNo.value !== requestedTradeNo) return
    message.error(error instanceof AccountApiError ? error.message : '取消失败，请重试')
    if (authExpired(error)) {
      emit('expired')
    } else {
      // 取消失败时恢复详情读取与 status 0/1 轮询，避免页面停留在旧状态。
      await loadOrder(true)
    }
  } finally {
    if (!disposed) cancelling.value = false
  }
}

/** 收银台：待支付订单读取支付方式；按上游 checkout 语义处理 true=已支付、0=二维码/指引、1=跳转支付页（仅 http/https）。 */
const methods = ref<PaymentMethod[]>([])
const methodsFailed = ref(false)
const methodId = ref<number | null>(null)
const paying = ref(false)
const qrData = ref('')
const selectedMethod = computed(() => methods.value.find(item => item.id === methodId.value) ?? null)
/** 手续费按上游：应付金额 × 百分比 + 固定费，金额均为整数分。 */
const handlingFee = computed(() => {
  const method = selectedMethod.value
  if (!method || !order.value) return 0
  return Math.round(order.value.total_amount * method.handling_fee_percent / 100) + method.handling_fee_fixed
})
async function loadMethods() {
  methodsFailed.value = false
  try {
    const data = await api.getPaymentMethods()
    if (disposed) return
    methods.value = data
    if (!data.some(item => item.id === methodId.value)) methodId.value = data[0]?.id ?? null
  } catch (error) {
    if (disposed) return
    methodsFailed.value = true
    if (authExpired(error)) emit('expired')
  }
}
async function pay() {
  if (paying.value || !order.value || order.value.status !== 0 || !tradeNo.value) return
  const needsMethod = order.value.total_amount > 0
  if (needsMethod && methodId.value === null) { message.warning('请选择支付方式'); return }
  const requestedTradeNo = tradeNo.value
  paying.value = true
  try {
    const result = await api.checkout({ trade_no: requestedTradeNo, ...(needsMethod && methodId.value !== null ? { method: methodId.value } : {}) })
    if (disposed || tradeNo.value !== requestedTradeNo) return
    if (result.data === true) {
      message.success('支付成功')
      await loadOrder(true)
    } else if (result.type === 1) {
      const href = safeHref(result.data, true)
      if (!href) { message.error('支付渠道返回的地址无效'); return }
      message.info('正在前往收银台')
      window.location.assign(href)
    } else {
      qrData.value = result.data
    }
  } catch (error) {
    if (disposed) return
    message.error(error instanceof AccountApiError ? error.message : '支付失败，请重试')
    if (authExpired(error)) emit('expired')
  } finally {
    if (!disposed) paying.value = false
  }
}

function goList() { window.location.hash = '#/order' }
function goOrder(value: string) { window.location.hash = `#/order/${value}` }

// 收银台弹窗只属于当前这一笔待支付订单：切换路由或订单离开待支付状态后必须关闭，不能留在列表页或其它订单上。
watch(() => order.value?.status, (status) => { if (status !== undefined && status !== 0) qrData.value = '' })
watch(() => props.route, () => {
  generation++
  stopPolling()
  qrData.value = ''
  orders.value = []
  order.value = null
  void (isDetail.value ? loadOrder(true) : loadOrders(true))
})
onMounted(() => {
  sessionTimer = window.setInterval(() => {
    if (syncSession() && knownSession) void (isDetail.value ? loadOrder(true) : loadOrders(true))
  }, 250)
  void (isDetail.value ? loadOrder() : loadOrders())
})
onBeforeUnmount(() => {
  stopPolling()
  disposed = true
  generation++
  window.clearInterval(sessionTimer)
})
</script>

<template>
  <section class="commerce-page">
    <NAlert v-if="!commerceReady" type="warning" class="commerce-blocked">
      商城接口尚未就绪（SDK 未挂载商业方法），当前不会发送任何交易请求。
    </NAlert>
    <NModal :show="Boolean(qrData)" preset="card" title="扫码支付" class="subscription-modal" @update:show="value => { if (!value) qrData = '' }">
      <NQrCode v-if="safeHref(qrData, true)" :value="qrData" class="subscription-qr" />
      <p class="subscription-link">{{ qrData }}</p>
      <p class="muted">完成支付后本页会自动刷新订单状态。</p>
    </NModal>
    <template v-if="isDetail">
      <NCard class="commerce-card" :title="`订单 ${order?.trade_no || ''}`">
        <template v-if="loading && !order"><NSkeleton text :repeat="5" /></template>
        <NAlert v-else-if="failed && !order" type="error" class="commerce-blocked">订单读取失败。<NButton :loading="loading" @click="loadOrder(true)">重试</NButton></NAlert>
        <NEmpty v-else-if="!order" description="未找到该订单" class="commerce-empty" />
        <template v-else>
          <NAlert v-if="order.status === 0" type="warning" class="commerce-blocked">
            该订单待支付，请选择支付方式完成付款；超时未支付的订单将自动关闭。
          </NAlert>
          <NAlert v-else-if="order.status === 1" type="info" class="commerce-blocked">
            支付确认中，系统每 {{ POLL_INTERVAL_MS / 1000 }} 秒自动刷新订单状态。
          </NAlert>
          <NDescriptions :column="1" label-placement="left" bordered size="small" class="commerce-descriptions">
            <NDescriptionsItem label="状态"><NTag :type="statusTag(order.status)">{{ statusText(order.status) }}</NTag></NDescriptionsItem>
            <NDescriptionsItem label="订单号">{{ order.trade_no }}</NDescriptionsItem>
            <NDescriptionsItem label="套餐">{{ order.plan?.name || '—' }}</NDescriptionsItem>
            <NDescriptionsItem label="周期">{{ periodText(order.period) }}</NDescriptionsItem>
            <NDescriptionsItem label="金额">{{ yuan(order.total_amount) }}</NDescriptionsItem>
            <NDescriptionsItem v-if="order.discount_amount > 0" label="优惠">{{ yuan(order.discount_amount) }}</NDescriptionsItem>
            <NDescriptionsItem label="创建时间">{{ new Date(order.created_at * 1000).toLocaleString('zh-CN') }}</NDescriptionsItem>
            <NDescriptionsItem v-if="order.paid_at" label="支付时间">{{ new Date(order.paid_at * 1000).toLocaleString('zh-CN') }}</NDescriptionsItem>
          </NDescriptions>
          <template v-if="order.status === 0 && order.total_amount > 0">
            <div class="period-title">支付方式</div>
            <NAlert v-if="methodsFailed" type="error" class="commerce-blocked">支付方式读取失败。<NButton text type="primary" @click="loadMethods">重试</NButton></NAlert>
            <NAlert v-else-if="!methods.length" type="warning" class="commerce-blocked">站点暂未开放可用的支付方式，请联系客服。</NAlert>
            <NRadioGroup v-else v-model:value="methodId" class="payment-methods">
              <NRadio v-for="method in methods" :key="method.id" :value="method.id" class="payment-method">
                <span>{{ method.name }}</span>
                <small v-if="method.handling_fee_fixed || method.handling_fee_percent" class="muted">（手续费 {{ method.handling_fee_percent ? `${method.handling_fee_percent}%` : '' }}{{ method.handling_fee_percent && method.handling_fee_fixed ? ' + ' : '' }}{{ method.handling_fee_fixed ? yuan(method.handling_fee_fixed) : '' }}）</small>
              </NRadio>
            </NRadioGroup>
            <div v-if="handlingFee > 0" class="order-total commerce-blocked">手续费 {{ yuan(handlingFee) }}，合计 <strong>{{ yuan(order.total_amount + handlingFee) }}</strong></div>
          </template>
          <div class="commerce-actions">
            <NButton v-if="order.status === 0" :loading="cancelling" :disabled="cancelling || paying" @click="cancelOrder">取消订单</NButton>
            <NButton v-if="order.status === 0" type="primary" :loading="paying" :disabled="cancelling || paying || (order.total_amount > 0 && methodId === null)" @click="pay">{{ order.total_amount > 0 ? '结账' : '确认支付' }}</NButton>
            <NButton @click="goList">返回订单列表</NButton>
          </div>
        </template>
      </NCard>
    </template>
    <template v-else>
      <NCard v-if="loading && !orders.length" class="commerce-card"><NSkeleton text :repeat="4" /></NCard>
      <NAlert v-else-if="failed" type="error" class="commerce-blocked">订单列表读取失败。<NButton :loading="loading" @click="loadOrders(true)">重试</NButton></NAlert>
      <NEmpty v-else-if="!orders.length" description="暂无订单" class="commerce-empty" />
      <NList v-else hoverable clickable class="order-list">
        <NListItem v-for="item in orders" :key="item.id" @click="goOrder(item.trade_no)">
          <div class="order-row">
            <div class="order-main">
              <div class="order-plan">{{ item.plan?.name || '套餐订单' }} <NTag :type="statusTag(item.status)" size="small">{{ statusText(item.status) }}</NTag></div>
              <div class="order-meta">{{ item.trade_no }} · {{ new Date(item.created_at * 1000).toLocaleString('zh-CN') }}</div>
            </div>
            <div class="order-amount">{{ yuan(item.total_amount) }}</div>
          </div>
        </NListItem>
      </NList>
    </template>
  </section>
</template>