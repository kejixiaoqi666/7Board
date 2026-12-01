<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { NAlert, NButton, NCard, NDescriptions, NDescriptionsItem, NEmpty, NInput, NRadioButton, NRadioGroup, NSkeleton, NTag, useMessage } from 'naive-ui'
import { AccountApiError, createAccountApi, type Coupon, type Plan } from '@sevenboard/api'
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

const LIST_PERIODS = [
  { key: 'onetime_price', label: '一次性' },
  { key: 'month_price', label: '月付' },
  { key: 'quarter_price', label: '季付' },
  { key: 'half_year_price', label: '半年付' },
  { key: 'year_price', label: '年付' },
  { key: 'two_year_price', label: '两年付' },
  { key: 'three_year_price', label: '三年付' },
  { key: 'reset_price', label: '重置流量' },
] as const
const DETAIL_PERIODS = [
  { key: 'month_price', label: '月付' },
  { key: 'quarter_price', label: '季付' },
  { key: 'half_year_price', label: '半年付' },
  { key: 'year_price', label: '年付' },
  { key: 'two_year_price', label: '两年付' },
  { key: 'three_year_price', label: '三年付' },
  { key: 'onetime_price', label: '一次性' },
  { key: 'reset_price', label: '重置流量' },
] as const
type PeriodKey = (typeof DETAIL_PERIODS)[number]['key']
type PriceMap = Record<string, number | null>

// SDK 当前只在接口上声明了商业方法，运行时可能尚未挂载；能力守卫保证页面在未就绪时只显示阻断提示。
const commerceReady = computed(() => typeof api.getPlans === 'function' && typeof api.createOrder === 'function')

const routeSegments = computed(() => props.route.split('/').filter(Boolean))
const isDetail = computed(() => routeSegments.value.length > 1)
const planId = computed(() => {
  const value = Number(routeSegments.value[1])
  return Number.isInteger(value) && value > 0 ? value : 0
})
const loading = ref(false)
const failed = ref(false)
const plans = ref<Plan[]>([])
const plan = ref<Plan | null>(null)
const period = ref<PeriodKey | ''>('')
const coupon = ref('')
const couponResult = ref<Coupon | null>(null)
const couponChecking = ref(false)
const couponError = ref('')
const creating = ref(false)
let disposed = false
let generation = 0
let knownSession = sessionStorage.getItem('auth_data')
let sessionTimer: number | undefined
let couponGeneration = 0

function authExpired(error: unknown): boolean {
  return error instanceof AccountApiError && (error.code === 'AUTH_REQUIRED' || error.status === 401 || error.status === 403)
}
function syncSession(): boolean {
  const next = sessionStorage.getItem('auth_data')
  if (next === knownSession) return false
  knownSession = next
  generation++
  loading.value = false
  failed.value = false
  period.value = ''
  plan.value = null
  plans.value = []
  coupon.value = ''
  couponGeneration++
  couponResult.value = null
  couponError.value = ''
  couponChecking.value = false
  creating.value = false
  if (!next) emit('expired')
  return true
}
function clearCoupon() {
  couponGeneration++
  couponResult.value = null
  couponError.value = ''
  couponChecking.value = false
}
function yuan(cents: number): string {
  return `¥${(cents / 100).toFixed(2)}`
}
function priceOf(key: PeriodKey, item: Plan): number {
  const price = (item as unknown as PriceMap)[key]
  return typeof price === 'number' ? price : 0
}
function availablePeriodsOf(item: Plan, detail = false) {
  const periods = detail ? DETAIL_PERIODS : LIST_PERIODS
  return periods.filter(entry => typeof (item as unknown as PriceMap)[entry.key] === 'number')
}
function firstPriceOf(item: Plan): { label: string; price: number } {
  const entry = availablePeriodsOf(item)[0]
  return entry ? { label: entry.label, price: priceOf(entry.key, item) } : { label: '月付', price: 0 }
}
function formatPlanContent(content: string): string {
  try {
    const parsed: unknown = JSON.parse(content)
    if (Array.isArray(parsed)) {
      const lines = parsed.map((item) => {
        if (typeof item === 'string') return item
        if (typeof item === 'number' || typeof item === 'boolean') return String(item)
        return ''
      }).filter(Boolean)
      if (lines.length === parsed.length) return lines.map((line) => `• ${line}`).join('\n')
    }
    if (typeof parsed === 'object' && parsed !== null && !Array.isArray(parsed)) {
      const entries = Object.entries(parsed as Record<string, unknown>)
        .filter(([, value]) => typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean')
        .map(([key, value]) => `${key}: ${String(value)}`)
      if (entries.length) return entries.join('\n')
    }
  } catch {
    // Content may be ordinary Markdown/plain text; preserve it as text.
  }
  return content
}
const availablePeriods = computed(() => (plan.value ? availablePeriodsOf(plan.value, true) : []))
const selectedPrice = computed(() => (plan.value && period.value ? priceOf(period.value, plan.value) : 0))
const finalPrice = computed(() => {
  if (!couponResult.value) return selectedPrice.value
  if (couponResult.value.type === 1) return Math.max(0, selectedPrice.value - couponResult.value.value)
  const discount = Math.floor(selectedPrice.value * couponResult.value.value / 100)
  return Math.max(0, selectedPrice.value - discount)
})
function resetMethod(value: number | null): string {
  switch (value) {
    case null: return '跟随系统设置'
    case 0: return '每月一号'
    case 1: return '按月重置'
    case 2: return '不重置'
    case 3: return '每年一月一号'
    case 4: return '按年重置'
    default: return '未说明'
  }
}

async function load(force = false) {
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
    if (isDetail.value) {
      const requestedPlanId = planId.value
      if (!requestedPlanId) { failed.value = true; return }
      const data = await api.getPlans(requestedPlanId) as Plan
      if (disposed || current !== generation || session !== sessionStorage.getItem('auth_data') || props.route !== requestedRoute) return
      plan.value = data
      period.value = (availablePeriods.value[0]?.key ?? '') as PeriodKey | ''
    } else {
      const data = await api.getPlans() as Plan[]
      if (disposed || current !== generation || session !== sessionStorage.getItem('auth_data') || props.route !== requestedRoute) return
      plans.value = data
    }
  } catch (error) {
    if (disposed || current !== generation || session !== sessionStorage.getItem('auth_data')) return
    failed.value = true
    if (authExpired(error)) emit('expired')
  } finally {
    if (!disposed && current === generation) loading.value = false
  }
}

