import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createXboardAdminApi, XboardApiError, type XboardFetchLike } from '../src/xboard.ts'
import { createXboardPaymentApi } from '../src/xboard-payment.ts'

function ok(data: unknown) {
  return new Response(JSON.stringify({ status: 'success', message: '', data, error: null }), { status: 200, headers: { 'content-type': 'application/json' } })
}
function setup(responses: Response[]) {
  const calls: Array<{ url: string; init: RequestInit }> = []
  let index = 0
  const fetchImpl: XboardFetchLike = async (input, init) => { calls.push({ url: String(input), init: init ?? {} }); return responses[Math.min(index++, responses.length - 1)].clone() }
  const api = createXboardPaymentApi(createXboardAdminApi({ adminPath: 'adm', getToken: () => 'fixture', fetchImpl }))
  return { api, calls }
}

test('payment list drops secret references and keeps secret_configured', async () => {
  const { api, calls } = setup([ok([{ id: 2, name: 'E', payment: 'EPay', enable: true, sort: 1, handling_fee_fixed: 0, handling_fee_percent: 1.5, config: { pid: '1', secret_ref: 'env:SEVENBOARD_PAY_X', secret_configured: true }, icon: null }])])
  const [row] = await api.fetchPayments()
  assert.equal(calls[0].url, '/api/v2/adm/payment/fetch')
  assert.deepEqual(row.config, { pid: '1' })
  assert.equal(row.secret_configured, true)
  assert.ok(!JSON.stringify(row).includes('SEVENBOARD_PAY_X'))
})

test('payment form is parsed from the upstream keyed object', async () => {
  const { api, calls } = setup([ok({ url: { type: 'string', label: '网关', description: 'd', value: 'https://p', options: [] }, secret_ref: { type: 'password', label: '密钥', value: '', configured: true }, weird: { type: 'exec' } })])
  const form = await api.paymentForm('EPay', 3)
  assert.equal(calls[0].url, '/api/v2/adm/payment/getPaymentForm?payment=EPay&id=3')
  assert.deepEqual(form.map((f) => [f.key, f.type, f.value]), [['url', 'string', 'https://p'], ['secret_ref', 'password', ''], ['weird', 'string', '']])
  assert.equal(form[1].configured, true)
})

test('payment save trims, drops empty config values and validates locally', async () => {
  const { api, calls } = setup([ok(true)])
  await api.savePayment({ id: 4, name: ' 易支付 ', payment: 'EPay', handling_fee_percent: '1.25', config: { url: ' https://p.example.invalid ', secret_ref: '' } })
  assert.equal(calls[0].url, '/api/v2/adm/payment/save')
  assert.deepEqual(JSON.parse(String(calls[0].init.body)), { name: '易支付', payment: 'EPay', config: { url: 'https://p.example.invalid' }, handling_fee_fixed: 0, handling_fee_percent: '1.25', id: 4 })
  await assert.rejects(api.savePayment({ name: '', payment: 'EPay', config: {} }), (e: unknown) => e instanceof XboardApiError && e.code === 'payment_name_invalid')
  await assert.rejects(api.savePayment({ name: 'x', payment: 'EPay', handling_fee_percent: '101', config: {} }), (e: unknown) => e instanceof XboardApiError && e.code === 'payment_fee_invalid')
  await assert.rejects(api.sortPayments([1, 1]), (e: unknown) => e instanceof XboardApiError && e.code === 'payment_sort_invalid')
  await assert.rejects(api.paymentForm('../x'), (e: unknown) => e instanceof XboardApiError && e.code === 'payment_driver_invalid')
  assert.equal(calls.length, 1)
})

test('payment methods filter unsafe names and reject non-lists', async () => {
  const { api } = setup([ok(['Manual', 'EPay', '<x>', 3]), ok({})])
  assert.deepEqual(await api.paymentMethods(), ['Manual', 'EPay'])
  await assert.rejects(api.paymentMethods(), (e: unknown) => e instanceof XboardApiError && e.kind === 'invalid_response')
})
