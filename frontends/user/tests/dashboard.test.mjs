import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { runInNewContext } from 'node:vm'
import { parse, compileScript } from '@vue/compiler-sfc'
import ts from 'typescript'
import * as vue from 'vue'

class ApiError extends Error { constructor(status, code) { super('fixture error'); this.status = status; this.code = code } }
const sub = { plan_id: 1, plan: { name: 'Fixture' }, u: 1024 ** 3, d: 4 * 1024 ** 3, transfer_enable: 100 * 1024 ** 3, expired_at: null, subscribe_url: '/api/v1/client/subscribe?token=fixture' }
function deferred() { let resolve; const promise = new Promise(r => { resolve = r }); return { promise, resolve } }
// 本地纯函数模块（clients/markdown）按真实源码转译执行，不做替身。
function localModule(name) {
  const source = readFileSync(new URL(`../src/${name.slice(2)}.ts`, import.meta.url), 'utf8')
  const js = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 } }).outputText
  const exports = {}
  runInNewContext(js, { exports, URL, TextEncoder, btoa, encodeURIComponent, JSON })
  return exports
}
function setup(overrides = {}) {
  const source = readFileSync(new URL('../src/DashboardPage.vue', import.meta.url), 'utf8')
  const script = compileScript(parse(source).descriptor, { id: 'dashboard-test' }).content.replaceAll('import.meta.env.VITE_API_BASE_URL', 'undefined')
  const js = ts.transpileModule(script, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 } }).outputText
  const exports = {}, events = [], messages = []
  let session = 'Bearer fixture-session', unmount
  const api = { getDashboardSubscription: async () => sub, getUserInfo: async () => ({ email: 'fixture@example.test' }), getNotices: async () => ({ data: [], total: 0 }), logout: async () => true, getDashboardStat: async () => [0, 0, 0], getServers: async () => [], ...overrides }
  runInNewContext(js, { exports, URL, Date, navigator: { userAgent: 'fixture', clipboard: { writeText: async () => {} } },
    window: { innerWidth: 1280, location: { hash: '#/dashboard', origin: 'http://fixture.invalid' }, confirm: () => true, addEventListener() {}, removeEventListener() {}, clearInterval() {} },
    sessionStorage: { getItem: () => session },
    require: name => {
      if (name === 'vue') return { ...vue, onMounted() {}, onBeforeUnmount: fn => { unmount = fn } }
      if (name === 'naive-ui') return { useMessage: () => Object.fromEntries(['error', 'success', 'warning'].map(key => [key, value => messages.push({ key, value })])) }
      if (name === '@sevenboard/api') return { createAccountApi: () => api, AccountApiError: ApiError }
      if (name.startsWith('@vicons/') || name.endsWith('.css')) return {}
      if (name === './clients' || name === './markdown') return localModule(name)
      throw new Error(`Unexpected module ${name}`)
    },
  })
  const state = exports.default.setup({ route: 'dashboard', locale: 'zh-CN', title: 'Xboard', dark: false }, { expose() {}, emit: (...args) => events.push(args) })
  return { state, events, messages, unmount: () => unmount(), session: value => { session = value } }
}

test('dashboard loads authoritative subscription and preserves empty-plan state', async () => {
  const page = setup()
  await page.state.load()
  assert.equal(page.state.subscription.value.plan.name, 'Fixture')
  assert.equal(page.state.percent.value, 5)
  assert.equal(page.state.expiryText.value, '该订阅长期有效')
  assert.equal(page.state.failed.value, false)
  const empty = setup({ getDashboardSubscription: async () => ({ ...sub, plan_id: null, plan: null }) })
  await empty.state.load()
  assert.equal(empty.state.subscription.value.plan_id, null)
  page.unmount(); empty.unmount()
})

