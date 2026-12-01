import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createXboardAdminApi, XboardApiError, type XboardFetchLike } from '../src/xboard.ts'

function response(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })
}

function mockFetch(responses: Response[]) {
  const calls: Array<{ url: string; init: RequestInit }> = []
  let index = 0
  const fetchImpl: XboardFetchLike = async (input, init) => {
    calls.push({ url: String(input), init: init ?? {} })
    return responses[Math.min(index++, responses.length - 1)].clone()
  }
  return { calls, fetchImpl }
}

const token = 'xboard-fixture-token'

test('XBoard adapter uses secure admin path and Bearer auth', async () => {
  const mock = mockFetch([response({ status: 'success', message: 'ok', data: { total: 3 }, error: null })])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  const value = await api.requestJson('stat/getStats')
  assert.deepEqual(value, { total: 3 })
  assert.equal(mock.calls[0].url, '/api/v2/secure-7b/stat/getStats')
  assert.equal(mock.calls[0].init.method, 'GET')
  assert.equal((mock.calls[0].init.headers as Record<string, string>).Authorization, `Bearer ${token}`)
  assert.equal(mock.calls[0].init.credentials, 'omit')
})

test('XBoard adapter preserves mixed response envelopes', async () => {
  const plan = {
    id: 1, name: 'Starter', tags: [], content: '', capacity_limit: null, transfer_enable: 10,
    speed_limit: null, device_limit: null, show: true, sell: true, renew: true, reset_traffic_method: null,
    sort: 1, created_at: 1700000000, updated_at: 1700000001, month_price: 1500, quarter_price: null,
    half_year_price: null, year_price: 12000, two_year_price: null, three_year_price: null, onetime_price: null, reset_price: null,
    users_count: 3, active_users_count: 2, pending_orders_count: 1,
  }
  const mock = mockFetch([
    response({ status: 'success', message: 'ok', data: [plan], error: null }),
    response({ data: { data: [{ id: 2, email: 'user@example.test' }], total: 1, current: 2, pageSize: 10 } }),
    response({ code: 0, message: 'success', data: { list: [], summary: {} } }),
  ])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  assert.deepEqual(await api.fetchPlans(), [plan])
  assert.deepEqual(await api.fetchUsers({ current: 2, pageSize: 10 }), { data: [{ id: 2, email: 'user@example.test' }], total: 1, current: 2, pageSize: 10 })
  assert.deepEqual(await api.getOrder({ start_date: '2026-01-01', end_date: '2026-01-31' }), { code: 0, message: 'success', data: { list: [], summary: {} } })
  assert.match(mock.calls[1].url, /user\/fetch\?current=2&pageSize=10/)
})

test('XBoard adapter supports JSON and form bodies without exposing secrets', async () => {
  const mock = mockFetch([response({ status: 'success', message: 'ok', data: true, error: null }), response({ status: 'success', message: 'ok', data: true, error: null })])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  await api.requestJson('user/update', { method: 'POST', body: { id: 7, display_name: 'Admin' } })
  await api.requestJson('payment/getPaymentForm', { method: 'POST', form: true, body: { method: 'EPay', key: 'secret-do-not-log' } })
  assert.equal(mock.calls[0].init.headers && (mock.calls[0].init.headers as Record<string, string>)['Content-Type'], 'application/json')
  assert.equal(mock.calls[1].init.headers && (mock.calls[1].init.headers as Record<string, string>)['Content-Type'], 'application/x-www-form-urlencoded;charset=UTF-8')
  assert.ok(!JSON.stringify(mock.calls).includes('Authorization:'))
})

test('XBoard adapter maps auth, forbidden and unavailable errors', async () => {
  for (const [status, kind] of [[401, 'unauthorized'], [403, 'forbidden'], [503, 'unavailable']] as const) {
    const mock = mockFetch([response({ error: 'stable_backend_code', secret: 'do-not-echo' }, status)])
    const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
    await assert.rejects(api.getStats(), (error: unknown) => {
      assert.ok(error instanceof XboardApiError)
      assert.equal(error.status, status)
      assert.equal(error.kind, kind)
      assert.ok(!error.message.includes('do-not-echo'))
      return true
    })
  }
})

test('XBoard user actions post opaque ids without putting them in paths', async () => {
  const mock = mockFetch([
    response({ status: 'success', message: 'ok', data: { updated: 1, scope: 'selected' }, error: null }),
    response({ status: 'success', message: 'ok', data: { updated: 1, scope: 'selected' }, error: null }),
    response({ status: 'success', message: 'ok', data: { id: 1001, uuid: 'secret-uuid' }, error: null }),
  ])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  await api.banUser(1001, true)
  await api.resetTraffic('11111111-1111-4111-8111-111111111111')
  const secret = await api.resetSecret(1001)
  assert.deepEqual(secret, { id: 1001, uuid: 'secret-uuid' })
  assert.match(mock.calls[0].url, /user\/ban$/)
  assert.match(mock.calls[1].url, /user\/resetTraffic$/)
  assert.match(mock.calls[2].url, /user\/resetSecret$/)
  const banBody = JSON.parse(String(mock.calls[0].init.body))
  assert.equal(banBody.scope, 'selected')
  assert.deepEqual(banBody.user_ids, [1001])
  assert.equal('id' in banBody, false)
  const resetBody = JSON.parse(String(mock.calls[1].init.body))
  assert.equal(resetBody.scope, 'selected')
  assert.deepEqual(resetBody.user_ids, ['11111111-1111-4111-8111-111111111111'])
  assert.equal((mock.calls[0].init.headers as Record<string, string>).Authorization, `Bearer ${token}`)
})

