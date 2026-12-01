import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { runInNewContext } from 'node:vm'
import { parse, compileScript } from '@vue/compiler-sfc'
import ts from 'typescript'
import * as vue from 'vue'

// 执行真实编译后的页面 setup；shared.api 被替换成本地 fixture，不发网络请求。
class ApiError extends Error { constructor(status, code, message = 'fixture error') { super(message); this.status = status; this.code = code } }
const transpile = (source, vue = false) => ts.transpileModule(vue ? compileScript(parse(source).descriptor, { id: 'page-test' }).content : source,
  { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 } }).outputText
const read = name => readFileSync(new URL(`../src/${name}`, import.meta.url), 'utf8')
const flush = async () => { for (let i = 0; i < 4; i++) await new Promise(resolve => setTimeout(resolve, 0)) }

function pure(name, globals = {}) {
  const exports = {}
  runInNewContext(transpile(read(name)), { exports, URL, TextEncoder, btoa, ...globals })
  return exports
}

function mountPage(file, api, { props = {}, confirm = () => true, hash = '' } = {}) {
  const messages = [], events = [], copied = [], location = { hash, origin: 'http://fixture.invalid', pathname: '/' }
  const window = { location, confirm, setInterval: () => 1, clearInterval() {} }
  const markdown = pure('markdown.ts', { window })
  const shared = {
    api, yuan: m => `¥${(m / 100).toFixed(2)}`, dateTime: () => '—', date: () => '—', traffic: b => `${b} B`,
    authExpired: e => e instanceof ApiError && (e.status === 401 || e.status === 403),
    errorText: (e, fallback) => (e instanceof ApiError && e.code === 'HTTP_ERROR' ? e.message : fallback),
    newIdempotencyKey: (() => { let n = 0; return () => `key-${++n}` })(),
    copyText: async text => { copied.push(text); return true },
  }
  let mounted, unmount
  const exports = {}
  runInNewContext(transpile(read(file), true), { exports, URL, window, sessionStorage: { getItem: () => 'Bearer fixture' },
    require: name => {
      if (name === 'vue') return { ...vue, onMounted: fn => { mounted = fn }, onBeforeUnmount: fn => { unmount = fn } }
      if (name === 'naive-ui') return { useMessage: () => Object.fromEntries(['error', 'success', 'warning', 'info'].map(level => [level, text => messages.push({ level, text })])) }
      if (name === './shared') return shared
      if (name === './markdown') return markdown
      if (name.endsWith('.css') || name === '@sevenboard/api') return {}
      throw new Error(`Unexpected module ${name}`)
    } })
  const state = exports.default.setup(props, { expose() {}, emit: (...args) => events.push(args) })
  return { state, messages, events, copied, location, mount: async () => { mounted(); await flush() }, unmount: () => unmount() }
}

const overview = { codes: [{ code: 'INV1', status: 0, pv: 0, created_at: 1 }], stat: [1, 0, 0, 10, 1234] }
const comm = { withdraw_methods: ['USDT'], withdraw_close: 0, currency: 'CNY', currency_symbol: '¥', commission_distribution_enable: 0 }

test('invite: transfer converts yuan to minor with a stable idempotency key, rejects overdraw', async () => {
  const sent = []
  const page = mountPage('InvitePage.vue', { getInvite: async () => overview, getUserCommConfig: async () => comm,
    getInviteDetails: async () => ({ data: [], total: 0 }), transferCommission: async (minor, key) => { sent.push([minor, key]) } })
  await page.mount()
  page.state.transferAmount.value = 99
  await page.state.transfer()
  assert.equal(sent.length, 0)
  assert.deepEqual(page.messages.pop(), { level: 'error', text: '推广佣金余额不足' })
  page.state.transferAmount.value = 12.34
  await page.state.transfer()
  assert.deepEqual(sent, [[1234, 'key-1']])
  assert.equal(page.messages.pop().text, '划转成功')
  page.unmount()
})

test('invite: withdraw validates method/account, submits upstream fields and routes to tickets', async () => {
  let sent
  const page = mountPage('InvitePage.vue', { getInvite: async () => overview, getUserCommConfig: async () => comm,
    getInviteDetails: async () => ({ data: [], total: 0 }), withdrawCommission: async params => { sent = params } })
  await page.mount()
  await page.state.submitWithdraw()
  assert.equal(sent, undefined)
  page.state.withdraw.value = { method: 'USDT', account: 'T-addr' }
  await page.state.submitWithdraw()
  assert.deepEqual(JSON.parse(JSON.stringify(sent)), { withdraw_method: 'USDT', withdraw_account: 'T-addr' })
  assert.equal(page.location.hash, '#/ticket')
  page.unmount()
})

