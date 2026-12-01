#!/usr/bin/env node
/**
 * extract_account_copy.mjs
 *
 * 从 XBoard 主题用户端 umi.js bundle 中静态提取登录页（公开账户）文案字典，
 * 输出 upstream-account-copy.json。纯数据处理脚本，可运行，不参与 build/test/typecheck。
 *
 * 用法：
 *   node extract_account_copy.mjs <bundlePath> <outputJsonPath> [--inspect]
 *
 * 行为：
 *   - 只接受 SHA256 等于固定哈希的 bundle，其他来源一律拒绝。
 *   - 用 frontends/node_modules 的 TypeScript AST 解析 bundle（不 eval、不 JSON.parse 整段）。
 *     识别形如 Object.freeze(Object.defineProperty({__proto__:null,default:{...}},
 *     Symbol.toStringTag,{value:"Module"})) 的 locale 模块，仅提取 key/value 均为静态字符串的条目。
 *   - 固定哈希下必须恰好匹配 8 个 locale 模块；不执行上游代码。
 *   - locale 顺序固定：en-US, fa-IR, ja-JP, ko-KR, ru-RU, vi-VN, zh-CN, zh-TW。
 *   - 输出 JSON：{source_commit, source_sha256, locales:{locale:{中文key:精确value 或 null}}}。
 *     缺失的 key 显式置 null，绝不凭翻译猜测补值；保留 unicode/空白/插值原样。
 *   - 输出文件若已存在且不是本脚本之前生成的格式，拒绝覆盖（除非 --force）。
 */
import { createRequire } from 'node:module'
import { readFileSync, writeFileSync, existsSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createHash } from 'node:crypto'
import { execFileSync } from 'node:child_process'

const HERE = dirname(fileURLToPath(import.meta.url))
const PROJECT_ROOT = resolve(HERE, '..', '..') // tools/acceptance -> 7Board 根
const FRONTENDS_ROOT = join(PROJECT_ROOT, 'frontends')
const requireFromFrontends = createRequire(join(FRONTENDS_ROOT, 'noop.js'))
const ts = requireFromFrontends('typescript')

const PINNED_SHA256 = '0cd89b2dd490ac02752ec759e812fdc96dac650d5ddba80a35d23c02b0db7155'
const PINNED_COMMIT = '4f48e61a2cbc6db5338872b6bdb45ef954ec1256'
const LOCALES = ['en-US', 'fa-IR', 'ja-JP', 'ko-KR', 'ru-RU', 'vi-VN', 'zh-CN', 'zh-TW']

const CORE_TARGET_KEYS = [
  '登录页', '登入', '注册', '忘记密码', '邮箱', '密码', '再次输入密码', '必填', '选填',
  '邮箱验证码', '发送', '邀请码', '邀请码(选填)', '重置密码', '返回登入',
  '请求失败', '请输入邮箱地址', '请输入账号密码', '发送成功',
  '{second}秒后可重新发送', '请同意服务条款', '登出', '已退出登录',
]

// 补充：经 --inspect 确认真实存在于上游的登录页相关 key（密码校验/重置成功/含服务条款整句等），登录后不扩。
const EXTRA_TARGET_KEYS = [
  // 含服务条款整句（含 <a href="{url}"> 模板，上游真实 key）
  '我已阅读并同意 <a target="_blank" href="{url}">服务条款</a>',
  // 密码校验 / 重置成功相关（登录/注册/忘记密码流程内）
  '两次密码输入不同',
  '两次新密码输入不同',
  '新密码',
  '请输入新密码',
  '请确保两次密码输入一致',
  '重置密码成功,正在返回登录',
  // 用户名 + 密码登录提示（本轮新增固定上游 key）
  '请输入用户名和密码',
]

const TARGET_KEYS = [...CORE_TARGET_KEYS, ...EXTRA_TARGET_KEYS]
const MAX_KEYS = 40
if (TARGET_KEYS.length > MAX_KEYS) {
  throw new Error(`target key count ${TARGET_KEYS.length} exceeds max ${MAX_KEYS}`)
}

// ---------- 小工具 ----------

function sha256Hex(filePath) {
  const h = createHash('sha256')
  h.update(readFileSync(filePath))
  return h.digest('hex')
}

