import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createXboardAdminApi, XboardApiError, type XboardFetchLike } from '../src/xboard.ts'
import { createXboardContentApi } from '../src/xboard-content.ts'

function ok(data: unknown) {
  return new Response(JSON.stringify({ status: 'success', message: '', data, error: null }), { status: 200, headers: { 'content-type': 'application/json' } })
}
function setup(responses: Response[]) {
  const calls: Array<{ url: string; init: RequestInit }> = []
  let index = 0
  const fetchImpl: XboardFetchLike = async (input, init) => { calls.push({ url: String(input), init: init ?? {} }); return responses[Math.min(index++, responses.length - 1)].clone() }
  const api = createXboardContentApi(createXboardAdminApi({ adminPath: 'adm', getToken: () => 'fixture', fetchImpl }))
  return { api, calls }
}

test('notice list is parsed with bounded fields', async () => {
  const { api, calls } = setup([ok([{ id: 3, title: 'T', content: 'C', img_url: '', tags: ['a', 1], show: true, sort: 2, created_at: 1, updated_at: 2, extra: 'drop' }])])
  const rows = await api.fetchNotices()
  assert.deepEqual(rows, [{ id: 3, title: 'T', content: 'C', img_url: null, tags: ['a'], show: true, sort: 2, created_at: 1, updated_at: 2 }])
  assert.equal(calls[0].url, '/api/v2/adm/notice/fetch')
})

test('notice save posts whitelisted JSON and trims tags', async () => {
  const { api, calls } = setup([ok(true)])
  await api.saveNotice({ id: 4, title: 'T', content: 'C', img_url: ' https://x.invalid/a.png ', tags: [' a ', '', 'b'], show: false })
  assert.equal(calls[0].url, '/api/v2/adm/notice/save')
  assert.deepEqual(JSON.parse(String(calls[0].init.body)), { title: 'T', content: 'C', id: 4, img_url: 'https://x.invalid/a.png', tags: ['a', 'b'], show: false })
})

test('local validation rejects before any request', async () => {
  const { api, calls } = setup([ok(true)])
  await assert.rejects(api.saveNotice({ title: ' ', content: 'C' }), (e: unknown) => e instanceof XboardApiError && e.code === 'notice_title_invalid')
  await assert.rejects(api.sortNotices([1, 1]), (e: unknown) => e instanceof XboardApiError && e.code === 'notice_sort_invalid')
  await assert.rejects(api.dropKnowledge(0), (e: unknown) => e instanceof XboardApiError && e.code === 'knowledge_id_invalid')
  assert.equal(calls.length, 0)
})

test('knowledge detail, categories and invalid shapes', async () => {
  const { api, calls } = setup([
    ok({ id: 9, title: 'K', category: 'FAQ', show: false, updated_at: 5, language: 'zh-CN', body: '# x', sort: 1, created_at: 4 }),
    ok(['FAQ', 3, '入门']),
    ok({ not: 'a list' }),
  ])
  const detail = await api.knowledgeDetail(9)
  assert.equal(detail.body, '# x')
  assert.equal(calls[0].url, '/api/v2/adm/knowledge/fetch?id=9')
  assert.deepEqual(await api.knowledgeCategories(), ['FAQ', '入门'])
  await assert.rejects(api.fetchKnowledge(), (e: unknown) => e instanceof XboardApiError && e.kind === 'invalid_response')
})
