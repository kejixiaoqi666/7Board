import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createXboardAdminApi, XboardApiError, type XboardFetchLike } from '../src/xboard.ts'
import { closeTicket, fetchTickets, replyTicket, ticketDetail } from '../src/xboard-ops.ts'

export function response(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })
}
export function harness(responses: Response[]) {
  const calls: Array<{ url: string; method: string; body: unknown }> = []
  let index = 0
  const fetchImpl: XboardFetchLike = async (input, init) => {
    calls.push({ url: String(input), method: String(init?.method), body: init?.body ? JSON.parse(String(init.body)) : null })
    return responses[Math.min(index++, responses.length - 1)].clone()
  }
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'adm', getToken: () => 'fixture', fetchImpl })
  return { api, calls }
}
const ok = (data: unknown) => response({ status: 'success', message: '', data, error: null })

test('tickets: list builds XBoard filter body and parses rows', async () => {
  const { api, calls } = harness([response({ data: [{ id: 3, subject: 'S', level: 2, status: 0, reply_status: 1, user_id: 9, user: { id: 9, email: 'a@b.c' }, created_at: 1, updated_at: 2 }], total: 1 })])
  const page = await fetchTickets(api, { current: 2, pageSize: 999, status: 0, email: ' a@b ', level: 2 })
  assert.equal(calls[0].url, '/api/v2/adm/ticket/fetch')
  assert.deepEqual(calls[0].body, { current: 2, pageSize: 200, status: [0], filter: [{ id: 'email', value: 'a@b' }, { id: 'level', value: [2] }] })
  assert.equal(page.total, 1)
  assert.equal(page.data[0].user.email, 'a@b.c')
  assert.equal(page.data[0].reply_status, 1)
})

test('tickets: detail, reply, close and validation', async () => {
  const { api, calls } = harness([ok({ id: 3, subject: 'S', status: 0, messages: [{ id: 1, message: 'hi', is_from_user: true, is_from_admin: false, created_at: 5 }] }), ok(true), ok(true)])
  const detail = await ticketDetail(api, 3)
  assert.equal(detail.messages[0].message, 'hi')
  assert.equal(detail.messages[0].is_from_user, true)
  await replyTicket(api, 3, '  thanks ')
  assert.deepEqual(calls[1].body, { id: 3, message: 'thanks' })
  await closeTicket(api, 3)
  assert.equal(calls[2].url, '/api/v2/adm/ticket/close')
  await assert.rejects(replyTicket(api, 3, '   '), (e: unknown) => e instanceof XboardApiError && e.code === 'ticket_message_invalid')
  await assert.rejects(closeTicket(api, -1), (e: unknown) => e instanceof XboardApiError && e.code === 'ticket_id_invalid')
  assert.equal(calls.length, 3)
})

test('tickets: malformed page is rejected', async () => {
  const { api } = harness([response({ rows: [] })])
  await assert.rejects(fetchTickets(api), (e: unknown) => e instanceof XboardApiError && e.kind === 'invalid_response')
})

import { couponBody, dropCoupon, fetchCoupons, generateCouponBatch, saveCoupon, setCouponShow, toggleCoupon } from '../src/xboard-ops.ts'

test('coupons: fetch parses XBoard pagination', async () => {
  const { api, calls } = harness([response({ data: [{ id: 1, name: 'A', code: 'C1', type: 2, value: 10, show: true, limit_use: 3, limit_plan_ids: ['2'], limit_period: ['month_price'], started_at: 1, ended_at: 2 }], pagination: { total: 7 } })])
  const page = await fetchCoupons(api, { name: ' A ' })
  assert.deepEqual(calls[0].body, { current: 1, pageSize: 20, filter: [{ id: 'name', value: 'A' }] })
  assert.equal(page.total, 7)
  assert.deepEqual(page.data[0].limit_plan_ids, [2])
  assert.equal(page.data[0].type, 2)
})

