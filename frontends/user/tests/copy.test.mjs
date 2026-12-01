import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { runInNewContext } from 'node:vm'
import ts from 'typescript'

const source = readFileSync(new URL('../src/i18n.ts', import.meta.url), 'utf8')
const upstream = JSON.parse(readFileSync(new URL('../src/upstream-account-copy.json', import.meta.url), 'utf8'))
const exports = {}
runInNewContext(ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022, esModuleInterop: true } }).outputText,
  { exports, require: name => { assert.equal(name, './upstream-account-copy.json'); return upstream } })
const { copyFor, locales, termsPartsFor } = exports
const mapping = {
  signIn: '登入', register: '注册', signUp: '注册', forget: '忘记密码', forgotPassword: '忘记密码',
  email: '邮箱', password: '密码', confirmPassword: '再次输入密码', emailCode: '邮箱验证码', sendCode: '发送',
  inviteCode: '邀请码', required: '必填', optional: '选填', resetPassword: '重置密码', backLogin: '返回登入',
  emailRequired: '请输入邮箱地址', passwordRequired: '请输入账号密码', passwordMismatch: '请确保两次密码输入一致',
  emailSent: '发送成功', resetSuccess: '重置密码成功,正在返回登录', logout: '登出', resendIn: '{second}秒后可重新发送',
  loginFailed: '请求失败', registerFailed: '请求失败', resetFailed: '请求失败', termsRequired: '请同意服务条款',
}
const termsKey = '我已阅读并同意 <a target="_blank" href="{url}">服务条款</a>'

test('all eight locale public-account strings match the pinned upstream dictionary', () => {
  assert.deepEqual([...locales].sort(), Object.keys(upstream.locales).sort())
  assert.equal(upstream.source_commit, '4f48e61a2cbc6db5338872b6bdb45ef954ec1256')
  assert.equal(upstream.source_sha256, '0cd89b2dd490ac02752ec759e812fdc96dac650d5ddba80a35d23c02b0db7155')
  for (const locale of locales) {
    const copy = copyFor(locale)
    for (const [key, upstreamKey] of Object.entries(mapping)) {
      assert.equal(copy[key], upstream.locales[locale][upstreamKey], `${locale}.${key}`)
    }
    assert.equal(copy.login, '登录页', 'Missing upstream route-title key stays literal')
    assert.equal(upstream.locales[locale]['请输入用户名和密码'], null)
    assert.equal(copy.loginRequired, '请输入用户名和密码', 'Missing login warning stays literal')
    assert.equal(copy.resendIn.split('{second}').length, 2)
  }
})

test('terms preserve text ordering and whitespace without injecting markup', () => {
  for (const locale of locales) {
    const original = upstream.locales[locale][termsKey]
    const parts = termsPartsFor(locale)
    for (const text of [parts.before, parts.link, parts.after]) {
      assert.equal(typeof text, 'string')
      assert.ok(!/[<>]/.test(text))
      assert.ok(!text.includes('{url}'))
    }
    assert.equal(parts.before + parts.link + parts.after, original.replace(/<a\b[^>]*>/, '').replace('</a>', ''))
  }
  assert.equal(termsPartsFor('ja-JP').before, '')
  assert.ok(termsPartsFor('fa-IR').after.length > 0)
})

test('every locale provides the same complete nonempty own-message keys', () => {
  const fields = ['loading', 'retry', 'configError', 'unknownRoute', 'dashboard', 'dashboardBoundary', 'passwordLength',
    'codeRequired', 'codeInvalid', 'inviteRequired', 'captchaBlocked', 'externalPending']
  const keys = Object.keys(copyFor('zh-CN')).sort()
  for (const locale of locales) {
    assert.deepEqual(Object.keys(copyFor(locale)).sort(), keys)
    for (const key of fields) {
      const value = copyFor(locale)[key]
      assert.equal(typeof value, 'string', `${locale}.${key}`)
      assert.ok(value.trim().length > 0, `${locale}.${key}`)
      if (!['zh-CN', 'zh-TW', 'ja-JP'].includes(locale)) assert.ok(!/[\u3400-\u9fff]/.test(value), `${locale}.${key} unexpectedly contains Chinese fallback`)
    }
  }
})
