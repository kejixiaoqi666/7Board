import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { runInNewContext } from 'node:vm'
import { parse, compileScript } from '@vue/compiler-sfc'
import ts from 'typescript'
import * as vue from 'vue'

const require = createRequire(import.meta.url)
const guest = { is_email_verify: 0, is_invite_force: 0, email_whitelist_suffix: 0, is_recaptcha: 0 }

// Execute the actual compiled setup with isolated browser/API/lifecycle boundaries, not a copy of its logic.
function setupAuth(api, mode = 'login', options = {}) {
  const source = readFileSync(new URL('../src/AuthPage.vue', import.meta.url), 'utf8')
  const script = compileScript(parse(source).descriptor, { id: 'account-state-test' }).content
    .replaceAll('import.meta.env.VITE_API_BASE_URL', 'undefined')
  const js = ts.transpileModule(script, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 } }).outputText
  const exports = {}, messages = [], timers = new Map()
  const location = { hash: options.hash ?? `#/${mode}`, origin: 'http://fixture.invalid' }
  let clock = 0, nextTimer = 0
  const schedule = (callback, delay) => { const id = ++nextTimer; timers.set(id, { callback, due: clock + delay }); return id }
  let mount, unmount
  const customRequire = name => {
    if (name === 'vue') return { ...vue, onMounted: fn => { mount = fn }, onBeforeUnmount: fn => { unmount = fn } }
    if (name === 'naive-ui') return { useMessage: () => Object.fromEntries(['error', 'success', 'warning'].map(level => [level, text => messages.push({ level, text })])) }
    if (name === '@vicons/ionicons5' || name === '@vicons/carbon') return {}
    if (name === './i18n') return { copyFor: () => new Proxy({}, { get: (_target, key) => key }), termsPartsFor: () => ({ before: '', link: '', after: '' }) }
    if (name === '@sevenboard/api') return { createAccountApi: () => api, AccountApiError: class extends Error {} }
    return require(name)
  }
  runInNewContext(js, { exports, require: customRequire, URL, URLSearchParams, window: { location, setTimeout: schedule }, sessionStorage: { setItem() {} }, setInterval, clearInterval, setTimeout: schedule, clearTimeout: id => timers.delete(id) })
  const state = exports.default.setup({ mode, locale: 'zh-CN', title: 'Xboard', description: 'Xboard', logo: '' }, { expose() {}, emit() {} })
  return { state, messages, location, timers, mount: () => mount(), unmount: () => unmount(),
    advance(ms) { clock += ms; for (const [id, timer] of timers) if (timer.due <= clock) { timers.delete(id); timer.callback() } } }

}

function deferred() {
  let resolve, reject
  const promise = new Promise((yes, no) => { resolve = yes; reject = no })
  return { promise, resolve, reject }
}

test('configuration retry is single-flight and success clears the failure', async () => {
  const retry = deferred()
  let calls = 0, posts = 0
  const { state, mount, unmount } = setupAuth({ getGuestConfig: () => ++calls === 1 ? Promise.reject(new Error('fixture')) : retry.promise,
    login: () => { posts++ }, sendEmailVerify: () => { posts++ } })
  await mount()
  assert.equal(state.configError.value, true)
  assert.equal(state.loadingConfig.value, false)
  const first = state.loadConfig()
  const duplicate = state.loadConfig()
  assert.equal(calls, 2)
  assert.equal(state.loadingConfig.value, true)
  assert.equal(state.configError.value, true)
  await state.submit()
  await state.sendCode()
  assert.equal(posts, 0)
  retry.resolve(guest)
  await Promise.all([first, duplicate])
  assert.equal(state.configError.value, false)
  assert.equal(state.loadingConfig.value, false)
  assert.equal(state.config.value.is_email_verify, 0)
  unmount()
})