test('coupons: body validation and write endpoints', async () => {
  assert.throws(() => couponBody({ name: 'x', type: 2, value: 101, started_at: 1, ended_at: 2 }), /coupon_value_invalid/)
  assert.throws(() => couponBody({ name: 'x', type: 1, value: 1, started_at: 5, ended_at: 2 }), /coupon_time_invalid/)
  assert.throws(() => couponBody({ name: 'x', type: 1, value: 1, started_at: 1, ended_at: 2, limit_period: ['weekly'] }), /coupon_period_invalid/)
  assert.deepEqual(couponBody({ name: 'x', code: 'K', type: 1, value: 1, started_at: 1, ended_at: 2, generate_count: 3 }), { name: 'x', type: 1, value: 1, started_at: 1, ended_at: 2, generate_count: 3 })
  const csv = new Response('"名称"\r\n"x"\r\n', { status: 200, headers: { 'content-type': 'text/csv; charset=utf-8' } })
  const { api, calls } = harness([response({ status: 'success', data: true }), csv, response({ status: 'success', data: true }), response({ status: 'success', data: true }), response({ status: 'success', data: true })])
  await saveCoupon(api, { id: 4, name: 'x', type: 1, value: 1, started_at: 1, ended_at: 2 })
  assert.equal(calls[0].body && (calls[0].body as Record<string, unknown>).id, 4)
  const text = await generateCouponBatch(api, { name: 'x', type: 1, value: 1, started_at: 1, ended_at: 2, generate_count: 2 })
  assert.match(text, /名称/)
  await toggleCoupon(api, 4)
  await setCouponShow(api, 4, false)
  assert.deepEqual(calls[3].body, { id: 4, show: 0 })
  await dropCoupon(api, 4)
  assert.deepEqual(calls.map((c) => c.url.split('/').slice(-2).join('/')), ['coupon/generate', 'coupon/generate', 'coupon/show', 'coupon/update', 'coupon/drop'])
})

import { assignOrder } from '../src/xboard-ops.ts'
test('order assign: body, response and validation', async () => {
  const { api, calls } = harness([response({ status: 'success', data: '7b-abc' })])
  assert.equal(await assignOrder(api, { email: ' a@b.c ', plan_id: 3, period: 'month_price', total_amount: 1200 }), '7b-abc')
  assert.deepEqual(calls[0].body, { email: 'a@b.c', plan_id: 3, period: 'month_price', total_amount: 1200 })
  await assert.rejects(assignOrder(api, { email: 'x', plan_id: 3, period: 'month_price', total_amount: 1 }), /assign_email_invalid/)
  await assert.rejects(assignOrder(api, { email: 'a@b.c', plan_id: 3, period: 'monthly', total_amount: 1 }), /assign_period_invalid/)
  await assert.rejects(assignOrder(api, { email: 'a@b.c', plan_id: 3, period: 'month_price', total_amount: 1.5 }), /assign_amount_invalid/)
  assert.equal(calls.length, 1)
})

import { fetchTrafficResetLogs, fetchTrafficResetStats, fetchUserTrafficResetHistory, resetUserTraffic } from '../src/xboard-ops.ts'
test('traffic reset: logs/stats/history/reset adapters', async () => {
  const log = { id: 1, user_id: 7, user_email: 'a@b.c', reset_type: 'monthly', reset_type_name: '按月重置', reset_time: 5, old_traffic: { upload: 1, download: 2, total: 3 }, trigger_source: 'manual', trigger_source_name: '手动重置', metadata: { reason: 'r' } }
  const { api, calls } = harness([
    response({ data: [log], pagination: { total: 1 } }),
    response({ data: { total_resets: 4, manual_resets: 1 } }),
    response({ data: { user: { id: 7, email: 'a@b.c', reset_count: 2 }, history: [log] } }),
    response({ message: 'ok', data: { user_id: 7 } }),
  ])
  const page = await fetchTrafficResetLogs(api, { user_email: ' a ', trigger_source: 'manual', start_date: '2026-10-01' })
  assert.match(calls[0].url, /traffic-reset\/logs\?/)
  assert.match(calls[0].url, /user_email=a/)
  assert.equal(page.data[0].old_total, 3)
  assert.equal(page.data[0].reason, 'r')
  assert.equal((await fetchTrafficResetStats(api, 7)).total_resets, 4)
  const h = await fetchUserTrafficResetHistory(api, 7)
  assert.equal(calls[2].url.split('?')[0], '/api/v2/adm/traffic-reset/user/7/history')
  assert.equal(h.user.reset_count, 2)
  await resetUserTraffic(api, 7, ' 补偿 ')
  assert.deepEqual(calls[3].body, { user_id: 7, reason: '补偿' })
  await assert.rejects(fetchTrafficResetLogs(api, { start_date: '2026/10/01' }), /traffic_reset_date_invalid/)
  await assert.rejects(resetUserTraffic(api, 0), /traffic_reset_user_invalid/)
})

