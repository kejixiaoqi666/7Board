import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createXboardAdminApi } from '../../packages/admin-api/src/xboard.ts'
import { emptyForm, formFor, patchFor, savePlanForm } from '../src/pages/plans/planForm.ts'

const form = () => ({ ...emptyForm(), name: 'Standard', transfer: '100' })

test('plan form carries force update for existing plans only', () => {
  const patch = patchFor({ ...form(), forceUpdate: true })
  assert.equal(patch.force_update, true)
})

test('force update survives SDK serialization on edit and is omitted on create', async () => {
  const bodies: Record<string, unknown>[] = []
  const api = createXboardAdminApi({
    getToken: () => 'fixture-only',
    fetchImpl: async (_input, init) => {
      bodies.push(JSON.parse(String(init?.body)))
      return new Response(JSON.stringify({ status: 'success', data: true, error: null }))
    },
  })
  const plan = { ...patchFor(form()), id: 7 } as Parameters<typeof formFor>[0]
  await savePlanForm(api, { ...form(), forceUpdate: true }, plan)
  assert.equal(bodies[0].force_update, true, 'SDK must not strip the propagation flag')
  await savePlanForm(api, { ...form(), forceUpdate: true })
  assert.equal('force_update' in bodies[1], false, 'creation must never propagate user entitlements')
  await api.updatePlan(7, { show: true, force_update: true })
  assert.equal('force_update' in bodies[2], false, 'status updates must not propagate entitlements')
  await assert.rejects(api.savePlan({ id: 7, name: 'Standard', transfer_enable: 100, force_update: 'true' as unknown as boolean }))
  assert.equal(bodies.length, 3, 'wrong flag types must be rejected before fetch')
})

test('plan form clears nullable limits and visible prices explicitly', () => {
  const patch = patchFor(form())
  for (const key of ['speed_limit', 'device_limit', 'capacity_limit', 'month_price', 'quarter_price', 'half_year_price', 'year_price']) {
    assert.equal(patch[key as keyof typeof patch], null)
  }
  assert.equal('two_year_price' in patch, false)
  assert.equal('reset_price' in patch, false)
})

test('plan form converts money exactly without rounding excess precision', () => {
  for (const [input, expected] of [['19.9', 1990], ['0.29', 29], ['1.01', 101], ['0', 0], ['10000000000.00', 1_000_000_000_000]] as const) {
    assert.equal(patchFor({ ...form(), month: input }).month_price, expected)
  }
  for (const input of ['1.001', '1e3', '-1', 'Infinity', '10000000000.01']) {
    assert.throws(() => patchFor({ ...form(), month: input }))
  }
})

test('plan form requires positive integer GiB and bounded integer limits', () => {
  for (const transfer of ['', '0', '-1', '1.5', '1e2', '8589934592']) {
    assert.throws(() => patchFor({ ...form(), transfer }))
  }
  for (const [key, value] of [['speed', '1.5'], ['speed', '73786976294839'], ['device', '2147483648'], ['capacity', '2147483648']] as const) {
    assert.throws(() => patchFor({ ...form(), [key]: value }))
  }
  assert.equal(patchFor({ ...form(), speed: '0', device: '0', capacity: '0' }).capacity_limit, 0)
  assert.throws(() => patchFor({ ...form(), name: ' ' }))
})

test('plan form creates without id and edits atomically through plan/save', async () => {
  const calls: Array<{ url: string; body: Record<string, unknown> }> = []
  const api = createXboardAdminApi({
    getToken: () => 'fixture-only',
    fetchImpl: async (input, init) => {
      calls.push({ url: String(input), body: JSON.parse(String(init?.body)) })
      return new Response(JSON.stringify({ status: 'success', message: '', data: true, error: null }))
    },
  })
  await savePlanForm(api, form())
  assert.equal('id' in calls[0].body, false)
  const plan = { ...patchFor(form()), id: 7 } as Parameters<typeof formFor>[0]
  await savePlanForm(api, { ...form(), sell: false, speed: '', month: '' }, plan)
  assert.equal(calls.length, 2)
  assert.equal(calls[1].url, '/api/v2/admin/plan/save')
  assert.equal(calls[1].body.id, 7)
  assert.equal(calls[1].body.sell, false)
  assert.equal(calls[1].body.speed_limit, null)
  assert.equal(calls[1].body.month_price, null)
})

test('plan form does not send invalid input and propagates save failures', async () => {
  let calls = 0
  const api = { savePlan: async () => { calls++; throw new Error('save failed') } }
  await assert.rejects(savePlanForm(api, { ...form(), transfer: '0' }))
  assert.equal(calls, 0)
  await assert.rejects(savePlanForm(api, form()), /save failed/)
  assert.equal(calls, 1)
})
