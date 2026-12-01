<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { NAlert, NButton, NCard, NEmpty, NForm, NFormItem, NInput, NInputNumber, NModal, NPagination, NSelect, NSkeleton, NStatistic, useMessage } from 'naive-ui'
import type { CommissionLog, InviteOverview, UserCommConfig } from '@sevenboard/api'
import { api, authExpired, copyText, dateTime, errorText, newIdempotencyKey, yuan } from './shared'
import './user-pages.css'

// 我的邀请：佣金概览、邀请码（生成/复制）、佣金发放记录、佣金划转到余额、佣金提现（上游 ticket/withdraw 工单）。
const emit = defineEmits<{ expired: [] }>()
const message = useMessage()
const overview = ref<InviteOverview | null>(null)
const config = ref<UserCommConfig | null>(null)
const logs = ref<CommissionLog[]>([])
const logTotal = ref(0)
const page = ref(1)
const PAGE_SIZE = 10
const loading = ref(false)
const failed = ref(false)
const logsLoading = ref(false)
const busy = ref(false)
const transferOpen = ref(false)
const transferAmount = ref<number | null>(null)
const withdrawOpen = ref(false)
const withdraw = ref({ method: null as string | null, account: '' })
let disposed = false
let transferKey = newIdempotencyKey()

const available = computed(() => overview.value?.stat[4] ?? 0)
const withdrawOptions = computed(() => (config.value?.withdraw_methods ?? []).map(value => ({ label: value, value })))
const canWithdraw = computed(() => config.value !== null && config.value.withdraw_close === 0)

function fail(error: unknown, fallback: string) {
  if (authExpired(error)) emit('expired')
  else message.error(errorText(error, fallback))
}
async function loadOverview() {
  loading.value = true
  failed.value = false
  try {
    const [invite, comm] = await Promise.all([api.getInvite(), api.getUserCommConfig()])
    if (disposed) return
    overview.value = invite
    config.value = comm
  } catch (error) {
    if (disposed) return
    failed.value = true
    fail(error, '邀请信息读取失败')
  } finally { if (!disposed) loading.value = false }
}
async function loadLogs() {
  logsLoading.value = true
  try {
    const result = await api.getInviteDetails(page.value, PAGE_SIZE)
    if (disposed) return
    logs.value = result.data
    logTotal.value = result.total
  } catch (error) { if (!disposed) fail(error, '佣金记录读取失败') } finally { if (!disposed) logsLoading.value = false }
}
async function generate() {
  if (busy.value) return
  busy.value = true
  try {
    await api.generateInviteCode()
    if (disposed) return
    message.success('已生成')
    await loadOverview()
  } catch (error) { if (!disposed) fail(error, '生成失败') } finally { if (!disposed) busy.value = false }
}
async function copyLink(code: string) {
  const link = `${window.location.origin}${window.location.pathname}#/register?code=${encodeURIComponent(code)}`
  if (await copyText(link)) message.success('邀请链接已复制')
  else message.error(`复制失败，请手动复制：${link}`)
}
async function transfer() {
  if (busy.value) return
  const amount = transferAmount.value
  if (typeof amount !== 'number' || !(amount > 0)) { message.error('请输入正确的划转金额'); return }
  const minor = Math.round(amount * 100)
  if (minor > available.value) { message.error('推广佣金余额不足'); return }
  busy.value = true
  try {
    await api.transferCommission(minor, transferKey)
    if (disposed) return
    transferKey = newIdempotencyKey()
    message.success('划转成功')
    transferOpen.value = false
    transferAmount.value = null
    await loadOverview()
  } catch (error) { if (!disposed) fail(error, '划转失败') } finally { if (!disposed) busy.value = false }
}
async function submitWithdraw() {
  if (busy.value) return
  if (!withdraw.value.method) { message.error('提现方式不能为空'); return }
  if (!withdraw.value.account.trim()) { message.error('提现账号不能为空'); return }
  busy.value = true
  try {
    await api.withdrawCommission({ withdraw_method: withdraw.value.method, withdraw_account: withdraw.value.account })
    if (disposed) return
    message.success('提现申请已提交，请在工单中跟进')
    withdrawOpen.value = false
    window.location.hash = '#/ticket'
  } catch (error) { if (!disposed) fail(error, '提交失败') } finally { if (!disposed) busy.value = false }
}
function onPage(value: number) { page.value = value; void loadLogs() }
onMounted(() => { void loadOverview(); void loadLogs() })
onBeforeUnmount(() => { disposed = true })
</script>