test('XBoard unban goes through user/update for one user, never the tenant-wide ban endpoint', async () => {
  const mock = mockFetch([response({ status: 'success', message: 'ok', data: { updated: 1 }, error: null })])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  await api.banUser(1001, false)
  assert.match(mock.calls[0].url, /user\/update$/)
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), { id: 1001, banned: false })
})

test('XBoard adapter fetches a single user by compatible id over GET', async () => {
  const mock = mockFetch([
    response({ status: 'success', message: 'ok', data: { id: 1001, email: 'a@example.invalid', invite_user: { id: 1000, email: 'b@example.invalid' } }, error: null }),
  ])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  const user = await api.getUserInfoById(1001)
  assert.equal(user.email, 'a@example.invalid')
  assert.equal(user.invite_user?.id, 1000)
  assert.match(mock.calls[0].url, /user\/getUserInfoById\?id=1001$/)
  assert.equal(mock.calls[0].init.method, 'GET')
})

test('XBoard adapter generates users and reports the created batch', async () => {
  const mock = mockFetch([
    response({ status: 'success', message: 'ok', data: [{ email: 'g_1@example.invalid', password: 'g_1@example.invalid', expired_at: '长期有效' }], error: null }),
  ])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  const rows = await api.generateUsers({ email_prefix: 'g', email_suffix: 'example.invalid', generate_count: 1 })
  assert.equal(rows.length, 1)
  assert.match(mock.calls[0].url, /user\/generate$/)
  assert.equal(JSON.parse(String(mock.calls[0].init.body)).generate_count, 1)
})

test('XBoard adapter queues bulk mail through user/sendMail', async () => {
  const mock = mockFetch([
    response({ status: 'success', message: 'ok', data: true, error: null }),
  ])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  assert.equal(await api.sendMailToUsers({ scope: 'selected', user_ids: [1001], subject: 's', content: 'c' }), true)
  assert.match(mock.calls[0].url, /user\/sendMail$/)
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)).user_ids, [1001])
})

test('XBoard adapter destroys a user by compatible id', async () => {
  const mock = mockFetch([
    response({ status: 'success', message: 'ok', data: true, error: null }),
  ])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  assert.equal(await api.destroyUser(1001), true)
  assert.match(mock.calls[0].url, /user\/destroy$/)
  assert.equal(JSON.parse(String(mock.calls[0].init.body)).id, 1001)
})

test('XBoard adapter updates only the order commission status', async () => {
  const mock = mockFetch([
    response({ status: 'success', message: 'ok', data: true, error: null }),
  ])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  assert.equal(await api.updateOrderCommission('TN-1', 1), true)
  assert.match(mock.calls[0].url, /order\/update$/)
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), { trade_no: 'TN-1', commission_status: 1 })
})

test('plan sort sends complete ordered ids and rejects unsafe batches', async () => {
  const mock = mockFetch([response({ status: 'success', data: true, error: null })])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  assert.equal(await api.sortPlans([3, 1, 2]), true)
  assert.match(mock.calls[0].url, /plan\/sort$/)
  assert.equal(mock.calls[0].init.method, 'POST')
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), { ids: [3, 1, 2] })
  for (const ids of [[], [1, 1], [0], [-1], [1.5]]) await assert.rejects(api.sortPlans(ids))
  assert.equal(mock.calls.length, 1)
})

test('plan copy and delete reject unconfirmed success responses', async () => {
  for (const method of ['copyPlan', 'dropPlan'] as const) {
    for (const data of [false, null, {}, { updated: 1 }]) {
      const mock = mockFetch([response({ status: 'success', data, error: null })])
      const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
      await assert.rejects(api[method](1), 'only data:true confirms this mutation')
      assert.equal(mock.calls.length, 1)
    }
  }
})

test('XBoard adapter copies and deletes plans through admin endpoints', async () => {
  const mock = mockFetch([
    response({ status: 'success', message: 'ok', data: true, error: null }),
    response({ status: 'success', message: 'ok', data: true, error: null }),
  ])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  assert.equal(await api.copyPlan(1001), true)
  assert.equal(await api.dropPlan(1001), true)
  assert.match(mock.calls[0].url, /plan\/copy$/)
  assert.match(mock.calls[1].url, /plan\/drop$/)
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), { id: 1001 })
  assert.deepEqual(JSON.parse(String(mock.calls[1].init.body)), { id: 1001 })
})

