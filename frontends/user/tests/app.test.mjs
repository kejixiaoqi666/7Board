import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { runInNewContext } from 'node:vm'
import { parse, compileScript } from '@vue/compiler-sfc'
import ts from 'typescript'
import * as vue from 'vue'

test('locale changes preserve the reference document language and update the title', async () => {
  const source = readFileSync(new URL('../src/App.vue', import.meta.url), 'utf8')
  const script = compileScript(parse(source).descriptor, { id: 'app-language-test' }).content
  const js = ts.transpileModule(script, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 } }).outputText
  const exports = {}, values = new Map()
  const document = { title: '', documentElement: { lang: 'zh-CN' } }
  const storage = { getItem: key => values.get(key) ?? null, setItem: (key, value) => values.set(key, value), removeItem: key => values.delete(key) }
  const customRequire = name => {
    if (name === 'vue') return { ...vue, onMounted() {}, onBeforeUnmount() {} }
    if (name === 'naive-ui' || name.endsWith('.vue')) return {}
    if (name === './i18n') return { locales: ['zh-CN', 'fa-IR'], copyFor: locale => ({ register: locale === 'fa-IR' ? 'ثبت‌نام' : '注册' }) }
    throw new Error(`Unexpected module ${name}`)
  }
  runInNewContext(js, { exports, require: customRequire, document, localStorage: storage, sessionStorage: storage, URL,
    window: { location: { hash: '#/register', origin: 'http://fixture.invalid' }, matchMedia: () => ({ matches: true }) } })
  const scope = vue.effectScope()
  try {
    const state = scope.run(() => exports.default.setup({}, { expose() {} }))
    assert.equal(state.theme.common.primaryColorHover.toLowerCase(), '#316c72e3')
    assert.equal(state.theme.common.primaryColorPressed.toLowerCase(), '#2b4c59')
    state.changeLocale('fa-IR')
    await vue.nextTick()
    assert.equal(values.get('sevenboard.locale'), 'fa-IR')
    assert.equal(document.title, 'ثبت‌نام | Xboard')
    assert.equal(document.documentElement.lang, 'zh-CN')
    state.changeLocale('unsupported')
    await vue.nextTick()
    assert.equal(state.locale.value, 'fa-IR')
  } finally { scope.stop() }
})
