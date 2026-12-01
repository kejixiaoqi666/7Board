import { test } from 'node:test'
import assert from 'node:assert/strict'
import { missingPlaceholders } from '../src/pages/system/mailTemplateForm.ts'

test('bare and defaulted placeholders both satisfy the required set', () => {
  assert.deepEqual(missingPlaceholders('<p>{{code}}</p>', ['code']), [])
  assert.deepEqual(missingPlaceholders('<p>{{code|123456}}</p>', ['code']), [])
  assert.deepEqual(missingPlaceholders('<p>{{ code | 123456 }}</p>', ['code']), [])
})

test('a truly missing placeholder is reported and never silently accepted', () => {
  assert.deepEqual(missingPlaceholders('<p>{{content}}</p>', ['code']), ['code'])
  assert.deepEqual(missingPlaceholders('<p>{{code</p>', ['code']), ['code'])
  assert.deepEqual(missingPlaceholders('<p>{{codex}}</p>', ['code']), ['code'])
})