async function checkCoupon() {
  const code = coupon.value.trim()
  clearCoupon()
  if (!code || !plan.value || !period.value || typeof api.checkCoupon !== 'function') return
  const requestGeneration = generation
  const requestCouponGeneration = ++couponGeneration
  const session = knownSession
  const selectedPlanId = plan.value.id
  const selectedPeriod = period.value
  couponChecking.value = true
  try {
    const result = await api.checkCoupon({ code, plan_id: selectedPlanId, period: selectedPeriod })
    const currentCode = coupon.value.trim()
    if (disposed || requestGeneration !== generation || requestCouponGeneration !== couponGeneration || session !== sessionStorage.getItem('auth_data') || props.route !== `plan/${selectedPlanId}` || currentCode !== code || period.value !== selectedPeriod) return
    couponResult.value = result
  } catch (error) {
    if (disposed || requestGeneration !== generation || requestCouponGeneration !== couponGeneration || session !== sessionStorage.getItem('auth_data')) return
    couponError.value = error instanceof AccountApiError ? error.message : '优惠码不可用'
    if (authExpired(error)) emit('expired')
  } finally {
    if (!disposed && requestCouponGeneration === couponGeneration) couponChecking.value = false
  }
}

async function createOrder() {
  if (creating.value) return
  if (!plan.value || !period.value) { message.warning('请先选择购买周期'); return }
  if (!commerceReady.value) { message.warning('商城接口尚未就绪，当前不会创建订单'); return }
  const selectedPlanId = plan.value.id
  const selectedPeriod = period.value
  const coupon_code = coupon.value.trim()
  const session = sessionStorage.getItem('auth_data')
  if (!session || session !== knownSession) { syncSession(); return }
  creating.value = true
  loading.value = false
  const current = ++generation
  try {
    const tradeNo = await api.createOrder({ plan_id: selectedPlanId, period: selectedPeriod, coupon_code: coupon_code || undefined })
    if (disposed || current !== generation || session !== sessionStorage.getItem('auth_data') || props.route !== `plan/${selectedPlanId}`) return
    message.success('订单已创建')
    window.location.hash = `#/order/${tradeNo}`
  } catch (error) {
    if (disposed || current !== generation || session !== sessionStorage.getItem('auth_data')) return
    message.error(error instanceof AccountApiError ? error.message : '创建订单失败，请重试')
    if (authExpired(error)) emit('expired')
  } finally {
    if (!disposed && current === generation) creating.value = false
  }
}

function goList() { window.location.hash = '#/plan' }
function goDetail(id: number) { window.location.hash = `#/plan/${id}` }