test('XBoard adapter creates users through user/save with a typed patch', async () => {
  const mock = mockFetch([
    response({ status: 'success', message: '操作成功', data: { id: 1001, native_id: '11111111-1111-4111-8111-111111111111', updated: 1 }, error: null }),
  ])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  const result = await api.saveUser({
    email: 'new.user@example.test',
    password: 'correct-horse-battery',
    plan_id: 7,
    remarks: 'trial account',
    banned: false,
    discount: 95,
    device_limit: 3,
    speed_limit: 100,
    expired_at: 1798761600,
    transfer_enable: 107374182400,
  })
  assert.deepEqual(result, { id: 1001, native_id: '11111111-1111-4111-8111-111111111111', updated: 1 })
  assert.equal(mock.calls[0].url, '/api/v2/secure-7b/user/save')
  assert.equal(mock.calls[0].init.method, 'POST')
  assert.equal((mock.calls[0].init.headers as Record<string, string>)['Content-Type'], 'application/json')
  assert.equal((mock.calls[0].init.headers as Record<string, string>).Authorization, `Bearer ${token}`)
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), {
    email: 'new.user@example.test',
    password: 'correct-horse-battery',
    plan_id: 7,
    remarks: 'trial account',
    banned: false,
    discount: 95,
    device_limit: 3,
    speed_limit: 100,
    expired_at: 1798761600,
    transfer_enable: 107374182400,
  })
})

test('XBoard adapter updates users by numeric id through user/update and unwraps data:true', async () => {
  const mock = mockFetch([
    response({ status: 'success', message: '操作成功', data: true, error: null }),
  ])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  const result = await api.updateUser(1001, { email: 'renamed@example.test', banned: true, remarks: null, expired_at: null })
  assert.deepEqual(result, { updated: 1 })
  assert.match(mock.calls[0].url, /\/admin\/user\/update$/)
  assert.equal(mock.calls[0].init.method, 'POST')
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), {
    id: 1001,
    email: 'renamed@example.test',
    banned: true,
    remarks: null,
    expired_at: null,
  })
  assert.ok(!mock.calls[0].url.includes('1001'))
})

test('XBoard adapter updates users by UUID id without leaking it into the path', async () => {
  const uuid = '11111111-1111-4111-8111-111111111111'
  const mock = mockFetch([
    response({ status: 'success', message: '操作成功', data: { updated: 1, scope: 'selected' }, error: null }),
  ])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  await api.updateUser(uuid, { device_limit: 5 })
  assert.match(mock.calls[0].url, /\/admin\/user\/update$/)
  assert.ok(!mock.calls[0].url.includes(uuid))
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), { id: uuid, device_limit: 5 })
})

test('XBoard adapter unwraps nested passport envelopes for user writes', async () => {
  const mock = mockFetch([
    response({ status: 'success', message: '操作成功', data: { data: { id: 2002, native_id: '22222222-2222-4222-8222-222222222222', updated: 1 } }, error: null }),
  ])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  const result = await api.saveUser({ email: 'nested@example.test', password: 'correct-horse-battery' })
  assert.deepEqual(result, { id: 2002, native_id: '22222222-2222-4222-8222-222222222222', updated: 1 })
})

test('XBoard adapter rejects endpoint traversal paths before sending', async () => {
  const mock = mockFetch([response({})])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  await assert.rejects(api.requestJson('../secrets'), (error: unknown) => error instanceof XboardApiError && error.code === 'invalid_endpoint_path')
  assert.equal(mock.calls.length, 0)
})

test('XBoard adapter requires an independent token source', async () => {
  const api = createXboardAdminApi({ fetchImpl: async () => response({}) })
  await assert.rejects(api.getStats(), (error: unknown) => error instanceof XboardApiError && error.kind === 'unauthorized')
})

test('XBoard adapter batch-updates selected users with mixed numeric and UUID ids', async () => {
  const uuid = '33333333-3333-4333-8333-333333333333'
  const mock = mockFetch([
    response({ status: 'success', message: '操作成功', data: { updated: 3, scope: 'selected' }, error: null }),
  ])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  const result = await api.batchUpdateUsers([1001, uuid, '1002'], { remarks: 'batch changed', discount: 17 })
  assert.deepEqual(result, { updated: 3, scope: 'selected' })
  assert.equal(mock.calls[0].url, '/api/v2/secure-7b/user/batchUpdate')
  assert.equal(mock.calls[0].init.method, 'POST')
  assert.equal((mock.calls[0].init.headers as Record<string, string>)['Content-Type'], 'application/json')
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), {
    scope: 'selected',
    user_ids: [1001, uuid, '1002'],
    remarks: 'batch changed',
    discount: 17,
  })
  assert.ok(!mock.calls[0].url.includes(uuid) && !mock.calls[0].url.includes('1001'))
})

