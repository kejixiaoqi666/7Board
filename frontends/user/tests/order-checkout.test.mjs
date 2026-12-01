import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { runInNewContext } from 'node:vm'
import { parse, compileScript } from '@vue/compiler-sfc'
import ts from 'typescript'
import * as vue from 'vue'

// 执行真实编译后的 OrderPage setup；API、计时器、location 均为本地替身，不发任何网络请求。
class ApiError extends Error { constructor(status, code, message = 'fixture error') { super(message); this.status = status; this.code = code } }
const pendingOrder = { id: 9, trade_no: 'T9', status: 0, period: 'month_price', total_amount: 1000, discount_amount: 0, created_at: 1, paid_at: null, plan: { name: 'Fixture' } }

function transpile(file) {
  const source = readFileSync(new URL(`../src/${file}`, import.meta.url), 'utf8')
  const script = file.endsWith('.vue') ? compileScript(parse(source).descriptor, { id: 'order-test' }).content.replaceAll('import.meta.env.VITE_API_BASE_URL', 'undefined') : source
  return ts.transpileModule(script, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 } }).outputText
}

function setup(api, route = 'order/T9') {
  const messages = [], events = [], assigned = []
  const location = { hash: `#/${route}`, origin: 'http://fixture.invalid', assign: url => assigned.push(url) }
  const window = { location, confirm: () => true, setInterval: () => 1, clearInterval() {} }
  const markdownExports = {}
  runInNewContext(transpile('markdown.ts'), { exports: markdownExports, URL, window })
  let mounted, unmount
  const exports = {}
  runInNewContext(transpile('OrderPage.vue'), { exports, URL, window, sessionStorage: { getItem: () => 'Bearer fixture' },
    require: name => {
      if (name === 'vue') return { ...vue, onMounted: fn => { mounted = fn }, onBeforeUnmount: fn => { unmount = fn } }
      if (name === 'naive-ui') return { useMessage: () => Object.fromEntries(['error', 'success', 'warning', 'info'].map(level => [level, text => messages.push({ level, text })])) }
      if (name === '@sevenboard/api') return { createAccountApi: () => api, AccountApiError: ApiError }
      if (name === './markdown') return markdownExports
      if (name.endsWith('.css')) return {}
      throw new Error(`Unexpected module ${name}`)
    } })
  const state = exports.default.setup({ route, locale: 'zh-CN', title: 'Xboard', dark: false }, { expose() {}, emit: (...args) => events.push(args) })
  return { state, messages, events, assigned, mount: () => mounted(), unmount: () => unmount() }
}
const flush = () => new Promise(resolve => setTimeout(resolve, 0))
const methods = [{ id: 3, name: 'EPay', payment: 'EPay', icon: null, handling_fee_fixed: 50, handling_fee_percent: 2 }]

test('pending order loads methods, computes upstream handling fee and sends chosen method', async () => {
  let sent
  const page = setup({ getOrderDetail: async () => ({ ...pendingOrder }), getPaymentMethods: async () => methods, checkOrder: async () => 0,
    checkout: async params => { sent = params; return { type: 1, data: 'https://pay.fixture.invalid/c?x=1' } } })
  page.mount(); await flush(); await flush()
  assert.equal(page.state.methodId.value, 3)
  assert.equal(page.state.handlingFee.value, 1000 * 2 / 100 + 50)
  await page.state.pay()
  assert.deepEqual(JSON.parse(JSON.stringify(sent)), { trade_no: 'T9', method: 3 })
  assert.deepEqual(page.assigned, ['https://pay.fixture.invalid/c?x=1'])
  page.unmount()
})

test('redirect checkout refuses non-http targets and qr checkout opens the QR dialog', async () => {
  let result = { type: 1, data: 'javascript:alert(1)' }
  const page = setup({ getOrderDetail: async () => ({ ...pendingOrder }), getPaymentMethods: async () => methods, checkOrder: async () => 0, checkout: async () => result })
  page.mount(); await flush(); await flush()
  await page.state.pay()
  assert.deepEqual(page.assigned, [])
  assert.equal(page.messages.pop().level, 'error')
  result = { type: 0, data: 'weixin://wxpay/bizpayurl?pr=fixture' }
  await page.state.pay()
  assert.equal(page.state.qrData.value, 'weixin://wxpay/bizpayurl?pr=fixture')
  assert.deepEqual(page.assigned, [])
  page.unmount()
})

test('balance-paid checkout (data true) reloads the order and server failures surface verbatim', async () => {
  let detail = { ...pendingOrder, total_amount: 0 }, loads = 0, sent
  const page = setup({ getOrderDetail: async () => { loads++; return { ...detail } }, getPaymentMethods: async () => [], checkOrder: async () => 0,
    checkout: async params => { sent = params; detail = { ...detail, status: 3 }; return { type: -1, data: true } } })
  page.mount(); await flush(); await flush()
  await page.state.pay()
  assert.deepEqual(JSON.parse(JSON.stringify(sent)), { trade_no: 'T9' }, '0 元订单不携带支付方式')
  assert.ok(loads >= 2)
  assert.equal(page.state.order.value.status, 3)
  page.unmount()
  const failing = setup({ getOrderDetail: async () => ({ ...pendingOrder }), getPaymentMethods: async () => methods, checkOrder: async () => 0,
    checkout: async () => { throw new ApiError(400, 'HTTP_ERROR', '订单已过期') } })
  failing.mount(); await flush(); await flush()
  await failing.state.pay()
  assert.deepEqual(failing.messages.pop(), { level: 'error', text: '订单已过期' })
  failing.unmount()
})
