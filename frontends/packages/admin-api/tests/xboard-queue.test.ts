import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createXboardAdminApi, XboardApiError, type XboardFetchLike } from '../src/xboard.ts'
import { createXboardQueueApi } from '../src/xboard-queue.ts'

const res = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })
const ok = (data: unknown) => res({ status: 'success', message: '', data, error: null })
function setup(responses: Response[]) {
  const calls: string[] = []
  let i = 0
  const fetchImpl: XboardFetchLike = async (input) => { calls.push(String(input)); return responses[Math.min(i++, responses.length - 1)].clone() }
  return { api: createXboardQueueApi(createXboardAdminApi({ adminPath: 'adm', getToken: () => 'fixture', fetchImpl })), calls }
}

test('system status parses honest no-worker state', async () => {
  const { api, calls } = setup([ok({ schedule: false, horizon: false, schedule_last_runtime: null, database: true, schema_version: 18, expected_schema_version: 18, build_id: 'b', started_at: 1, uptime_seconds: 5 })])
  const s = await api.systemStatus()
  assert.equal(calls[0], '/api/v2/adm/system/getSystemStatus')
  assert.equal(s.horizon, false); assert.equal(s.schedule_last_runtime, null); assert.equal(s.schema_version, 18)
})

test('queue stats keeps numeric wait entries only and rejects bad shape', async () => {
  const { api } = setup([ok({ failedJobs: 2, jobsPerMinute: 1, processes: 0, recentJobs: 4, status: false, wait: { 'postgres:mail': 30, bad: 'x' }, periods: { failedJobs: 10080, recentJobs: 60 } }), ok({ nope: 1 })])
  const s = await api.queueStats()
  assert.deepEqual(s.wait, { 'postgres:mail': 30 }); assert.equal(s.periods.recentJobs, 60)
  await assert.rejects(api.queueStats(), (e: unknown) => e instanceof XboardApiError && e.code === 'invalid_queue_stats')
})

test('workload, masters and failed jobs page (raw body, clamped params)', async () => {
  const { api, calls } = setup([
    ok([{ name: 'mail', length: 1, wait: 3, processes: 0 }]),
    ok([{ name: 'host', pid: 42, status: 'running', build_id: 'b', started_at: 1 }]),
    res({ data: [{ id: 'u1', name: 'mail', queue: 'mail', connection: 'postgres', attempts: 3, exception: 'smtp refused', failed_at: 9 }], total: 1, current: 1, page_size: 10 }),
  ])
  assert.deepEqual(await api.queueWorkload(), [{ name: 'mail', length: 1, wait: 3, processes: 0 }])
  assert.equal((await api.queueMasters())[0].pid, 42)
  const page = await api.failedJobs(0, 500)
  assert.equal(calls[2], '/api/v2/adm/system/getHorizonFailedJobs?current=1&page_size=100')
  assert.equal(page.total, 1); assert.equal(page.data[0].exception, 'smtp refused')
})

test('forbidden maps to forbidden kind', async () => {
  const { api } = setup([res({ status: 'fail', message: 'x', data: null, error: 'forbidden' }, 403)])
  await assert.rejects(api.queueStats(), (e: unknown) => e instanceof XboardApiError && e.kind === 'forbidden')
})