watch(() => props.route, () => {
  generation++
  plan.value = null
  plans.value = []
  period.value = ''
  coupon.value = ''
  clearCoupon()
  creating.value = false
  void load(true)
})
watch([period, coupon], () => clearCoupon())
onMounted(() => {
  sessionTimer = window.setInterval(() => {
    if (syncSession() && knownSession) void load()
  }, 250)
  void load()
})
onBeforeUnmount(() => {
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
    <template v-if="isDetail">
      <NCard class="commerce-card" :title="plan?.name || '套餐详情'">
        <template v-if="loading && !plan"><NSkeleton text :repeat="5" /></template>
        <NAlert v-else-if="failed && !plan" type="error" class="commerce-blocked">套餐信息读取失败。<NButton :loading="loading" @click="load(true)">重试</NButton></NAlert>
        <NEmpty v-else-if="!plan" description="未找到该套餐" class="commerce-empty">
          <template #extra><NButton @click="goList">返回套餐列表</NButton></template>
        </NEmpty>
        <template v-else>
          <NDescriptions :column="1" label-placement="left" bordered size="small" class="commerce-descriptions">
            <NDescriptionsItem label="流量">{{ plan.transfer_enable }} GiB</NDescriptionsItem>
            <NDescriptionsItem label="限速">{{ plan.speed_limit ? `${plan.speed_limit} Mbps` : '不限速' }}</NDescriptionsItem>
            <NDescriptionsItem label="设备数">{{ plan.device_limit ?? '不限' }}</NDescriptionsItem>
            <NDescriptionsItem label="重置方式">{{ resetMethod(plan.reset_traffic_method) }}</NDescriptionsItem>
          </NDescriptions>
          <div class="plan-tags">
            <NTag v-for="tag in plan.tags" :key="tag" size="small">{{ tag }}</NTag>
          </div>
          <p class="plan-content">{{ formatPlanContent(plan.content) }}</p>
          <h3 class="period-title">选择周期</h3>
          <NRadioGroup v-model:value="period" class="period-group">
            <NRadioButton v-for="entry in availablePeriods" :key="entry.key" :value="entry.key">
              {{ entry.label }} · {{ yuan(priceOf(entry.key, plan)) }}
            </NRadioButton>
          </NRadioGroup>
          <div class="order-form">
            <NInput v-model:value="coupon" placeholder="优惠码（可选）" :maxlength="40" :input-props="{ 'aria-label': '优惠码' }" @keyup.enter="checkCoupon" />
            <div class="coupon-actions">
              <NButton secondary :loading="couponChecking" :disabled="!coupon.trim() || !period" @click="checkCoupon">校验优惠码</NButton>
              <NButton v-if="couponResult || couponError" text @click="clearCoupon">清除校验</NButton>
            </div>
            <NAlert v-if="couponResult" type="success" class="commerce-blocked">优惠码有效：{{ couponResult.name }}，{{ couponResult.type === 1 ? `立减 ${yuan(couponResult.value)}` : `折扣 ${couponResult.value}%` }}。创建订单时仍会由服务端再次校验。</NAlert>
            <NAlert v-else-if="couponError" type="error" class="commerce-blocked">{{ couponError }}</NAlert>
            <NAlert v-else-if="coupon.trim()" type="info" class="commerce-blocked">优惠码将在创建订单时随订单提交校验。</NAlert>
            <div class="order-summary">
              <div class="order-total">应付 <del v-if="couponResult">{{ yuan(selectedPrice) }}</del> <strong>{{ yuan(finalPrice) }}</strong></div>
              <NButton type="primary" size="large" :loading="creating" :disabled="creating || !period" @click="createOrder">创建订单</NButton>
            </div>
          </div>
        </template>
      </NCard>
    </template>
    <template v-else>
      <NCard v-if="loading && !plans.length" class="commerce-card"><NSkeleton text :repeat="4" /></NCard>
      <NAlert v-else-if="failed" type="error" class="commerce-blocked">套餐列表读取失败。<NButton :loading="loading" @click="load(true)">重试</NButton></NAlert>
      <NEmpty v-else-if="!plans.length" description="暂无在售套餐" class="commerce-empty" />
      <div v-else class="plan-grid">
        <NCard v-for="item in plans" :key="item.id" class="plan-card" :title="item.name">
          <div class="plan-transfer">{{ item.transfer_enable }} GiB 流量</div>
          <div class="plan-tags">
            <NTag v-for="tag in item.tags" :key="tag" size="small">{{ tag }}</NTag>
          </div>
          <p class="plan-content">{{ formatPlanContent(item.content) }}</p>
          <div class="plan-price">{{ firstPriceOf(item).label }} {{ yuan(firstPriceOf(item).price) }}</div>
          <NButton type="primary" block @click="goDetail(item.id)">查看 / 购买</NButton>
        </NCard>
      </div>
    </template>
  </section>
</template>