test('subscription failure remains an error and permits single-flight retry', async () => {
  let calls = 0
  const pending = deferred()
  const page = setup({ getDashboardSubscription: () => ++calls === 1 ? Promise.reject(new ApiError(503)) : pending.promise })
  await page.state.load()
  assert.equal(page.state.failed.value, true)
  assert.equal(page.state.subscription.value, null)
  const retry = page.state.load()
  await page.state.load()
  assert.equal(calls, 2)
  pending.resolve(sub); await retry
  assert.equal(page.state.failed.value, false)
  assert.equal(page.state.subscription.value.plan_id, 1)
  page.unmount()
})

test('late results after unmount or session replacement cannot populate account state', async () => {
  for (const reason of ['unmount', 'session']) {
    const pending = deferred()
    const page = setup({ getDashboardSubscription: () => pending.promise })
    const request = page.state.load()
    if (reason === 'unmount') page.unmount(); else page.session('Bearer another-session')
    pending.resolve(sub); await request
    assert.equal(page.state.subscription.value, null)
  }
})

test('failed logout during initial load exposes retry instead of an empty subscription', async () => {
  const pending = deferred()
  const page = setup({ getDashboardSubscription: () => pending.promise, logout: async () => { throw new ApiError(503) } })
  const loading = page.state.load()
  await page.state.logout()
  pending.resolve(sub); await loading
  assert.equal(page.state.loading.value, false)
  assert.equal(page.state.failed.value, true)
  assert.equal(page.state.subscription.value, null)
  page.unmount()
})

test('session replacement clears account and dialogs then loads the new session', async () => {
  const page = setup()
  await page.state.load()
  page.state.actionsOpen.value = true
  page.state.noticeOpen.value = { title: 'old account' }
  page.session('Bearer replacement')
  page.state.syncSession()
  assert.equal(page.state.subscription.value, null)
  assert.equal(page.state.actionsOpen.value, false)
  assert.equal(page.state.noticeOpen.value, null)
  await page.state.load()
  assert.equal(page.state.loading.value, false)
  page.session(null); page.state.syncSession()
  assert.equal(page.state.subscription.value, null)
  assert.equal(page.events.at(-1)[0], 'expired')
  page.unmount()
})

test('session replacement during logout automatically resumes the new account read', async () => {
  const ending = deferred()
  let reads = 0
  const page = setup({ logout: () => ending.promise, getDashboardSubscription: async () => { reads++; return sub } })
  await page.state.load()
  const logout = page.state.logout()
  page.session('Bearer replacement-during-logout')
  page.state.onSessionChange()
  assert.equal(page.state.subscription.value, null)
  assert.equal(reads, 1)
  ending.resolve(true); await logout
  await new Promise(resolve => setImmediate(resolve))
  assert.equal(reads, 2)
  assert.equal(page.state.subscription.value.plan_id, 1)
  assert.equal(page.state.loading.value, false)
  assert.equal(page.events.length, 0)
  page.unmount()
})

test('authentication failures expire only for their known endpoint semantics', async () => {
  const expired = setup({ getUserInfo: async () => { throw new ApiError(403) } })
  await expired.state.load()
  assert.equal(expired.events[0][0], 'expired')
  const forbiddenNotice = setup({ getNotices: async () => { throw new ApiError(403) } })
  await forbiddenNotice.state.load()
  assert.equal(forbiddenNotice.events.length, 0)
  assert.equal(forbiddenNotice.state.secondaryFailed.value, true)
  assert.equal(forbiddenNotice.state.subscription.value.plan_id, 1)
  expired.unmount(); forbiddenNotice.unmount()
})

test('logout requires server success or an already expired session, not arbitrary failure', async () => {
  const success = setup(); await success.state.logout()
  assert.equal(success.events[0][0], 'expired')
  const failed = setup({ logout: async () => { throw new ApiError(503) } }); await failed.state.logout()
  assert.equal(failed.events.length, 0)
  assert.equal(failed.messages[0].key, 'error')
  const expired = setup({ logout: async () => { throw new ApiError(401) } }); await expired.state.logout()
  assert.equal(expired.events[0][0], 'expired')
  success.unmount(); failed.unmount(); expired.unmount()
})