test('profile: password rules, remind rollback on failure, reset security needs confirmation', async () => {
  const calls = []
  let confirmed = false
  const user = { email: 'a@example.test', remind_expire: 1, remind_traffic: 0, telegram_id: null, balance: 0, commission_balance: 0 }
  const page = mountPage('ProfilePage.vue', { getUserInfo: async () => user, getUserCommConfig: async () => comm, getActiveSessions: async () => [],
    changePassword: async params => { calls.push(['pw', params]) },
    updateRemind: async () => { throw new ApiError(500, 'HTTP_ERROR', '更新失败') },
    resetSecurity: async () => { calls.push(['reset']); return 'https://sub.fixture.invalid/s/x' } }, { confirm: () => confirmed })
  await page.mount()
  assert.deepEqual({ ...page.state.remind.value }, { expire: true, traffic: false })
  Object.assign(page.state.password.value, { old: 'old-pass-1', next: 'short', confirm: 'short' })
  await page.state.changePassword()
  Object.assign(page.state.password.value, { old: 'old-pass-1', next: 'new-pass-12', confirm: 'new-pass-13' })
  await page.state.changePassword()
  assert.equal(calls.length, 0)
  Object.assign(page.state.password.value, { confirm: 'new-pass-12' })
  await page.state.changePassword()
  assert.deepEqual(JSON.parse(JSON.stringify(calls.pop())), ['pw', { old_password: 'old-pass-1', new_password: 'new-pass-12' }])
  assert.equal(page.state.password.value.next, '', '成功后清空密码字段')
  await page.state.toggleRemind('traffic', true)
  assert.equal(page.state.remind.value.traffic, false, '失败回滚开关')
  await page.state.resetSecurity()
  assert.equal(calls.length, 0, '未确认不重置')
  confirmed = true
  await page.state.resetSecurity()
  assert.deepEqual(calls.pop(), ['reset'])
  page.unmount()
})

test('profile: removing the current session expires the shell; other sessions are dropped locally', async () => {
  const removed = []
  const sessions = [{ id: 's1', current: true, ip: '', user_agent: '', login_at: 1, last_used_at: 1 }, { id: 's2', current: false, ip: '', user_agent: '', login_at: 1, last_used_at: 1 }]
  const page = mountPage('ProfilePage.vue', { getUserInfo: async () => ({ remind_expire: 0, remind_traffic: 0 }), getUserCommConfig: async () => comm,
    getActiveSessions: async () => sessions, removeActiveSession: async id => { removed.push(id) } })
  await page.mount()
  await page.state.removeSession(sessions[1])
  assert.deepEqual(page.state.sessions.value.map(s => s.id), ['s1'])
  await page.state.removeSession(sessions[0])
  assert.deepEqual(removed, ['s2', 's1'])
  assert.deepEqual(page.events.pop(), ['expired'])
  page.unmount()
})

test('ticket: create validates, reply posts to the routed id, close requires confirmation', async () => {
  const calls = []
  let confirmed = false
  const page = mountPage('TicketPage.vue', { getTickets: async () => [], getTicket: async id => ({ id, subject: 's', level: 1, status: 0, reply_status: 0, message: [] }),
    createTicket: async params => { calls.push(['create', params]) }, replyTicket: async (id, text) => { calls.push(['reply', id, text]) },
    closeTicket: async id => { calls.push(['close', id]) } }, { props: { route: 'ticket/7' }, confirm: () => confirmed })
  await page.mount()
  assert.equal(page.state.ticket.value.id, 7)
  await page.state.send()
  assert.equal(calls.length, 0)
  page.state.reply.value = '你好'
  await page.state.send()
  assert.deepEqual(calls.pop(), ['reply', 7, '你好'])
  await page.state.close(7)
  assert.equal(calls.length, 0)
  confirmed = true
  await page.state.close(7)
  assert.deepEqual(calls.pop(), ['close', 7])
  page.state.form.value = { subject: '', level: 2, message: 'x' }
  await page.state.create()
  assert.equal(calls.length, 0)
  page.state.form.value = { subject: '主题', level: 2, message: '内容' }
  await page.state.create()
  assert.deepEqual(JSON.parse(JSON.stringify(calls.pop())), ['create', { subject: '主题', level: 2, message: '内容' }])
  page.unmount()
})

