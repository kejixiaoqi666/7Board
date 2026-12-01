<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue'
import { NAlert, NButton, NCard, NCheckbox, NDivider, NDropdown, NIcon, NInput, NInputGroup, NSelect, useMessage } from 'naive-ui'
import { GlobeOutline } from '@vicons/ionicons5'
import { Login } from '@vicons/carbon'
import { AccountApiError, createAccountApi, type GuestConfig } from '@sevenboard/api'
import { copyFor, termsPartsFor, type Locale } from './i18n'

const props = defineProps<{ mode: 'login' | 'register' | 'forgetpassword'; locale: Locale; title: string; description: string; logo: string }>()
const emit = defineEmits<{ locale: [value: string]; success: [redirect?: string] }>()
const copy = computed(() => copyFor(props.locale))
const terms = computed(() => termsPartsFor(props.locale))
const message = useMessage()
const query = new URLSearchParams(window.location.hash.split('?').slice(1).join('?'))
const invitation = query.get('code') ?? ''
const verifyToken = query.get('verify') ?? ''
const verifyRedirect = query.get('redirect') ?? 'dashboard'
const verifying = ref(false)
const mailLinkOpen = ref(false)
const mailLinkSending = ref(false)
const form = reactive({ email: '', password: '', confirm: '', email_code: '', invite_code: invitation, suffix: '' })
const config = ref<GuestConfig | null>(null)
const configError = ref(false)
const loadingConfig = ref(false)
const pending = ref(false)
const sending = ref(false)
const remaining = ref(0)
const agreed = ref(true)
let disposed = false
let countdown: ReturnType<typeof setInterval> | undefined
let resetTimer: number | undefined
const base = import.meta.env.VITE_API_BASE_URL || `${(window.routerBase || '/').replace(/\/$/, '')}/api/v1`
const api = createAccountApi({ baseUrl: base })
const isRegister = computed(() => props.mode === 'register')
const isReset = computed(() => props.mode === 'forgetpassword')
const needsCode = computed(() => isReset.value || (isRegister.value && config.value?.is_email_verify === 1))
const needsCaptcha = computed(() => config.value?.is_captcha === 1 || config.value?.is_recaptcha === 1)
const suffixes = computed(() => Array.isArray(config.value?.email_whitelist_suffix) && props.mode !== 'login'
  ? config.value.email_whitelist_suffix.map(value => ({ label: `@${value}`, value: `@${value}` })) : [])
const email = computed(() => suffixes.value.length ? `${form.email}${form.suffix}` : form.email)
const action = computed(() => props.mode === 'login' ? copy.value.signIn : isRegister.value ? copy.value.signUp : copy.value.resetPassword)
const languages = [
  { key: 'zh-CN', label: '简体中文' }, { key: 'zh-TW', label: '繁體中文' }, { key: 'en-US', label: 'English' },
  { key: 'fa-IR', label: 'Iran' }, { key: 'ja-JP', label: '日本語' }, { key: 'vi-VN', label: 'Tiếng Việt' },
  { key: 'ko-KR', label: '한국어' }, { key: 'ru-RU', label: 'Русский' },
]
const languageLabel = computed(() => languages.find(language => language.key === props.locale)?.label)
const invitePlaceholder = computed(() => `${copy.value.inviteCode}（${config.value?.is_invite_force ? copy.value.required : copy.value.optional}）`)
const termsUrl = computed(() => {
  if (!config.value?.tos_url) return ''
  try {
    const url = new URL(config.value.tos_url, window.location.origin)
    return ['http:', 'https:'].includes(url.protocol) ? url.href : ''
  } catch { return '' }
})