function detectCommit(bundlePath) {
  // 只读探测 bundle 所在目录及其祖先目录是否为 git 仓库（最多向上 10 层），不产生任何写入。
  let dir = dirname(bundlePath)
  for (let i = 0; i < 10; i += 1) {
    try {
      const out = execFileSync('git', ['-C', dir, 'rev-parse', 'HEAD'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] })
      const head = out.trim()
      if (/^[0-9a-f]{40}$/.test(head)) return head
    } catch {
      /* 非仓库，继续向上 */
    }
    const parent = resolve(dir, '..')
    if (parent === dir) break
    dir = parent
  }
  return null
}

// ---------- AST 定位 locale 字典模块 ----------

/**
 * 判断 call 是否为形如 Object.defineProperty(OBJ, Symbol.toStringTag, {value:"Module"})
 * 且 OBJ = {__proto__:null, default:{静态字符串字典}} 的调用；是则返回 { start, dict }。
 */
function tryDefinePropertyModule(call) {
  if (!ts.isCallExpression(call) || call.arguments.length < 3) return null
  const callee = call.expression
  const isDefineProperty =
    (ts.isPropertyAccessExpression(callee) && callee.name.text === 'defineProperty') ||
    (ts.isIdentifier(callee) && callee.text === 'defineProperty')
  if (!isDefineProperty) return null

  const obj = call.arguments[0]
  if (!ts.isObjectLiteralExpression(obj)) return null

  const tagArg = call.arguments[1]
  const isToStringTag =
    ts.isPropertyAccessExpression(tagArg) && ts.isIdentifier(tagArg.expression) &&
    tagArg.expression.text === 'Symbol' && tagArg.name.text === 'toStringTag'
  if (!isToStringTag) return null

  // 收集 obj 的具名属性
  let hasProtoNull = false
  let defaultProp = null
  for (const prop of obj.properties) {
    if (!ts.isPropertyAssignment(prop)) continue
    const name = prop.name
    const nameText = ts.isIdentifier(name) ? name.text : ts.isStringLiteral(name) ? name.text : null
    if (nameText === '__proto__' && prop.initializer.kind === ts.SyntaxKind.NullKeyword) hasProtoNull = true
    if (nameText === 'default') defaultProp = prop
  }
  if (!hasProtoNull || !defaultProp) return null
  const dict = defaultProp.initializer
  if (!ts.isObjectLiteralExpression(dict)) return null
  return { start: dict.pos, dict }
}

/** 静态提取 dict 中 key 与 value 均为字符串字面量的条目。返回 { entries, skipped }。 */
function extractStaticEntries(dict) {
  const entries = []
  let skipped = 0
  for (const prop of dict.properties) {
    if (!ts.isPropertyAssignment(prop)) {
      skipped += 1
      continue
    }
    const name = prop.name
    let key = null
    if (ts.isStringLiteral(name) || ts.isIdentifier(name)) key = name.text
    else if (ts.isComputedPropertyName(name) && ts.isStringLiteral(name.expression)) key = name.expression.text
    if (key == null) {
      skipped += 1
      continue
    }
    const init = prop.initializer
    let value = null
    if (ts.isStringLiteral(init) || ts.isNoSubstitutionTemplateLiteral(init)) value = init.text
    if (value == null) {
      skipped += 1
      continue
    }
    entries.push([key, value])
  }
  return { entries, skipped }
}

function collectLocaleDicts(text) {
  const sourceFile = ts.createSourceFile('bundle.js', text, ts.ScriptTarget.Latest, true, ts.ScriptKind.JS)
  const found = []
  const visit = (node) => {
    const d = tryDefinePropertyModule(node)
    if (d) found.push(d)
    ts.forEachChild(node, visit)
  }
  visit(sourceFile)
  found.sort((a, b) => a.start - b.start)
  if (found.length !== LOCALES.length) throw new Error(`Expected exactly ${LOCALES.length} locale modules, found ${found.length}`)
  return { found }
}

// ---------- 主流程 ----------

function printUsage() {
  console.error('usage: node extract_account_copy.mjs <bundlePath> <outputJsonPath> [--inspect]')
}