test('XBoard adapter keeps selector keys out of batch update patches', async () => {
  const mock = mockFetch([
    response({ status: 'success', message: '操作成功', data: { updated: 1, scope: 'selected' }, error: null }),
  ])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  const hostile = { id: 9999, scope: 'all', user_ids: [1, 2, 3], filter: [], sort: [], remarks: 'only remarks' } as unknown as Parameters<typeof api.batchUpdateUsers>[1]
  await api.batchUpdateUsers([1001], hostile)
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), {
    scope: 'selected',
    user_ids: [1001],
    remarks: 'only remarks',
  })
})

test('XBoard adapter batch-deletes selected users with a selector-only body', async () => {
  const uuid = '44444444-4444-4444-8444-444444444444'
  const mock = mockFetch([
    response({ status: 'success', message: '操作成功', data: { updated: 2, scope: 'selected' }, error: null }),
  ])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  const result = await api.batchDeleteUsers([1001, uuid])
  assert.deepEqual(result, { updated: 2, scope: 'selected' })
  assert.match(mock.calls[0].url, /\/admin\/user\/batchDelete$/)
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), { scope: 'selected', user_ids: [1001, uuid] })
  assert.ok(!mock.calls[0].url.includes(uuid) && !mock.calls[0].url.includes('1001'))
})

test('XBoard adapter deduplicates selected ids and unwraps nested passport envelopes', async () => {
  const uuid = '55555555-5555-4555-8555-555555555555'
  const mock = mockFetch([
    response({ status: 'success', message: '操作成功', data: { data: { updated: 2, scope: 'selected' } }, error: null }),
  ])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  const result = await api.batchUpdateUsers([uuid, 1001, uuid, 1001], { banned: true })
  assert.deepEqual(result, { updated: 2, scope: 'selected' })
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), { scope: 'selected', user_ids: [uuid, 1001], banned: true })
})

test('XBoard adapter refuses empty or malformed selected batches before sending', async () => {
  const mock = mockFetch([response({})])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  await assert.rejects(api.batchDeleteUsers([]), (error: unknown) => error instanceof XboardApiError && error.code === 'user_ids_required')
  await assert.rejects(api.batchUpdateUsers([0], { remarks: 'x' }), (error: unknown) => error instanceof XboardApiError && error.code === 'user_ids_invalid')
  await assert.rejects(api.batchUpdateUsers([-1], { remarks: 'x' }), (error: unknown) => error instanceof XboardApiError && error.code === 'user_ids_invalid')
  await assert.rejects(api.batchUpdateUsers(['   '], { remarks: 'x' }), (error: unknown) => error instanceof XboardApiError && error.code === 'user_ids_invalid')
  assert.equal(mock.calls.length, 0)
})

test('XBoard adapter surfaces backend failures on selected batches', async () => {
  const mock = mockFetch([response({ status: 'fail', message: '用户不存在', data: null, error: 'reference_not_found' })])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  await assert.rejects(api.batchDeleteUsers([1001]), (error: unknown) => error instanceof XboardApiError && error.code === 'xboard_request_failed')
  assert.equal(mock.calls.length, 1)
})

const CSV_HEADER = '\u{feff}email,balance_minor,commission_balance_minor,traffic_limit_bytes,traffic_used_bytes,u,d,expired_at,plan\r\n'

function csvResponse(body: string, contentType = 'text/csv; charset=utf-8', status = 200) {
  return new Response(body, { status, headers: { 'content-type': contentType, 'content-disposition': 'attachment; filename=users.csv' } })
}

test('XBoard adapter downloads selected users as CSV text from user/dumpCSV', async () => {
  const uuid = '66666666-6666-4666-8666-666666666666'
  const csv = `${CSV_HEADER}"a@example.test","123",`
  const mock = mockFetch([csvResponse(csv)])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  const result = await api.dumpUsersCsv([1001, uuid, '1002'])
  assert.equal(typeof result, 'string')
  assert.equal(result, csv)
  assert.equal(mock.calls[0].url, '/api/v2/secure-7b/user/dumpCSV')
  assert.equal(mock.calls[0].init.method, 'POST')
  const headers = mock.calls[0].init.headers as Record<string, string>
  assert.equal(headers['Content-Type'], 'application/json')
  assert.equal(headers.Authorization, `Bearer ${token}`)
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), { scope: 'selected', user_ids: [1001, uuid, '1002'] })
  assert.ok(!mock.calls[0].url.includes(uuid) && !mock.calls[0].url.includes('1001'))
})

test('XBoard adapter returns a Blob for compatible binary CSV responses', async () => {
  const csv = `${CSV_HEADER}"b@example.test","0",`
  const mock = mockFetch([csvResponse(csv, 'application/octet-stream')])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  const result = await api.dumpUsersCsv([1001])
  assert.ok(result instanceof Blob)
  // Blob 保留原始字节（含后端刻意附加的 UTF-8 BOM）；blob.text() 会剥 BOM，故按字节解码比对。
  assert.equal(new TextDecoder('utf-8', { ignoreBOM: true }).decode(await (result as Blob).arrayBuffer()), csv)
})