async function loadConfig() {
  if (disposed || loadingConfig.value) return
  loadingConfig.value = true
  try {
    const result = await api.getGuestConfig()
    if (disposed) return
    config.value = result
    configError.value = false
    if (result.tos_url) agreed.value = false
    if (Array.isArray(result.email_whitelist_suffix) && result.email_whitelist_suffix.length) {
      form.suffix = `@${result.email_whitelist_suffix[0]}`
    }
  } catch {
    if (!disposed) configError.value = true
  } finally {
    if (!disposed) loadingConfig.value = false
  }
}
function validEmail() {
  if (!form.email) {
    message.error(copy.value.emailRequired)
    return false
  }
  return true
}
function reportError(error: unknown) {
  message.error(error instanceof AccountApiError ? error.message : copy.value.loginFailed)
}
async function sendCode() {
  if (sending.value || pending.value || remaining.value || !config.value || configError.value || loadingConfig.value) return
  if (!validEmail()) return
  if (needsCaptcha.value) { message.error(copy.value.captchaBlocked); return }
  sending.value = true
  try {
    await api.sendEmailVerify({ email: email.value })
    if (disposed) return
    message.success(copy.value.emailSent)
    remaining.value = 60
    countdown = setInterval(() => {
      remaining.value -= 1
      if (remaining.value <= 0) { clearInterval(countdown); countdown = undefined }
    }, 1000)
  } catch (error) { if (!disposed) reportError(error) }
  finally { if (!disposed) sending.value = false }
}
async function submit() {
  if (pending.value || sending.value || !config.value || configError.value || loadingConfig.value) return
  if (props.mode === 'login') {
    if (!form.email || !form.password) { message.warning(copy.value.loginRequired); return }
  } else {
    if (!form.email) { message.error(copy.value.emailRequired); return }
    if (!form.password) { message.warning(copy.value.passwordRequired); return }
    if (!form.confirm || form.confirm !== form.password) { message.warning(copy.value.passwordMismatch); return }
  }
  if (isRegister.value && termsUrl.value && !agreed.value) { message.warning(copy.value.termsRequired); return }
  if (needsCaptcha.value) { message.error(copy.value.captchaBlocked); return }
  pending.value = true
  try {
    if (isReset.value) {
      await api.resetPassword({ email: email.value, password: form.password, email_code: form.email_code })
      if (disposed) return
      message.success(copy.value.resetSuccess)
      clearTimeout(resetTimer)
      resetTimer = window.setTimeout(() => {
        if (disposed) return
        window.location.hash = '#/login'
      }, 500)
    } else {
      const session = isRegister.value
        ? await api.register({ email: email.value, password: form.password, invite_code: form.invite_code, email_code: form.email_code })
        : await api.login({ email: email.value, password: form.password })
      if (disposed) return
      sessionStorage.setItem('auth_data', session.auth_data)
      emit('success')
    }
  } catch (error) { if (!disposed) reportError(error) }
  finally { if (!disposed) pending.value = false }
}
/** 邮件链接/快捷登录：#/login?verify=<一次性令牌>&redirect=<路由>，令牌换会话后立即从地址栏移除。 */
async function loginWithVerify() {
  if (!verifyToken || props.mode !== 'login') return
  verifying.value = true
  window.history.replaceState(null, '', `${window.location.pathname}${window.location.search}#/login`)
  try {
    const session = await api.token2Login(verifyToken)
    if (disposed) return
    sessionStorage.setItem('auth_data', session.auth_data)
    message.success('登录成功')
    emit('success', verifyRedirect)
  } catch (error) {
    if (!disposed) message.error(error instanceof AccountApiError ? error.message : '登录链接无效或已过期')
  } finally {
    if (!disposed) verifying.value = false
  }
}
async function sendMailLink() {
  if (mailLinkSending.value) return
  if (!validEmail()) return
  mailLinkSending.value = true
  try {
    await api.loginWithMailLink({ email: email.value, redirect: 'dashboard' })
    if (disposed) return
    message.success('如果该邮箱已注册，登录链接已发送，请在 5 分钟内打开')
    mailLinkOpen.value = false
  } catch (error) {
    if (disposed) return
    message.error(error instanceof AccountApiError && error.status === 404 ? '本站未开启邮件链接登录' : error instanceof AccountApiError ? error.message : '发送失败，请稍后再试')
  } finally {
    if (!disposed) mailLinkSending.value = false
  }
}
// 返回 Promise 便于测试等待；Vue 忽略 onMounted 的返回值。
onMounted(() => Promise.all([loadConfig(), loginWithVerify()]))
onBeforeUnmount(() => {
  disposed = true
  clearInterval(countdown)
  clearTimeout(resetTimer)
  form.password = ''; form.confirm = ''; form.email_code = ''
})
</script>