function runInspect(bundlePath, text) {
  const { found } = collectLocaleDicts(text)
  console.log(`locale module count: ${found.length} (expected ${LOCALES.length})`)
  const union = new Map() // key -> Map(localeIndex -> value)
  for (let i = 0; i < found.length; i += 1) {
    const locale = LOCALES[i] ?? `EXTRA#${i}`
    const { entries, skipped } = extractStaticEntries(found[i].dict)
    console.log(`[${i}] pos=${found[i].start} locale=${locale} entries=${entries.length} skippedNonStatic=${skipped}`)
    for (const [k, v] of entries) {
      if (!union.has(k)) union.set(k, new Map())
      union.get(k).set(i, v)
    }
  }
  const relevant = /(密码|登录|注册|验证|邀请|忘记|邮箱|发送|请求|条款|服务|退出|登出|重置|再次|请输入|账号|记住|返回|确认|欢迎)/
  const keys = [...union.keys()].filter((k) => relevant.test(k)).sort((a, b) => a.codePointAt(0) - b.codePointAt(0) || a.localeCompare(b, 'zh'))
  console.log(`relevant keys: ${keys.length}`)
  for (const k of keys) {
    const enValue = union.get(k).get(0)
    console.log(`  ${JSON.stringify(k)} -> ${JSON.stringify(enValue == null ? '(missing in en-US)' : enValue)}`)
  }
}

function guardOutput(outputPath, inputPath, force) {
  if (!existsSync(outputPath)) return
  if (resolve(outputPath) === resolve(inputPath)) {
    throw new Error(`refusing: output path equals input bundle path: ${outputPath}`)
  }
  let looksLikeOurOutput = false
  try {
    const existing = JSON.parse(readFileSync(outputPath, 'utf8'))
    looksLikeOurOutput = existing.source_sha256 === PINNED_SHA256 && existing.source_commit === PINNED_COMMIT &&
      existing.locales && Object.keys(existing.locales).sort().join(',') === [...LOCALES].sort().join(',')
  } catch { /* Unknown files must not be overwritten. */ }
  if (!looksLikeOurOutput && !force) {
    throw new Error(`refusing to overwrite unknown existing file: ${outputPath} (pass --force to override)`)
  }
}

function main() {
  const argv = process.argv.slice(2)
  const positional = argv.filter((a) => !a.startsWith('--'))
  const inspect = argv.includes('--inspect')
  const force = argv.includes('--force')
  if (positional.length < 1 || (positional.length < 2 && !inspect)) {
    printUsage()
    process.exit(2)
  }
  const bundlePath = resolve(positional[0])
  const outputPath = positional[1] ? resolve(positional[1]) : null

  if (!existsSync(bundlePath) || !readFileSync(bundlePath).length) {
    throw new Error(`bundle not readable: ${bundlePath}`)
  }
  const actual = sha256Hex(bundlePath)
  if (actual !== PINNED_SHA256) {
    throw new Error(`SHA256 mismatch: got ${actual}, expected ${PINNED_SHA256}; refusing non-pinned source`)
  }

  const text = readFileSync(bundlePath, 'utf8')

  if (inspect) {
    runInspect(bundlePath, text)
    return
  }

  if (!outputPath) {
    printUsage()
    process.exit(2)
  }
  guardOutput(outputPath, bundlePath, force)

  const { found } = collectLocaleDicts(text)
  if (found.length < LOCALES.length) {
    console.warn(`WARN: found ${found.length} locale modules, expected ${LOCALES.length}; missing locales will be fully null`)
  }

  const checkoutCommit = detectCommit(bundlePath)
  if (checkoutCommit && checkoutCommit !== PINNED_COMMIT) throw new Error(`Unexpected checkout commit: ${checkoutCommit}`)
  const sourceCommit = PINNED_COMMIT
  const result = { source_commit: sourceCommit, source_sha256: PINNED_SHA256, locales: {} }
  const missingPerLocale = {}
  for (let i = 0; i < LOCALES.length; i += 1) {
    const locale = LOCALES[i]
    const { entries, skipped } = i < found.length ? extractStaticEntries(found[i].dict) : { entries: [], skipped: 0 }
    if (skipped > 0) console.warn(`WARN ${locale}: skipped ${skipped} dynamic (non-static) entry(s) in dict module; skipped entries are not in output`)
    const map = new Map(entries)
    const out = {}
    const missing = []
    for (const key of TARGET_KEYS) {
      if (map.has(key)) out[key] = map.get(key)
      else { out[key] = null; missing.push(key) }
    }
    result.locales[locale] = out
    if (missing.length) missingPerLocale[locale] = missing
  }

  const json = `${JSON.stringify(result, null, 2)}\n`
  writeFileSync(outputPath, json, 'utf8')
  console.log(`wrote ${outputPath} (${Buffer.byteLength(json, 'utf8')} bytes)`)
  console.log(`source_commit: ${sourceCommit ?? '(unknown)'}`)
  console.log(`missing keys per locale:`)
  for (const locale of LOCALES) {
    const m = missingPerLocale[locale]
    console.log(`  ${locale}: ${m && m.length ? m.join(' | ') : '(none)'}`)
  }
}

main()
