import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { runInNewContext } from 'node:vm'
import { parse } from '@vue/compiler-sfc'

test('actual template limits Enter submission to the upstream fields and modes', () => {
  const template = parse(readFileSync(new URL('../src/AuthPage.vue', import.meta.url), 'utf8')).descriptor.template.ast
  const inputs = new Map()
  let form, button
  function visit(node) {
    if (node.tag === 'NInput') {
      const model = node.props.find(p => p.type === 7 && p.name === 'model')
      inputs.set(model.exp.content, node)
    }
    if (node.tag === 'form') form = node
    if (node.tag === 'NButton' && node.props.some(p => p.name === 'class' && p.value?.content === 'auth-submit')) button = node
    for (const child of node.children ?? []) visit(child)
  }
  visit(template)
  const event = (node, name) => node.props.find(p => p.type === 7 && p.name === 'on' && p.arg?.content === name)
  assert.equal(event(inputs.get('form.email'), 'keydown'), undefined)
  assert.equal(event(inputs.get('form.email_code'), 'keydown'), undefined)
  for (const field of ['password', 'confirm', 'invite_code']) {
    const handler = event(inputs.get(`form.${field}`), 'keydown')
    assert.ok(handler.modifiers.some(m => m.content === 'enter'))
    for (const mode of ['login', 'register', 'forgetpassword']) {
      let called = 0
      runInNewContext(handler.exp.content, { props: { mode }, isReset: mode === 'forgetpassword', submit: () => called++ })
      assert.equal(called, Number(field === 'invite_code' || (field === 'password' ? mode === 'login' : mode === 'forgetpassword')))
    }
  }
  assert.equal(event(form, 'submit').exp?.content ?? '', '')
  assert.ok(event(form, 'submit').modifiers.some(m => m.content === 'prevent'))
  assert.equal(button.props.find(p => p.name === 'attr-type').value.content, 'button')
  assert.equal(event(button, 'click').exp.content, 'submit')
})
