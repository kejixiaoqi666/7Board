import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createXboardAdminApi, XboardApiError, type XboardFetchLike } from '../src/xboard.ts'
import { createXboardSystemApi, EDITABLE_CONFIG_FIELDS } from '../src/xboard-system.ts'

function ok(data: unknown, raw = false) {
  const body = raw ? data : { status: 'success', message: '', data, error: null }
  return new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } })
}
function setup(responses: Response[]) {
  const calls: Array<{ url: string; init: RequestInit }> = []
  let index = 0
  const fetchImpl: XboardFetchLike = async (input, init) => { calls.push({ url: String(input), init: init ?? {} }); return responses[Math.min(index++, responses.length - 1)].clone() }
  const api = createXboardSystemApi(createXboardAdminApi({ adminPath: 'adm', getToken: () => 'fixture', fetchImpl }))
  return { api, calls }
}

test('config fetch keeps scalar and string-list values only', async () => {
  const { api, calls } = setup([ok({ site: { app_name: 'A', force_https: 0, logo: null, nested: { x: 1 } }, safe: { email_whitelist_suffix: ['a.com', 3] } })])
  const groups = await api.fetchConfig('site')
  assert.equal(calls[0].url, '/api/v2/adm/config/fetch?key=site')
  assert.deepEqual(groups, { site: { app_name: 'A', force_https: 0, logo: null }, safe: { email_whitelist_suffix: ['a.com'] } })
  assert.ok(EDITABLE_CONFIG_FIELDS.has('email_password') && !EDITABLE_CONFIG_FIELDS.has('server_token'))
})

test('config save posts JSON and rejects unsafe keys locally', async () => {
  const { api, calls } = setup([ok(true)])
  await api.saveConfig({ app_name: 'X', email_port: 2525 })
  assert.equal(calls[0].url, '/api/v2/adm/config/save')
  assert.deepEqual(JSON.parse(String(calls[0].init.body)), { app_name: 'X', email_port: 2525 })
  await assert.rejects(api.saveConfig({ 'a-b': 1 }), (e: unknown) => e instanceof XboardApiError && e.code === 'config_values_invalid')
  await assert.rejects(api.saveConfig({}), (e: unknown) => e instanceof XboardApiError && e.code === 'config_values_invalid')
  assert.equal(calls.length, 1)
})

test('testSendMail accepts the upstream un-enveloped {data: MailLog}', async () => {
  const { api, calls } = setup([ok({ data: { email: 'a@x.invalid', subject: 'S', template_name: 'db:notify', error: null } }, true)])
  const log = await api.testSendMail()
  assert.equal(calls[0].init.method, 'POST')
  assert.deepEqual(log, { email: 'a@x.invalid', subject: 'S', template_name: 'db:notify', error: null })
})

test('telegram webhook and mail templates', async () => {
  const { api, calls } = setup([
    ok({ success: true, webhook_url: 'https://p/api/v1/guest/telegram/webhook?access_token=ab', webhook_base_url: 'https://p' }),
    ok([{ name: 'verify', label: '邮箱验证码', customized: true, subject: 'S', updated_at: 5 }]),
    ok({ name: 'verify', label: '邮箱验证码', required_vars: ['code'], optional_vars: ['name', 'url'], customized: false, subject: 'S', content: '{{code}}' }),
    ok(true),
  ])
  assert.equal((await api.setTelegramWebhook()).webhook_base_url, 'https://p')
  assert.equal((await api.mailTemplates())[0].customized, true)
  assert.deepEqual((await api.mailTemplate('verify')).required_vars, ['code'])
  assert.equal(calls[2].url, '/api/v2/adm/mail/template/get?name=verify')
  await api.testMailTemplate('verify', 'probe@x.invalid')
  assert.deepEqual(JSON.parse(String(calls[3].init.body)), { name: 'verify', email: 'probe@x.invalid' })
  await assert.rejects(api.mailTemplate('../x'), (e: unknown) => e instanceof XboardApiError && e.code === 'mail_template_invalid')
  await assert.rejects(api.testMailTemplate('verify', 'not-mail'), (e: unknown) => e instanceof XboardApiError && e.code === 'mail_email_invalid')
  await assert.rejects(api.saveMailTemplate({ name: 'verify', subject: ' ', content: 'x' }), (e: unknown) => e instanceof XboardApiError && e.code === 'mail_subject_invalid')
  assert.equal(calls.length, 4)
})