<template>
  <NCard class="auth-card" content-style="padding: 0;">
    <form class="auth-content" novalidate @submit.prevent>
      <div v-if="logo" class="auth-logo"><img :src="logo" :alt="title"></div>
      <h1 v-else>{{ title }}</h1>
      <h5>{{ description || '\u00a0' }}</h5>
      <NAlert v-if="configError" type="error" class="config-error">
        {{ copy.configError }} <NButton size="tiny" :loading="loadingConfig" :disabled="loadingConfig" @click="loadConfig">{{ copy.retry }}</NButton>
      </NAlert>
      <div class="field-row">
        <NInputGroup>
          <NInput v-model:value="form.email" type="text" autofocus :placeholder="copy.email" :maxlength="40" :input-props="{ type: 'email', autocomplete: 'email', 'aria-label': copy.email }" />
          <NSelect v-if="suffixes.length" v-model:value="form.suffix" :options="suffixes" :consistent-menu-width="false" class="email-suffix" :aria-label="copy.email" />
        </NInputGroup>
      </div>
      <div v-if="needsCode" class="field-row">
        <NInputGroup>
          <NInput v-model:value="form.email_code" :placeholder="copy.emailCode" :input-props="{ autocomplete: 'one-time-code', inputmode: 'numeric', 'aria-label': copy.emailCode }" />
          <NButton type="primary" :loading="sending" :disabled="sending || remaining > 0 || loadingConfig || configError" @click="sendCode">{{ remaining || copy.sendCode }}</NButton>
        </NInputGroup>
      </div>
      <div class="field-row">
        <NInput v-model:value="form.password" type="password" show-password-on="click" :placeholder="copy.password" :maxlength="40" @keydown.enter="props.mode === 'login' && submit()" :input-props="{ autocomplete: props.mode === 'login' ? 'current-password' : 'new-password', 'aria-label': copy.password }" />
      </div>
      <div v-if="props.mode !== 'login'" class="field-row">
        <NInput v-model:value="form.confirm" type="password" show-password-on="click" :placeholder="copy.confirmPassword" :maxlength="40" @keydown.enter="isReset && submit()" :input-props="{ autocomplete: 'new-password', 'aria-label': copy.confirmPassword }" />
      </div>
      <div v-if="isRegister" class="field-row">
        <NInput v-model:value="form.invite_code" :placeholder="invitePlaceholder" :maxlength="20" :disabled="Boolean(invitation)" @keydown.enter="submit()" :input-props="{ 'aria-label': invitePlaceholder }" />
      </div>
      <div v-if="isRegister && termsUrl" class="field-row terms">
        <NCheckbox v-model:checked="agreed"><div><div>{{ terms.before }}<a :href="termsUrl" target="_blank" rel="noopener noreferrer">{{ terms.link }}</a>{{ terms.after }}</div></div></NCheckbox>
      </div>
      <NAlert v-if="needsCaptcha" type="warning" class="field-row">{{ copy.captchaBlocked }}</NAlert>
      <div class="field-row">
        <NButton class="auth-submit" type="primary" attr-type="button" :loading="pending || loadingConfig" :disabled="pending || loadingConfig || configError || (isRegister && Boolean(termsUrl) && !agreed)" @click="submit">
          <template #icon><NIcon><Login /></NIcon></template>{{ action }}
        </NButton>
      </div>
      <div v-if="verifying" class="field-row"><NAlert type="info">正在使用登录链接登录…</NAlert></div>
      <div v-if="props.mode === 'login'" class="field-row">
        <NButton text type="primary" @click="mailLinkOpen = !mailLinkOpen">使用邮件链接登录</NButton>
        <div v-if="mailLinkOpen" class="mail-link-row">
          <span class="mail-link-hint">输入上方邮箱后发送一次性登录链接（无需密码）。</span>
          <NButton size="small" :loading="mailLinkSending" :disabled="mailLinkSending" @click="sendMailLink">发送登录链接</NButton>
        </div>
      </div>
      <div v-if="props.mode === 'login' && config?.telegram_login_enable" class="field-row"><NAlert type="info">{{ copy.externalPending }}</NAlert></div>
    </form>
    <footer class="auth-footer">
      <div v-if="props.mode === 'login'" class="auth-links"><a href="#/register">{{ copy.register }}</a><NDivider vertical /><a href="#/forgetpassword">{{ copy.forgotPassword }}</a></div>
      <div v-else class="auth-links"><a href="#/login">{{ copy.backLogin }}</a></div>
      <NDropdown trigger="click" :options="languages" @select="value => emit('locale', String(value))">
        <NButton text class="language-button"><template #icon><NIcon><GlobeOutline /></NIcon></template>{{ languageLabel }}</NButton>
      </NDropdown>
    </footer>
  </NCard>
</template>
