import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { runInNewContext } from 'node:vm'
import { parse, compileScript } from '@vue/compiler-sfc'
import ts from 'typescript'
import * as vue from 'vue'

function setupProgress() {
  const source = readFileSync(new URL('../src/RouteProgress.vue', import.meta.url), 'utf8')
  const compiled = compileScript(parse(source).descriptor, { id: 'route-progress-test' }).content
  const js = ts.transpileModule(compiled, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 } }).outputText
  const exports = {}, timers = new Map(), calls = []
  let clock = 0, nextId = 0, navigate, unmount
  const customRequire = name => {
    if (name === 'vue') return { ...vue, watch: (_source, callback, options) => { navigate = callback; if (options.immediate) callback() }, onBeforeUnmount: fn => { unmount = fn } }
    if (name === 'naive-ui') return { useLoadingBar: () => ({ start: () => calls.push(['start', clock]), finish: () => calls.push(['finish', clock]) }) }
    throw new Error(`Unexpected module: ${name}`)
  }
  runInNewContext(js, { exports, require: customRequire,
    setTimeout: (fn, delay) => { const id = ++nextId; timers.set(id, { fn, due: clock + delay }); return id },
    clearTimeout: id => timers.delete(id) })
  exports.default.setup({ hash: '#/login' }, { expose() {} })
  return { calls, timers, navigate: () => navigate(), unmount: () => unmount(),
    advance(ms) { clock += ms; for (const [id, timer] of timers) if (timer.due <= clock) { timers.delete(id); timer.fn() } } }
}

test('initial navigation starts immediately and finishes after 200ms', () => {
  const progress = setupProgress()
  assert.deepEqual(progress.calls, [['start', 0]])
  progress.advance(199)
  assert.equal(progress.calls.length, 1)
  progress.advance(1)
  assert.deepEqual(progress.calls, [['start', 0], ['finish', 200]])
  assert.equal(progress.timers.size, 0)
})

test('rapid navigation cancels the older completion timer', () => {
  const progress = setupProgress()
  progress.advance(150)
  progress.navigate()
  progress.advance(50)
  assert.deepEqual(progress.calls, [['start', 0], ['start', 150]])
  assert.equal(progress.timers.size, 1)
  progress.advance(150)
  assert.deepEqual(progress.calls, [['start', 0], ['start', 150], ['finish', 350]])
})

test('unmount clears the pending timer and closes the loading bar', () => {
  const progress = setupProgress()
  progress.advance(50)
  progress.unmount()
  assert.equal(progress.timers.size, 0)
  progress.advance(1000)
  assert.deepEqual(progress.calls, [['start', 0], ['finish', 50]])
})