import { deleteGiftCode, fetchGiftCodes, fetchGiftStatistics, fetchGiftTemplates, fetchGiftUsages, generateGiftCodes, giftGenerateBody, giftTemplateBody, saveGiftTemplate, toggleGiftCode, updateGiftCode } from '../src/xboard-ops.ts'
test('gift cards: list/save/generate/code adapters', async () => {
  const tpl = { id: 2, name: 'T', type: 2, status: true, rewards: { plan_id: 1 }, codes_count: 3 }
  const { api, calls } = harness([
    response({ data: [tpl], pagination: { total: 1 } }),
    ok(tpl),
    response({ data: [{ id: 9, code: 'GCX', status: 3, template_id: 2 }], pagination: { total: 1 } }),
    response({ data: [{ id: 1, code: 'GCX', user_email: 'a@b', rewards_given: { balance: 1 } }], pagination: { total: 1 } }),
    ok({ total_stats: { codes_count: 4 }, daily_usages: [{ date: '2026-10-01', count: 1 }], type_stats: [] }),
    ok({ batch_id: 'B1', count: 2 }), ok({}), ok({}), ok({}),
  ])
  assert.equal((await fetchGiftTemplates(api, { type: 2 })).data[0].type, 2)
  assert.deepEqual(calls[0].body, { page: 1, per_page: 20, type: 2 })
  assert.equal((await saveGiftTemplate(api, { id: 2, name: ' T ', type: 2, status: true, rewards: { plan_id: 1 } })).id, 2)
  assert.equal(calls[1].url.endsWith('gift-card/update-template'), true)
  assert.equal((await fetchGiftCodes(api, { batch_id: 'B1' })).data[0].status, 3)
  assert.equal((await fetchGiftUsages(api)).data[0].rewards_given.balance, 1)
  assert.equal((await fetchGiftStatistics(api)).total.codes_count, 4)
  assert.deepEqual(await generateGiftCodes(api, { template_id: 2, count: 2, prefix: 'VIP' }), { batch_id: 'B1', count: 2 })
  await toggleGiftCode(api, 9, false)
  assert.deepEqual(calls[6].body, { id: 9, action: 'disable' })
  await updateGiftCode(api, 9, { max_usage: 3, expires_at: null })
  assert.deepEqual(calls[7].body, { id: 9, max_usage: 3, expires_at: null })
  await deleteGiftCode(api, 9)
  assert.throws(() => giftTemplateBody({ name: 'x', type: 2, status: true, rewards: {} }), /gift_plan_required/)
  assert.throws(() => giftGenerateBody({ template_id: 1, count: 1, prefix: 'bad' }), /gift_prefix_invalid/)
  assert.throws(() => giftGenerateBody({ template_id: 1, count: 10001 }), /gift_count_invalid/)
})

import { dropServerGroup, fetchServerGroups, saveServerGroup } from '../src/xboard-ops.ts'
test('server groups adapters', async () => {
  const { api, calls } = harness([ok([{ id: 2, name: 'HK', server_count: 3 }]), ok(true), ok(true)])
  const groups = await fetchServerGroups(api)
  assert.equal(groups[0].server_count, 3)
  await saveServerGroup(api, { id: 2, name: ' HK2 ' })
  assert.deepEqual(calls[1].body, { name: 'HK2', id: 2 })
  await dropServerGroup(api, 2)
  await assert.rejects(saveServerGroup(api, { name: ' ' }), /server_group_name_invalid/)
})

import { dropServerRoute, fetchServerRoutes, saveServerRoute, serverRouteBody, sortServerRoutes } from '../src/xboard-ops.ts'
test('server routes adapters', async () => {
  const { api, calls } = harness([response({ data: [{ id: 1, remarks: 'r', match: ['a'], action: 'dns', action_value: '1.1.1.1', sort: 0 }] }), ok(true), response({ data: true }), ok(true)])
  assert.equal((await fetchServerRoutes(api))[0].action_value, '1.1.1.1')
  await saveServerRoute(api, { remarks: ' r ', match: ['a', ' ', 'b'], action: 'block' })
  assert.deepEqual(calls[1].body, { remarks: 'r', match: ['a', 'b'], action: 'block', action_value: null })
  await dropServerRoute(api, 1)
  await sortServerRoutes(api, [2, 1])
  assert.deepEqual(calls[3].body, { ids: [2, 1] })
  assert.throws(() => serverRouteBody({ remarks: 'r', match: ['a'], action: 'proxy' }), /server_route_value_required/)
  await assert.rejects(sortServerRoutes(api, [1, 1]), /server_route_sort_invalid/)
})