test('knowledge: search forwards trimmed keyword and category filter narrows groups', async () => {
  const queries = []
  const page = mountPage('KnowledgePage.vue', { getKnowledge: async params => { queries.push(params); return { 入门: [{ id: 1, title: 'a', updated_at: 1 }], 进阶: [{ id: 2, title: 'b', updated_at: 1 }] } } },
    { props: { route: 'knowledge' } })
  await page.mount()
  page.state.keyword.value = '  clash  '
  await page.state.loadList()
  assert.deepEqual(JSON.parse(JSON.stringify(queries)), [{}, { keyword: 'clash' }])
  page.state.category.value = '进阶'
  assert.equal(page.state.visible.value.map(([name]) => name).join(), '进阶')
  page.unmount()
})

test('gift card: blank code is rejected, redeem only after a redeemable check and confirmation, then history reloads', async () => {
  const calls = []
  let redeemable = false
  const page = mountPage('GiftCardPage.vue', { getGiftCardHistory: async () => { calls.push('history'); return { data: [], total: 0 } },
    checkGiftCard: async code => { calls.push(['check', code]); return { template_name: '月卡', can_redeem: redeemable, reason: redeemable ? null : '已使用' } },
    redeemGiftCard: async code => { calls.push(['redeem', code]); return { message: '兑换成功', rewards: { balance: 500 } } } })
  await page.mount()
  assert.deepEqual(calls.splice(0), ['history'])
  await page.state.check()
  assert.equal(calls.length, 0)
  page.state.code.value = ' GC-1 '
  await page.state.check()
  await page.state.redeem()
  assert.deepEqual(calls.splice(0), [['check', 'GC-1']], '不可兑换时不发兑换请求')
  redeemable = true
  await page.state.check()
  await page.state.redeem()
  assert.deepEqual(calls.splice(0), [['check', 'GC-1'], ['redeem', 'GC-1'], 'history'])
  assert.equal(page.messages.pop().text, '兑换成功 余额 ¥5.00')
  assert.equal(page.state.code.value, '')
  page.unmount()
})

test('clients: types parameter semantics and per-platform client import links', () => {
  const { withTypes, buildClientLinks, detectPlatform } = pure('clients.ts')
  const base = 'https://sub.fixture.invalid/api/v1/client/subscribe?token=t'
  assert.equal(withTypes(base, ['auto']), base)
  assert.equal(new URL(withTypes(base, ['all', 'vless'])).searchParams.get('types'), 'all')
  assert.equal(new URL(withTypes(base, ['vless', 'hysteria2'])).searchParams.get('types'), 'vless,hysteria2')
  assert.equal(withTypes('javascript:alert(1)', ['vless']), '')
  assert.equal(detectPlatform('Mozilla/5.0 (iPhone; CPU iPhone OS 17_0)'), 'ios')
  const ios = buildClientLinks(base, 'Xboard', 'ios').map(item => item.name)
  assert.ok(ios.includes('Shadowrocket') && !ios.includes('Clash'))
  const rocket = buildClientLinks(base, 'Xboard', 'ios').find(item => item.name === 'Shadowrocket').url
  assert.ok(rocket.startsWith('shadowrocket://add/sub://') && !rocket.includes('=?remark'), 'base64url 去掉填充')
  assert.equal(buildClientLinks('', 'X', 'ios').length, 0)
})

test('markdown: escapes raw HTML and drops unsafe link/image schemes', () => {
  const { renderMarkdown } = pure('markdown.ts', { window: { location: { origin: 'http://fixture.invalid' } } })
  const html = renderMarkdown('# T\n<script>alert(1)</script>\n[x](javascript:alert(1)) [ok](https://a.invalid/) ![i](data:image/png;base64,AA)')
  assert.ok(!html.includes('<script>'))
  assert.ok(html.includes('&lt;script&gt;'))
  assert.ok(!html.includes('javascript:'))
  assert.ok(!html.includes('data:image'))
  assert.ok(html.includes('<a href="https://a.invalid/"'))
})

test('shell wires every user page into router, nav and titles', () => {
  const app = read('App.vue'), dashboard = read('DashboardPage.vue')
  for (const key of ['node', 'traffic', 'notice', 'knowledge', 'ticket', 'invite', 'giftcard', 'profile']) {
    assert.ok(app.includes(`section === '${key}'`), `App 路由缺少 ${key}`)
    assert.ok(dashboard.includes(`key: '${key}'`), `菜单缺少 ${key}`)
  }
  assert.ok(!dashboard.includes('function pending()'), '不再保留占位按钮')
})