test('XBoard adapter validates dump CSV id batches before sending', async () => {
  const mock = mockFetch([csvResponse(CSV_HEADER)])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  const tooMany = Array.from({ length: 501 }, (_, i) => i + 1)
  await assert.rejects(api.dumpUsersCsv([]), (error: unknown) => error instanceof XboardApiError && error.code === 'user_ids_required')
  await assert.rejects(api.dumpUsersCsv([0]), (error: unknown) => error instanceof XboardApiError && error.code === 'user_ids_invalid')
  await assert.rejects(api.dumpUsersCsv(['   ']), (error: unknown) => error instanceof XboardApiError && error.code === 'user_ids_invalid')
  await assert.rejects(api.dumpUsersCsv(tooMany), (error: unknown) => error instanceof XboardApiError && error.code === 'user_ids_invalid')
  assert.equal(mock.calls.length, 0)
})

test('XBoard adapter maps dump CSV backend failures and never leaks the body', async () => {
  const cases: Array<[number, string, XboardApiError['kind']]> = [
    [404, 'reference_not_found', 'bad_request'],
    [422, 'user_ids_required', 'bad_request'],
    [503, 'database_unavailable', 'unavailable'],
  ]
  for (const [status, code, kind] of cases) {
    const mock = mockFetch([response({ status: 'fail', message: 'nope', data: null, error: code }, status)])
    const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
    await assert.rejects(api.dumpUsersCsv([1001]), (error: unknown) => {
      assert.ok(error instanceof XboardApiError)
      assert.equal(error.status, status)
      assert.equal(error.kind, kind)
      assert.equal(error.code, code)
      return true
    })
  }
  const leak = mockFetch([csvResponse('secret@example.test,"999",\r\n', 'text/csv; charset=utf-8', 500)])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: leak.fetchImpl })
  await assert.rejects(api.dumpUsersCsv([1001]), (error: unknown) => {
    assert.ok(error instanceof XboardApiError)
    assert.equal(error.code, 'http_500')
    assert.ok(!error.message.includes('secret@example.test') && !error.message.includes('999'))
    return true
  })
})

test('XBoard adapter rejects non-CSV successful dump responses', async () => {
  const mock = mockFetch([response({ status: 'success', message: 'ok', data: { rows: 1 }, error: null })])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  await assert.rejects(api.dumpUsersCsv([1001]), (error: unknown) => error instanceof XboardApiError && error.kind === 'invalid_response' && error.code === 'invalid_response')
})

test('XBoard adapter sets invite users with numeric and UUID ids in a fixed POST body', async () => {
  const uuid = '77777777-7777-4777-8777-777777777777'
  const mock = mockFetch([
    response({ status: 'success', message: 'ok', data: true, error: null }),
    response({ status: 'success', message: 'ok', data: { updated: 1 }, error: null }),
  ])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  assert.deepEqual(await api.setInviteUser(1001, { invite_user_email: ' inviter@example.test ' }), { updated: 1 })
  assert.deepEqual(await api.setInviteUser(uuid, { invite_user_id: 1002 }), { updated: 1 })
  assert.equal(mock.calls[0].url, '/api/v2/secure-7b/user/setInviteUser')
  assert.equal(mock.calls[0].init.method, 'POST')
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), { id: 1001, invite_user_email: 'inviter@example.test' })
  assert.deepEqual(JSON.parse(String(mock.calls[1].init.body)), { id: uuid, invite_user_id: 1002 })
  assert.ok(!mock.calls[0].url.includes(String(1001)) && !mock.calls[1].url.includes(uuid))
})

test('XBoard adapter clears invite users with clear and null targets', async () => {
  const mock = mockFetch([
    response({ status: 'success', message: 'ok', data: true, error: null }),
    response({ status: 'success', message: 'ok', data: true, error: null }),
  ])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  await api.setInviteUser(1001, { clear: true })
  await api.setInviteUser('88888888-8888-4888-8888-888888888888', null)
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), { id: 1001, invite_user_email: null })
  assert.deepEqual(JSON.parse(String(mock.calls[1].init.body)), { id: '88888888-8888-4888-8888-888888888888', invite_user_email: null })
})

test('XBoard adapter rejects unsafe invite targets before sending', async () => {
  const mock = mockFetch([response({ status: 'success', message: 'ok', data: true, error: null })])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  const invalidTargets = [
    { invite_user_email: 'a@example.test', invite_user_id: 7 },
    { invite_user_email: 'a@example.test', clear: true },
    { invite_user_id: 7, clear: true },
    { invite_user_email: '   ' },
    { invite_user_id: 0 },
  ]
  for (const target of invalidTargets) {
    await assert.rejects(api.setInviteUser(1001, target as never), (error: unknown) => error instanceof XboardApiError && error.code === 'invite_target_invalid')
  }
  await assert.rejects(api.setInviteUser(0, { clear: true }), (error: unknown) => error instanceof XboardApiError && error.code === 'user_id_invalid')
  assert.equal(mock.calls.length, 0)
})