import { dropMachine, fetchMachines, machineHistory, machineInstallCommand, machineNodes, resetMachineToken, saveMachine } from '../src/xboard-ops.ts'
test('machines adapters', async () => {
  const tok = 'A'.repeat(48)
  const { api, calls } = harness([ok([{ id: 1, name: 'm', is_active: true, servers_count: 2, has_token: true }]), ok({ id: 1, token: tok, install_command: 'curl x' }), ok(true), ok({ token: tok }), ok({ command: 'curl y' }), ok([{ id: 3, name: 'n', type: 'vless' }]), ok([{ cpu: 5, recorded_at: 9 }]), ok(true)])
  assert.equal((await fetchMachines(api))[0].servers_count, 2)
  assert.equal((await saveMachine(api, { name: 'm' }))?.token, tok)
  assert.equal(await saveMachine(api, { id: 1, name: 'm2', is_active: false }), null)
  assert.deepEqual(calls[2].body, { name: 'm2', notes: null, is_active: false, id: 1 })
  assert.equal(await resetMachineToken(api, 1), tok)
  assert.equal(await machineInstallCommand(api, 1), 'curl y')
  assert.match(calls[4].url, /installCommand\?id=1$/)
  assert.equal((await machineNodes(api, 1))[0].type, 'vless')
  assert.equal((await machineHistory(api, 1))[0].cpu, 5)
  await dropMachine(api, 1)
})

import { batchServerNodes, fetchServerNodes, generateEchKey, saveServerNode, serverNodeBody, sortServerNodes, updateServerNode, updateServerNodeTrafficMode } from '../src/xboard-ops.ts'
test('node editor adapters', async () => {
  const node = { id: 3, type: 'vless', name: 'n', host: 'h', port: '443', server_port: 8443, rate: 1.5, show: true, enabled: true, group_ids: ['2'], route_ids: ['5'], tags: ['a'], protocol_settings: { tls: 2 }, parent: { id: 1, name: 'p' } }
  const { api, calls } = harness([ok([node]), ok(true), ok(true), ok(true), ok(true), ok({ key: 'K', config: 'C' })])
  const nodes = await fetchServerNodes(api)
  assert.equal(calls[0].url, '/api/v2/adm/server/manage/getNodes')
  assert.deepEqual(nodes[0].group_ids, [2])
  assert.equal(nodes[0].parent?.name, 'p')
  const input = { ...nodes[0], tags: [' a ', ''], code: null }
  await saveServerNode(api, input)
  const body = calls[1].body as Record<string, unknown>
  assert.equal(body.show, 1); assert.deepEqual(body.tags, ['a']); assert.equal(body.id, 3)
  await updateServerNode(api, 3, { show: false })
  assert.deepEqual(calls[2].body, { id: 3, show: 0 })
  await updateServerNodeTrafficMode(api, 3, 'batch_v1')
  assert.deepEqual(calls[3].body, { id: 3, traffic_mode: 'batch_v1' })
  await sortServerNodes(api, [3, 1])
  assert.deepEqual(calls[4].body, [{ id: 3, order: 0 }, { id: 1, order: 1 }])
  await batchServerNodes(api, 'hide', [3, 3])
  assert.deepEqual(calls[5].body, { ids: [3], show: 0 })
  assert.deepEqual(await generateEchKey(api, 'ech.example'), { key: 'K', config: 'C' })
  assert.equal(calls[6].init?.method ?? calls[6].method, 'GET')
  assert.throws(() => serverNodeBody({ ...input, port: '70000' }), /node_port_invalid/)
  assert.throws(() => serverNodeBody({ ...input, rate_time_ranges: [{ start: '24:00', end: '01:00', rate: 1 }] }), /node_rate_range_invalid/)
})
