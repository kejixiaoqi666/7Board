import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createXboardAdminApi, XboardApiError, type XboardFetchLike } from '../src/xboard.ts'
import { createXboardThemeApi, THEME_PACKAGE_MAX_BYTES } from '../src/xboard-theme.ts'

const ok = (data: unknown) => new Response(JSON.stringify({ status: 'success', message: '', data, error: null }), { status: 200, headers: { 'content-type': 'application/json' } })
function setup(responses: Response[]) {
  const calls: Array<{ url: string; init: RequestInit }> = []
  let i = 0
  const fetchImpl: XboardFetchLike = async (input, init) => { calls.push({ url: String(input), init: init ?? {} }); return responses[Math.min(i++, responses.length - 1)].clone() }
  return { api: createXboardThemeApi(createXboardAdminApi({ adminPath: 'adm', getToken: () => 'fixture', fetchImpl })), calls }
}

test('theme list keeps valid fields only', async () => {
  const { api, calls } = setup([ok({ active: 'Xboard', themes: {
    Xboard: { name: 'Xboard', version: '1.0.0', is_system: true, renderable: true, configs: [{ field_name: 'theme_color', field_type: 'select', select_options: { default: '默认' } }, { field_name: 'x', field_type: 'script' }] },
    Mine: { version: '1.1', can_delete: true, package_bytes: 10, package_sha256: 'ab', configs: 'nope' },
  } })])
  const list = await api.list()
  assert.equal(calls[0].url, '/api/v2/adm/theme/getThemes')
  assert.equal(list.themes.length, 2)
  assert.equal(list.themes[0].configs.length, 1)
  assert.deepEqual(list.themes[1].configs, [])
  assert.equal(list.themes[1].can_delete, true)
})

test('config get/save posts JSON and validates names locally', async () => {
  const { api, calls } = setup([ok({ theme_color: 'blue', background_url: null })])
  assert.deepEqual(await api.config('Xboard'), { theme_color: 'blue', background_url: null })
  assert.deepEqual(JSON.parse(String(calls[0].init.body)), { name: 'Xboard' })
  await assert.rejects(api.config('../x'), (e: unknown) => e instanceof XboardApiError && e.code === 'theme_name_invalid')
  await api.saveConfig('Xboard', { theme_color: 'black' })
  assert.deepEqual(JSON.parse(String(calls[1].init.body)), { name: 'Xboard', config: { theme_color: 'black' } })
})

test('upload sends multipart without manual content-type and enforces limits', async () => {
  const { api, calls } = setup([ok(true)])
  await api.upload(new Blob([new Uint8Array([0x50, 0x4b, 3, 4])]), 'mine-1.0.zip')
  assert.equal(calls[0].url, '/api/v2/adm/theme/upload')
  assert.ok(calls[0].init.body instanceof FormData)
  assert.equal((calls[0].init.headers as Record<string, string>)['Content-Type'], undefined)
  await assert.rejects(api.upload(new Blob(['x']), '我的.zip'), (e: unknown) => e instanceof XboardApiError && e.code === 'theme_filename_invalid')
  await assert.rejects(api.upload(new Blob([new Uint8Array(THEME_PACKAGE_MAX_BYTES + 1)]), 'big.zip'), (e: unknown) => e instanceof XboardApiError && e.code === 'theme_package_too_large')
})