test('XBoard adapter fetches and validates user history with numeric and UUID ids', async () => {
  const uuid = '99999999-9999-4999-8999-999999999999'
  const page = { data: [{ id: 9, action: 'user.update', actor_admin_id: null, outcome: 'success', details: { field: 'remarks' }, created_at: 1798761600 }], total: 1, current: 3, pageSize: 25 }
  const mock = mockFetch([
    response({ status: 'success', message: 'ok', data: page, error: null }),
    response({ status: 'success', message: 'ok', data: { data: [], total: 0, current: 1, pageSize: 20 }, error: null }),
  ])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  assert.deepEqual(await api.fetchUserHistory(1001, { current: 3, pageSize: 25 }), page)
  assert.deepEqual(await api.fetchUserHistory(uuid), { data: [], total: 0, current: 1, pageSize: 20 })
  assert.equal(mock.calls[0].url, '/api/v2/secure-7b/user/history?user_id=1001&current=3&pageSize=25')
  assert.equal(mock.calls[1].url, `/api/v2/secure-7b/user/history?user_id=${uuid}&current=1&pageSize=20`)
  assert.equal(mock.calls[0].init.method, 'GET')
})

test('XBoard adapter rejects invalid history pagination and response rows before sending or returning', async () => {
  const mock = mockFetch([
    response({ status: 'success', message: 'ok', data: { data: [{ id: 'bad' }], total: 1, current: 1, pageSize: 20 }, error: null }),
  ])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  for (const params of [{ current: 0 }, { current: 1_000_001 }, { pageSize: 0 }, { pageSize: 201 }, { current: 1.5 }, { pageSize: 2.5 }]) {
    await assert.rejects(api.fetchUserHistory(1001, params), (error: unknown) => error instanceof XboardApiError && error.code === 'pagination_invalid')
  }
  assert.equal(mock.calls.length, 0)
  await assert.rejects(api.fetchUserHistory(1001), (error: unknown) => error instanceof XboardApiError && error.code === 'invalid_user_history')
})

test('XBoard node adapter fetches bare and passport rows with numeric and UUID ids', async () => {
  const uuid = '11111111-1111-4111-8111-111111111111'
  const numeric = { id: 1001, name: 'Tokyo', type: 'vless', enabled: true, show: true, sort: 1 }
  const opaque = { id: uuid, name: 'Frankfurt', type: 'hysteria', enabled: false, show: false, sort: 2 }
  const mock = mockFetch([
    response({ data: [numeric, opaque] }),
    response({ status: 'success', message: 'ok', data: [opaque], error: null }),
  ])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  assert.deepEqual(await api.fetchNodes(), [numeric, opaque])
  assert.deepEqual(await api.fetchNodes(), [opaque])
  assert.equal(mock.calls[0].url, '/api/v2/secure-7b/server/manage/fetch')
  assert.equal(mock.calls[0].init.method, 'GET')
  assert.equal(mock.calls[1].url, '/api/v2/secure-7b/server/manage/fetch')
})

test('XBoard node adapter saves, updates and drops with POST body ids and filtered patches', async () => {
  const uuid = '22222222-2222-4222-8222-222222222222'
  const mock = mockFetch([
    response({ status: 'success', message: 'ok', data: true, error: null }),
    response({ data: { updated: 1 } }),
    response({ status: 'success', message: 'ok', data: true, error: null }),
  ])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  assert.deepEqual(await api.saveNode({ name: ' New node ', type: ' VLESS ', enabled: true, show: 1, unknown: 'drop me' } as never), { updated: 1 })
  assert.deepEqual(await api.updateNode(uuid, { name: 'Updated', machine_id: 7, route_policy: {}, id: 999, scope: 'all' } as never), { updated: 1 })
  assert.deepEqual(await api.dropNode(1001), { updated: 1 })

  assert.equal(mock.calls[0].url, '/api/v2/secure-7b/server/manage/save')
  assert.equal(mock.calls[1].url, '/api/v2/secure-7b/server/manage/update')
  assert.equal(mock.calls[2].url, '/api/v2/secure-7b/server/manage/drop')
  assert.equal(mock.calls[0].init.method, 'POST')
  assert.equal(mock.calls[1].init.method, 'POST')
  assert.equal(mock.calls[2].init.method, 'POST')
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), { name: 'New node', type: 'vless', enabled: true, show: 1 })
  assert.deepEqual(JSON.parse(String(mock.calls[1].init.body)), { id: uuid, name: 'Updated', machine_id: 7, route_policy: {} })
  assert.deepEqual(JSON.parse(String(mock.calls[2].init.body)), { id: 1001 })
  assert.ok(!mock.calls[1].url.includes(uuid) && !mock.calls[2].url.includes('1001'))
})

