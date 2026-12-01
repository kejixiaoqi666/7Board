<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { darkTheme, NButton, NConfigProvider, NLoadingBarProvider, NMessageProvider, type GlobalThemeOverrides } from 'naive-ui'
import AuthPage from './AuthPage.vue'
import RouteProgress from './RouteProgress.vue'
import DashboardPage from './DashboardPage.vue'
import PlanPage from './PlanPage.vue'
import OrderPage from './OrderPage.vue'
import NodePage from './NodePage.vue'
import TrafficPage from './TrafficPage.vue'
import NoticePage from './NoticePage.vue'
import KnowledgePage from './KnowledgePage.vue'
import TicketPage from './TicketPage.vue'
import InvitePage from './InvitePage.vue'
import GiftCardPage from './GiftCardPage.vue'
import ProfilePage from './ProfilePage.vue'
import { copyFor, locales, type Locale } from './i18n'

const savedLocale = localStorage.getItem('sevenboard.locale')
const locale = ref<Locale>(locales.includes(savedLocale as Locale) ? savedLocale as Locale : 'zh-CN')
const readRoute = () => window.location.hash.replace(/^#\/?/, '').split('?')[0] || 'login'
const route = ref(readRoute())
const hash = ref(window.location.hash)
const media = window.matchMedia('(prefers-color-scheme: dark)')
const isDark = ref(media.matches)
const loggedIn = ref(Boolean(sessionStorage.getItem('auth_data')))
const settings = window.settings ?? {}
const title = typeof settings.title === 'string' ? settings.title : 'Xboard'
const description = typeof settings.description === 'string' ? settings.description : 'Xboard'
const copy = computed(() => copyFor(locale.value))
const publicPage = computed(() => ['login', 'register', 'forgetpassword'].includes(route.value))
const planPage = computed(() => route.value === 'plan' || route.value.startsWith('plan/'))
const orderPage = computed(() => route.value === 'order' || route.value.startsWith('order/'))
const section = computed(() => route.value.split('/')[0])
const theme: GlobalThemeOverrides = {
  common: { fontFamily: '"Encode Sans Condensed", sans-serif', primaryColor: '#316c72', primaryColorHover: '#316c72e3', primaryColorPressed: '#2b4c59' },
}

function safeAsset(value: unknown) {
  if (typeof value !== 'string' || !value) return ''
  try {
    const url = new URL(value, window.location.origin)
    return ['http:', 'https:'].includes(url.protocol) ? url.href : ''
  } catch { return '' }
}
const background = safeAsset(settings.background_url)
const logo = safeAsset(settings.logo)
function go(page: string) { window.location.hash = `#/${page}` }
function onRoute() {
  hash.value = window.location.hash
  route.value = readRoute()
  if (!publicPage.value && !loggedIn.value) go('login')
}
function changeLocale(value: string) {
  if (!locales.includes(value as Locale)) return
  locale.value = value as Locale
  localStorage.setItem('sevenboard.locale', value)
}
function onAuthSuccess(redirect?: string) {
  loggedIn.value = true
  // 只接受站内路由名（上游 redirect 参数），拒绝任何带协议/斜杠开头的外部地址。
  go(redirect && /^[a-z][a-z0-9/_-]{0,63}$/i.test(redirect) ? redirect : 'dashboard')
}
function logout() { sessionStorage.removeItem('auth_data'); loggedIn.value = false; go('login') }
function onTheme(event: MediaQueryListEvent) { isDark.value = event.matches }
watch([route, locale], () => {
  const name = route.value === 'register' ? copy.value.register : route.value === 'forgetpassword' ? copy.value.resetPassword : publicPage.value ? copy.value.login : ({ dashboard: '仪表盘', plan: '购买订阅', order: '我的订单', node: '节点状态', traffic: '流量明细', notice: '公告', knowledge: '使用文档', ticket: '我的工单', invite: '我的邀请', giftcard: '礼品卡', profile: '个人中心' }[route.value.split('/')[0]] || '仪表盘')
  document.title = `${name} | ${title}`
}, { immediate: true })
onMounted(() => {
  window.addEventListener('hashchange', onRoute)
  media.addEventListener('change', onTheme)
  if (!window.location.hash) go('login')
  onRoute()
})
onBeforeUnmount(() => {
  window.removeEventListener('hashchange', onRoute)
  media.removeEventListener('change', onTheme)
})
</script>

<template>
  <NConfigProvider :theme="isDark ? darkTheme : null" :theme-overrides="theme">
    <NLoadingBarProvider>
      <NMessageProvider>
        <RouteProgress :hash="hash" />
        <DashboardPage v-if="!publicPage && loggedIn" :route="route" :locale="locale" :title="title" :dark="isDark" @expired="logout" @locale="changeLocale" @theme="isDark = !isDark">
          <PlanPage v-if="planPage" :route="route" :locale="locale" :title="title" :dark="isDark" @expired="logout" @locale="changeLocale" @theme="isDark = !isDark" />
          <OrderPage v-else-if="orderPage" :route="route" :locale="locale" :title="title" :dark="isDark" @expired="logout" @locale="changeLocale" @theme="isDark = !isDark" />
          <NodePage v-else-if="section === 'node'" @expired="logout" />
          <TrafficPage v-else-if="section === 'traffic'" @expired="logout" />
          <NoticePage v-else-if="section === 'notice'" @expired="logout" />
          <KnowledgePage v-else-if="section === 'knowledge'" :route="route" @expired="logout" />
          <TicketPage v-else-if="section === 'ticket'" :route="route" @expired="logout" />
          <InvitePage v-else-if="section === 'invite'" @expired="logout" />
          <GiftCardPage v-else-if="section === 'giftcard'" @expired="logout" />
          <ProfilePage v-else-if="section === 'profile'" @expired="logout" />
        </DashboardPage>
        <main v-else class="app-shell" :class="{ 'is-dark': isDark }" :style="background ? { backgroundImage: `url(${JSON.stringify(background)})` } : undefined">
        <AuthPage v-if="publicPage" :key="hash" :mode="route as 'login' | 'register' | 'forgetpassword'" :locale="locale" :title="title" :description="description" :logo="logo" @locale="changeLocale" @success="onAuthSuccess" />
        <section v-else class="dashboard-boundary">
          <h1>{{ title }}</h1><p>{{ copy.unknownRoute }}</p><NButton @click="go('login')">{{ copy.backLogin }}</NButton>
        </section>
      </main>
      </NMessageProvider>
    </NLoadingBarProvider>
  </NConfigProvider>
</template>
