<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue'
import { NAlert, NButton, NCard, NEmpty, NInput, NPagination, NSkeleton, NTag, useMessage } from 'naive-ui'
import type { GiftCardCheck, GiftCardUsage } from '@sevenboard/api'
import { api, authExpired, dateTime, errorText, traffic, yuan } from './shared'
import './user-pages.css'

// 礼品卡：先校验（预览奖励与可兑换原因），再确认兑换；下方为兑换历史。
const emit = defineEmits<{ expired: [] }>()
const message = useMessage()
const code = ref('')
const preview = ref<GiftCardCheck | null>(null)
const checking = ref(false)
const redeeming = ref(false)
const history = ref<GiftCardUsage[]>([])
const total = ref(0)
const page = ref(1)
const PAGE_SIZE = 10
const historyLoading = ref(false)
const historyFailed = ref(false)
let disposed = false

function fail(error: unknown, fallback: string) {
  if (authExpired(error)) emit('expired')
  else message.error(errorText(error, fallback))
}
type Rewards = Record<string, unknown>
function rewardText(rewards: Rewards): string {
  const parts: string[] = []
  const num = (key: string) => (typeof rewards[key] === 'number' ? (rewards[key] as number) : 0)
  if (num('balance')) parts.push(`余额 ${yuan(num('balance'))}`)
  if (num('transfer_enable')) parts.push(`流量 ${traffic(num('transfer_enable'))}`)
  if (num('expire_days')) parts.push(`有效期 ${num('expire_days')} 天`)
  if (num('device_limit')) parts.push(`设备数 ${num('device_limit')}`)
  if (rewards.plan_id) parts.push(`套餐 #${String(rewards.plan_id)}${num('plan_validity_days') ? ` ${num('plan_validity_days')} 天` : ''}`)
  if (rewards.reset_package) parts.push('重置流量')
  return parts.join('，') || '—'
}
async function check() {
  if (checking.value || redeeming.value) return
  if (!code.value.trim()) { message.warning('请输入礼品卡兑换码'); return }
  checking.value = true
  preview.value = null
  try {
    const result = await api.checkGiftCard(code.value.trim())
    if (!disposed) preview.value = result
  } catch (error) { if (!disposed) fail(error, '兑换码校验失败') } finally { if (!disposed) checking.value = false }
}
async function redeem() {
  if (redeeming.value || !preview.value?.can_redeem) return
  if (!window.confirm(`确认兑换「${preview.value.template_name}」？兑换后不可撤销。`)) return
  redeeming.value = true
  try {
    const result = await api.redeemGiftCard(code.value.trim())
    if (disposed) return
    message.success(`${result.message} ${rewardText(result.rewards)}`)
    code.value = ''
    preview.value = null
    page.value = 1
    await loadHistory()
  } catch (error) { if (!disposed) fail(error, '兑换失败') } finally { if (!disposed) redeeming.value = false }
}
async function loadHistory() {
  historyLoading.value = true
  historyFailed.value = false
  try {
    const result = await api.getGiftCardHistory(page.value, PAGE_SIZE)
    if (disposed) return
    history.value = result.data
    total.value = result.total
  } catch (error) {
    if (disposed) return
    historyFailed.value = true
    fail(error, '兑换历史读取失败')
  } finally { if (!disposed) historyLoading.value = false }
}
function onPage(value: number) { page.value = value; void loadHistory() }
onMounted(() => { void loadHistory() })
onBeforeUnmount(() => { disposed = true })
</script>

<template>
  <section class="user-page">
    <NCard title="兑换礼品卡" class="user-card">
      <form class="user-toolbar" @submit.prevent="check">
        <NInput v-model:value="code" placeholder="请输入礼品卡兑换码" :maxlength="64" clearable @update:value="preview = null" />
        <NButton attr-type="submit" :loading="checking" :disabled="checking || redeeming">校验</NButton>
      </form>
      <div v-if="preview" class="giftcard-preview">
        <div><strong>{{ preview.template_name }}</strong> <NTag size="small" :bordered="false">{{ preview.type_name }}</NTag></div>
        <div class="muted">可获得：{{ rewardText(preview.reward_preview) }}</div>
        <NAlert v-if="!preview.can_redeem" type="warning">{{ preview.reason || '该兑换码当前不可兑换' }}</NAlert>
        <NButton v-else type="primary" :loading="redeeming" :disabled="redeeming" @click="redeem">确认兑换</NButton>
      </div>
    </NCard>
    <NCard title="兑换记录" class="user-card">
      <template #header-extra><NButton size="small" :loading="historyLoading" @click="loadHistory">刷新</NButton></template>
      <NSkeleton v-if="historyLoading && !history.length" text :repeat="3" />
      <NAlert v-else-if="historyFailed && !history.length" type="error">兑换历史读取失败。<NButton text type="primary" @click="loadHistory">重试</NButton></NAlert>
      <NEmpty v-else-if="!history.length" description="暂无兑换记录" />
      <template v-else>
        <div class="user-table" role="table" aria-label="兑换记录">
          <div class="user-row user-row-head invite-row" role="row"><span>兑换码</span><span>礼品卡</span><span>获得奖励</span><span>时间</span></div>
          <div v-for="item in history" :key="item.id" class="user-row invite-row" role="row">
            <span data-label="兑换码" class="mono">{{ item.code }}</span>
            <span data-label="礼品卡">{{ item.template_name }}（{{ item.template_type_name }}）</span>
            <span data-label="获得奖励">{{ rewardText(item.rewards_given) }}</span>
            <span data-label="时间">{{ dateTime(item.created_at) }}</span>
          </div>
        </div>
        <NPagination v-if="total > PAGE_SIZE" class="user-gap" :page="page" :page-size="PAGE_SIZE" :item-count="total" @update:page="onPage" />
      </template>
    </NCard>
  </section>
</template>