test('XBoard node adapter maps HTTP and passport failures without leaking details', async () => {
  for (const [status, kind] of [[401, 'unauthorized'], [403, 'forbidden'], [503, 'unavailable']] as const) {
    const mock = mockFetch([response({ error: 'node_backend_code', message: 'secret details' }, status)])
    const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
    await assert.rejects(api.dropNode(1001), (error: unknown) => {
      assert.ok(error instanceof XboardApiError)
      assert.equal(error.status, status)
      assert.equal(error.kind, kind)
      assert.ok(!error.message.includes('secret details'))
      return true
    })
  }
  const passport = mockFetch([response({ status: 'fail', message: 'secret details', data: null, error: 'node_not_found' })])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: passport.fetchImpl })
  await assert.rejects(api.dropNode(1001), (error: unknown) => error instanceof XboardApiError && error.code === 'xboard_request_failed')
})

test('XBoard node adapter rejects malformed response rows', async () => {
  const cases = [
    { data: { id: 1001, name: 'not-an-array', type: 'vless' } },
    { data: [{ id: 0, name: 'bad', type: 'vless' }] },
    { data: [{ id: 1001, name: '', type: 'vless' }] },
    { data: [{ id: 1001, name: 'good', type: '' }] },
    { data: [{ id: 1001, name: 'good' }] },
  ]
  for (const body of cases) {
    const mock = mockFetch([response(body)])
    const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
    await assert.rejects(api.fetchNodes(), (error: unknown) => error instanceof XboardApiError && error.kind === 'invalid_response')
  }
})

test('XBoard node adapter rejects invalid name, type and id boundaries before sending', async () => {
  const mock = mockFetch([response({ status: 'success', message: 'ok', data: true, error: null })])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  const tooLong = 'n'.repeat(161)
  await assert.rejects(api.saveNode({ name: '', type: 'vless' }), (error: unknown) => error instanceof XboardApiError && error.code === 'node_name_invalid')
  await assert.rejects(api.saveNode({ name: tooLong, type: 'vless' }), (error: unknown) => error instanceof XboardApiError && error.code === 'node_name_invalid')
  await assert.rejects(api.saveNode({ name: 'node', type: '   ' }), (error: unknown) => error instanceof XboardApiError && error.code === 'node_type_invalid')
  await assert.rejects(api.updateNode(0, { name: 'node' }), (error: unknown) => error instanceof XboardApiError && error.code === 'node_id_invalid')
  await assert.rejects(api.updateNode('not-a-uuid', { name: 'node' }), (error: unknown) => error instanceof XboardApiError && error.code === 'node_id_invalid')
  await assert.rejects(api.dropNode(Number.MAX_SAFE_INTEGER + 1), (error: unknown) => error instanceof XboardApiError && error.code === 'node_id_invalid')
  assert.equal(mock.calls.length, 0)
})

test('XBoard plan adapter fetches passport plans with prices and management counters', async () => {
  const plan = {
    id: 7,
    name: 'Pro',
    tags: ['vip'],
    content: 'fast plan',
    capacity_limit: 100,
    transfer_enable: 500,
    speed_limit: 12,
    device_limit: 3,
    show: true,
    sell: false,
    renew: true,
    reset_traffic_method: 1,
    sort: 2,
    created_at: 1700000000,
    updated_at: 1700000001,
    month_price: 1500,
    quarter_price: null,
    half_year_price: 4200,
    year_price: 12000,
    two_year_price: null,
    three_year_price: 30000,
    onetime_price: 50000,
    reset_price: 300,
    users_count: 12,
    active_users_count: 9,
    pending_orders_count: 2,
  }
  const mock = mockFetch([response({ status: 'success', message: 'ok', data: [plan], error: null })])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  assert.deepEqual(await api.fetchPlans(), [plan])
  assert.equal(mock.calls[0].url, '/api/v2/secure-7b/plan/fetch')
  assert.equal(mock.calls[0].init.method, 'GET')
})