test('failed retry remains blocked and permits a later successful retry', async () => {
  let calls = 0
  const { state, mount, unmount } = setupAuth({ getGuestConfig: () => ++calls <= 2 ? Promise.reject(new Error('fixture')) : Promise.resolve(guest) })
  await mount()
  await state.loadConfig()
  assert.equal(state.configError.value, true)
  assert.equal(state.loadingConfig.value, false)
  await state.loadConfig()
  assert.equal(calls, 3)
  assert.equal(state.configError.value, false)
  unmount()
})

test('configured terms require explicit consent before any registration request', async () => {
  let requests = 0
  const { state, mount, unmount } = setupAuth({ getGuestConfig: async () => ({ ...guest, tos_url: '/fixture-terms' }),
    register: async () => { requests++; return { auth_data: 'Bearer fixture-only' } } }, 'register')
  await mount()
  assert.equal(state.agreed.value, false)
  state.form.email = 'consent@example.test'
  state.form.password = 'fixture-password'
  state.form.confirm = 'fixture-password'
  await state.submit()
  assert.equal(requests, 0)
  state.agreed.value = true
  await state.submit()
  assert.equal(requests, 1)
  unmount()
})

test('no-terms configuration preserves the default registration availability', async () => {
  const { state, mount, unmount } = setupAuth({ getGuestConfig: async () => ({ ...guest, tos_url: null }) }, 'register')
  await mount()
  assert.equal(state.agreed.value, true)
  assert.equal(state.termsUrl.value, '')
  unmount()
})

test('registration forwards nonempty input and empty optional fields for server validation', async () => {
  let payload
  const { state, mount, unmount } = setupAuth({ getGuestConfig: async () => ({ ...guest, is_email_verify: 1, is_invite_force: 1 }),
    register: async input => { payload = input; return { auth_data: 'Bearer fixture-only' } } }, 'register')
  await mount()
  state.form.email = 'nonempty-but-not-formatted'
  state.form.password = 'x'
  state.form.confirm = 'x'
  await state.submit()
  assert.deepEqual(JSON.parse(JSON.stringify(payload)), { email: 'nonempty-but-not-formatted', password: 'x', invite_code: '', email_code: '' })
  unmount()
})

test('email suffix selection applies to registration, reset, and send but not login', async () => {
  for (const mode of ['login', 'register', 'forgetpassword']) {
    const { state, mount, unmount } = setupAuth({ getGuestConfig: async () => ({ ...guest, email_whitelist_suffix: ['example.test', 'alt.example.test'] }) }, mode)
    await mount()
    state.form.email = 'fixture'
    assert.equal(state.email.value, mode === 'login' ? 'fixture' : 'fixture@example.test')
    assert.equal(state.suffixes.value.length, mode === 'login' ? 0 : 2)
    if (mode !== 'login') { state.form.suffix = '@alt.example.test'; assert.equal(state.email.value, 'fixture@alt.example.test') }
    unmount()
  }
})

test('suffix-only addresses do not bypass the empty-email check', async () => {
  let calls = 0
  const page = setupAuth({ getGuestConfig: async () => ({ ...guest, email_whitelist_suffix: ['example.test'] }),
    register: () => { calls++ }, sendEmailVerify: () => { calls++ } }, 'register')
  await page.mount()
  Object.assign(page.state.form, { password: 'x', confirm: 'x' })
  await page.state.submit()
  await page.state.sendCode()
  assert.equal(calls, 0)
  assert.deepEqual(page.messages, [{ level: 'error', text: 'emailRequired' }, { level: 'error', text: 'emailRequired' }])
  page.unmount()
})

test('only code locks and prefills an invitation without truncating the query', async () => {
  for (const [query, expected] of [['invite_code=ignored', ''], ['code=' + 'A'.repeat(25), 'A'.repeat(25)], ['code=AB?CD', 'AB?CD'], ['code=AB%3FCD%26EF', 'AB?CD&EF']]) {
    const { state, unmount } = setupAuth({}, 'register', { hash: '#/register?' + query })
    assert.equal(state.invitation, expected)
    assert.equal(state.form.invite_code, expected)
    unmount()
  }
})

