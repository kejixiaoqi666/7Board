import test from 'node:test'
import assert from 'node:assert/strict'

async function sdk() {
  const module = await import('../src/xboard-plugin.ts').catch(() => null)
  assert.ok(module, 'plugin SDK must exist')
  return module
}

test('plugin SDK parses authoritative state and dispatches scoped operations', async () => {
  const { createXboardPluginApi } = await sdk()
  const calls: Array<{ path: string, options: any }> = []
  const api = createXboardPluginApi({ requestJson: async (path: string, options: any) => {
    calls.push({ path, options })
    if (path.startsWith('plugin/getPlugins')) return [{ code: 'epay', name: 'EPay', type: 'payment', version: '1.0.0', is_installed: true, is_enabled: false, runtime: true, is_protected: true, can_be_deleted: false, need_upgrade: false, config: {} }]
    if (path.startsWith('plugin/config') && options?.method !== 'POST') return { help_text: { type: 'text', label: '帮助', value: '内容', options: [] } }
    return true
  } })
  const rows = await api.list('payment')
  assert.equal(rows[0].code, 'epay')
  assert.equal(rows[0].is_enabled, false)
  assert.equal(calls[0].path, 'plugin/getPlugins?type=payment')
  await api.action('disable', 'epay')
  assert.equal(calls.at(-1)?.path, 'plugin/disable')
  assert.deepEqual(calls.at(-1)?.options.body, { code: 'epay' })
  const config = await api.config('telegram')
  assert.equal(config.help_text.value, '内容')
  await api.saveConfig('telegram', { help_text: 'new' })
  assert.deepEqual(calls.at(-1)?.options.body, { code: 'telegram', config: { help_text: 'new' } })
})

test('plugin SDK rejects malformed payload and invalid code before write', async () => {
  const { createXboardPluginApi, parsePluginList } = await sdk()
  assert.throws(() => parsePluginList({ invalid: true }))
  let writes = 0
  const api = createXboardPluginApi({ requestJson: async () => { writes++; return true } })
  await assert.rejects(async () => api.action('enable', '../wrong'))
  assert.equal(writes, 0)
})