<template>
  <section class="user-page">
    <NCard title="我的邀请" class="user-card">
      <NSkeleton v-if="loading && !overview" text :repeat="3" />
      <NAlert v-else-if="failed && !overview" type="error">邀请信息读取失败。<NButton text type="primary" @click="loadOverview">重试</NButton></NAlert>
      <template v-else-if="overview">
        <div class="invite-balance">
          <NStatistic label="当前剩余佣金" :value="(available / 100).toFixed(2)"><template #prefix>¥</template></NStatistic>
          <div class="user-actions">
            <NButton type="primary" :disabled="available <= 0" @click="transferOpen = true">划转</NButton>
            <NButton v-if="canWithdraw" :disabled="available <= 0" @click="withdrawOpen = true">推广佣金提现</NButton>
          </div>
        </div>
        <div class="invite-stats">
          <div><span class="muted">已注册用户数</span><strong>{{ overview.stat[0] }} 人</strong></div>
          <div><span class="muted">佣金比例</span><strong>{{ overview.stat[3] }}%</strong></div>
          <div><span class="muted">确认中的佣金</span><strong>{{ yuan(overview.stat[2]) }}</strong></div>
          <div><span class="muted">累计获得佣金</span><strong>{{ yuan(overview.stat[1]) }}</strong></div>
        </div>
        <NAlert type="info" class="user-gap">确认中的佣金将在订单确认后计入可用佣金；可用佣金可划转到账户余额用于消费{{ canWithdraw ? '，或申请提现' : '' }}。</NAlert>
      </template>
    </NCard>
    <NCard title="邀请码管理" class="user-card">
      <template #header-extra><NButton type="primary" size="small" :loading="busy" :disabled="busy || !overview" @click="generate">生成邀请码</NButton></template>
      <NEmpty v-if="overview && !overview.codes.length" description="暂无邀请码，点击右上角生成" />
      <div v-else-if="overview" class="user-table" role="table" aria-label="邀请码">
        <div class="user-row user-row-head invite-row" role="row"><span>邀请码</span><span>访问量</span><span>创建时间</span><span>操作</span></div>
        <div v-for="code in overview.codes" :key="code.code" class="user-row invite-row" role="row">
          <span data-label="邀请码" class="mono">{{ code.code }}</span>
          <span data-label="访问量">{{ code.pv }}</span>
          <span data-label="创建时间">{{ dateTime(code.created_at) }}</span>
          <span data-label="操作"><NButton text type="primary" @click="copyLink(code.code)">复制链接</NButton></span>
        </div>
      </div>
    </NCard>
    <NCard title="佣金发放记录" class="user-card">
      <NSkeleton v-if="logsLoading && !logs.length" text :repeat="3" />
      <NEmpty v-else-if="!logs.length" description="暂无佣金记录" />
      <template v-else>
        <div class="user-table" role="table" aria-label="佣金发放记录">
          <div class="user-row user-row-head invite-row" role="row"><span>订单号</span><span>订单金额</span><span>佣金</span><span>时间</span></div>
          <div v-for="log in logs" :key="log.id" class="user-row invite-row" role="row">
            <span data-label="订单号" class="mono user-ellipsis">{{ log.trade_no }}</span>
            <span data-label="订单金额">{{ yuan(log.order_amount) }}</span>
            <span data-label="佣金">{{ yuan(log.get_amount) }}</span>
            <span data-label="时间">{{ dateTime(log.created_at) }}</span>
          </div>
        </div>
        <NPagination v-if="logTotal > PAGE_SIZE" class="user-gap" :page="page" :page-size="PAGE_SIZE" :item-count="logTotal" @update:page="onPage" />
      </template>
    </NCard>
    <NModal v-model:show="transferOpen" preset="card" title="推广佣金划转至余额" class="user-modal">
      <NAlert type="warning" class="user-gap">划转后的余额仅用于本站消费使用。</NAlert>
      <NForm label-placement="top" @submit.prevent="transfer">
        <NFormItem label="当前推广佣金余额"><NInput :value="(available / 100).toFixed(2)" disabled /></NFormItem>
        <NFormItem label="划转金额"><NInputNumber v-model:value="transferAmount" :min="0.01" :max="available / 100" :precision="2" placeholder="请输入需要划转到余额的金额" class="user-full" /></NFormItem>
        <div class="user-actions user-actions-end"><NButton @click="transferOpen = false">取消</NButton><NButton type="primary" attr-type="submit" :loading="busy" :disabled="busy">确定</NButton></div>
      </NForm>
    </NModal>
    <NModal v-model:show="withdrawOpen" preset="card" title="申请提现" class="user-modal">
      <NAlert type="info" class="user-gap">提现以工单形式提交，由管理员人工处理；提交前需满足提现门槛 {{ config?.commission_withdraw_limit ?? 100 }} 元。</NAlert>
      <NForm label-placement="top" @submit.prevent="submitWithdraw">
        <NFormItem label="提现方式"><NSelect v-model:value="withdraw.method" :options="withdrawOptions" placeholder="请选择提现方式" /></NFormItem>
        <NFormItem label="提现账号"><NInput v-model:value="withdraw.account" placeholder="请输入提现账号" :maxlength="200" /></NFormItem>
        <div class="user-actions user-actions-end"><NButton @click="withdrawOpen = false">取消</NButton><NButton type="primary" attr-type="submit" :loading="busy" :disabled="busy">确定</NButton></div>
      </NForm>
    </NModal>
  </section>
</template>