test('upstream validation order and message levels are preserved', async () => {
  for (const mode of ['login', 'register', 'forgetpassword']) {
    let calls = 0
    const { state, messages, mount, unmount } = setupAuth({ getGuestConfig: async () => guest, login: () => { calls++ }, register: () => { calls++ }, resetPassword: () => { calls++ } }, mode)
    await mount()
    await state.submit()
    assert.deepEqual(messages.pop(), { level: mode === 'login' ? 'warning' : 'error', text: mode === 'login' ? 'loginRequired' : 'emailRequired' })
    state.form.email = 'fixture@example.test'
    await state.submit()
    assert.deepEqual(messages.pop(), { level: 'warning', text: mode === 'login' ? 'loginRequired' : 'passwordRequired' })
    if (mode !== 'login') {
      state.form.password = 'x'
      await state.submit()
      assert.deepEqual(messages.pop(), { level: 'warning', text: 'passwordMismatch' })
    }
    assert.equal(calls, 0)
    unmount()
  }
})

test('reset forwards suffix and arbitrary code then navigates after exactly 500ms', async () => {
  let payload
  const page = setupAuth({ getGuestConfig: async () => ({ ...guest, email_whitelist_suffix: ['example.test'] }),
    resetPassword: async input => { payload = input; return true } }, 'forgetpassword')
  await page.mount()
  Object.assign(page.state.form, { email: 'reset', password: 'x', confirm: 'x', email_code: 'letters' })
  await page.state.submit()
  assert.deepEqual(JSON.parse(JSON.stringify(payload)), { email: 'reset@example.test', password: 'x', email_code: 'letters' })
  assert.equal(page.location.hash, '#/forgetpassword')
  assert.deepEqual(page.messages.pop(), { level: 'success', text: 'resetSuccess' })
  page.advance(499)
  assert.equal(page.location.hash, '#/forgetpassword')
  page.advance(1)
  assert.equal(page.location.hash, '#/login')
  page.unmount()
})

test('unmount cancels a pending successful-reset navigation', async () => {
  const page = setupAuth({ getGuestConfig: async () => guest, resetPassword: async () => true }, 'forgetpassword')
  await page.mount()
  Object.assign(page.state.form, { email: 'reset@example.test', password: 'x', confirm: 'x' })
  await page.state.submit()
  page.unmount()
  assert.equal(page.timers.size, 0)
  page.advance(1000)
  assert.equal(page.location.hash, '#/forgetpassword')
})

test('send validates only nonempty email and preserves the successful countdown', async () => {
  let sent
  const page = setupAuth({ getGuestConfig: async () => guest, sendEmailVerify: async input => { sent = input.email; return true } }, 'forgetpassword')
  await page.mount()
  await page.state.sendCode()
  assert.deepEqual(page.messages.pop(), { level: 'error', text: 'emailRequired' })
  page.state.form.email = 'nonempty-input'
  await page.state.sendCode()
  assert.equal(sent, 'nonempty-input')
  assert.equal(page.state.remaining.value, 60)
  page.unmount()
})

test('unmounted page ignores a late configuration and clears sensitive fields', async () => {
  const request = deferred()
  const { state, mount, unmount } = setupAuth({ getGuestConfig: () => request.promise })
  const pending = mount()
  state.form.password = 'fixture-only'
  state.form.confirm = 'fixture-only'
  state.form.email_code = '123456'
  unmount()
  request.resolve(guest)
  await pending
  assert.equal(state.config.value, null)
  assert.equal(state.form.password, '')
  assert.equal(state.form.confirm, '')
  assert.equal(state.form.email_code, '')
  await state.loadConfig()
  assert.equal(state.config.value, null)
})