test('XBoard plan adapter saves and updates with filtered JSON bodies and body-only ids', async () => {
  const mock = mockFetch([
    response({ status: 'success', message: 'ok', data: true, error: null }),
    response({ status: 'success', message: 'ok', data: true, error: null }),
  ])
  const api = createXboardAdminApi({ baseUrl: '/api/v2', adminPath: 'secure-7b', getToken: () => token, fetchImpl: mock.fetchImpl })
  assert.deepEqual(await api.savePlan({
    name: '  New plan  ',
    content: 'description',
    transfer_enable: 100,
    speed_limit: 25,
    device_limit: 3,
    capacity_limit: 50,
    reset_traffic_method: 1,
    tags: ['new'],
    show: true,
    sell: true,
    renew: false,
    month_price: 1500,
    quarter_price: null,
    year_price: 12000,
    unknown: 'drop me',
    id: 999,
  } as never), { updated: 1 })
  assert.deepEqual(await api.updatePlan('42', { show: false, sell: true, renew: false, id: 999, scope: 'all' } as never), { updated: 1 })
  assert.equal(mock.calls[0].url, '/api/v2/secure-7b/plan/save')
  assert.equal(mock.calls[1].url, '/api/v2/secure-7b/plan/update')
  assert.equal(mock.calls[0].init.method, 'POST')
  assert.equal(mock.calls[1].init.method, 'POST')
  assert.deepEqual(JSON.parse(String(mock.calls[0].init.body)), {
    name: 'New plan', content: 'description', transfer_enable: 100, speed_limit: 25,
    id: 999, device_limit: 3, capacity_limit: 50, reset_traffic_method: 1, tags: ['new'], show: true,
    sell: true, renew: false, month_price: 1500, quarter_price: null, year_price: 12000,
  })
  assert.deepEqual(JSON.parse(String(mock.calls[1].init.body)), { id: 42, show: false, sell: true, renew: false })
  assert.ok(!mock.calls[1].url.includes('42'))
})

test('XBoard plan adapter maps HTTP and passport failures without leaking details', async () => {
  for (const [status, kind] of [[401, 'unauthorized'], [403, 'forbidden'], [503, 'unavailable']] as const) {
    const mock = mockFetch([response({ error: 'plan_backend_code', message: 'secret details' }, status)])
    const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
    await assert.rejects(api.updatePlan(7, { show: false }), (error: unknown) => {
      assert.ok(error instanceof XboardApiError)
      assert.equal(error.kind, kind)
      assert.equal(error.status, status)
      assert.equal(error.code, 'plan_backend_code')
      assert.ok(!error.message.includes('secret details'))
      return true
    })
  }
  const passport = mockFetch([response({ status: 'fail', message: 'secret details', data: null, error: 'plan_not_found' })])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: passport.fetchImpl })
  await assert.rejects(api.updatePlan(7, { show: false }), (error: unknown) => error instanceof XboardApiError && error.code === 'xboard_request_failed')
})

test('XBoard plan adapter rejects malformed rows and invalid boundaries before sending', async () => {
  const malformed = [
    { id: 7, name: 'Plan' },
    { id: 7, name: 'Plan', tags: [], content: '', capacity_limit: -1, transfer_enable: 1, speed_limit: null, device_limit: null, show: true, sell: true, renew: true, reset_traffic_method: null, sort: 1, created_at: 1, updated_at: 1, month_price: 1, quarter_price: null, half_year_price: null, year_price: null, two_year_price: null, three_year_price: null, onetime_price: null, reset_price: null },
  ]
  for (const row of malformed) {
    const mock = mockFetch([response({ status: 'success', message: 'ok', data: [row], error: null })])
    const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
    await assert.rejects(api.fetchPlans(), (error: unknown) => error instanceof XboardApiError && error.kind === 'invalid_response' && error.code === 'invalid_plan_row')
  }
  const mock = mockFetch([response({ status: 'success', message: 'ok', data: true, error: null })])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  const invalidPatches = [
    { name: '', transfer_enable: 1 },
    { name: 'Plan', transfer_enable: -1 },
    { name: 'Plan', transfer_enable: 1, speed_limit: -1 },
    { name: 'Plan', transfer_enable: 1, speed_limit: 1.5 },
    { name: 'Plan', transfer_enable: 1, device_limit: -1 },
    { name: 'Plan', transfer_enable: 1, capacity_limit: -1 },
    { name: 'Plan', transfer_enable: 1, month_price: -1 },
    { name: 'Plan', transfer_enable: 1, month_price: 1.5 },
  ]
  for (const patch of invalidPatches) {
    await assert.rejects(api.savePlan(patch), (error: unknown) => error instanceof XboardApiError && error.kind === 'bad_request')
  }
  for (const id of [0, -1, 1.5, '', '0', 'not-an-id', Number.MAX_SAFE_INTEGER + 1]) {
    await assert.rejects(api.updatePlan(id as never, { show: false }), (error: unknown) => error instanceof XboardApiError && error.code === 'plan_id_invalid')
  }
  assert.equal(mock.calls.length, 0)
})

test('XBoard adapter maps user history backend errors without leaking details', async () => {
  const mock = mockFetch([response({ status: 'fail', message: 'secret details', data: null, error: 'history_forbidden' }, 403)])
  const api = createXboardAdminApi({ getToken: () => token, fetchImpl: mock.fetchImpl })
  await assert.rejects(api.fetchUserHistory(1001), (error: unknown) => {
    assert.ok(error instanceof XboardApiError)
    assert.equal(error.kind, 'forbidden')
    assert.equal(error.status, 403)
    assert.equal(error.code, 'history_forbidden')
    assert.ok(!error.message.includes('secret details'))
    return true
  })
})
