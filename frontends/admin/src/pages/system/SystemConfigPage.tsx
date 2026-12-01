import { useCallback, useEffect, useMemo, useState } from 'react'
import { createXboardSystemApi, EDITABLE_CONFIG_FIELDS, type XboardAdminApi, type XboardConfigGroups, type XboardConfigValue } from '@sevenboard/admin-api'
import { apiErrorText } from '../shared'
import { MailTemplatesPanel } from './MailTemplatesPanel'
import { SystemStatusPanel } from './SystemStatusPanel'

const err = (e: unknown) => apiErrorText(e, '系统配置', 'settings.manage')
const GROUPS: Array<[string, string]> = [['site', '站点'], ['safe', '安全'], ['subscribe', '订阅'], ['invite', '邀请与佣金'], ['frontend', '前端主题'], ['server', '节点通信'], ['email', '邮件'], ['telegram', 'Telegram'], ['app', '客户端'], ['subscribe_template', '订阅模板']]
const LABELS: Record<string, string> = {
  app_name: '站点名称', app_description: '站点描述', app_url: '站点网址', logo: 'Logo 地址', tos_url: '用户条款地址', stop_register: '停止新用户注册', ticket_must_wait_reply: '工单需等待回复后再提交',
  force_https: '强制 HTTPS', subscribe_url: '订阅地址', try_out_plan_id: '注册试用套餐', try_out_hour: '试用时长(小时)', currency: '货币单位', currency_symbol: '货币符号',
  email_verify: '注册邮箱验证', secure_path: '后台路径', safe_mode_enable: '安全模式', email_whitelist_enable: '邮箱后缀白名单', email_whitelist_suffix: '白名单后缀', captcha_enable: '人机验证',
  invite_force: '强制邀请注册', invite_commission: '邀请佣金比例(%)', invite_gen_limit: '邀请码生成上限', invite_never_expire: '邀请码永不失效', commission_first_time_enable: '仅首单返佣', commission_auto_check_enable: '佣金自动确认',
  withdraw_close_enable: '关闭提现', commission_distribution_enable: '三级分销', commission_distribution_l1: '一级分销比例(%)', commission_distribution_l2: '二级分销比例(%)', commission_distribution_l3: '三级分销比例(%)',
  commission_withdraw_limit: '提现门槛', commission_withdraw_method: '提现方式', frontend_theme: '主题', frontend_theme_color: '主题色', frontend_background_url: '背景图地址', frontend_theme_sidebar: '侧栏风格', frontend_theme_header: '顶栏风格',
  email_host: 'SMTP 服务器', email_port: 'SMTP 端口', email_username: 'SMTP 用户名', email_password: 'SMTP 密码引用', email_encryption: '加密方式', email_from_address: '发件地址', remind_mail_enable: '到期/流量提醒邮件',
  telegram_bot_enable: '启用 Bot', telegram_bot_token: 'Bot Token 引用', telegram_webhook_url: 'Webhook 地址', telegram_discuss_link: '群组链接',
}
const HINTS: Record<string, string> = {
  email_password: '只接受 env:SEVENBOARD_* 或 file:/绝对路径 引用，不保存明文密码。', telegram_bot_token: '只接受 env:SEVENBOARD_* 或 file:/绝对路径 引用。',
  email_encryption: 'ssl = 直接 TLS，tls = STARTTLS；留空仅允许本机 SMTP。', telegram_webhook_url: '留空时使用站点网址；必须为 https。', secure_path: '修改后需重启服务生效。',
  frontend_theme_color: 'default / blue / black / darkblue（与主题配置页同一设置）',
}
type Draft = Record<string, string | boolean>
// 服务端以 0/1 整数存放的开关；界面按开关展示，保存时仍回写 0/1。
const FLAG_FIELDS: ReadonlySet<string> = new Set(['stop_register'])
const isFlag = (key: string, v: XboardConfigValue) => typeof v === 'boolean' || FLAG_FIELDS.has(key)
const toDraft = (key: string, v: XboardConfigValue): string | boolean => (isFlag(key, v) ? v === true || (typeof v === 'number' && v !== 0) : v === null ? '' : Array.isArray(v) ? v.join(', ') : String(v))
const NUMBER_RANGE: Record<string, [number, number]> = {
  email_port: [1, 65535], invite_commission: [0, 100], invite_gen_limit: [0, 1000], commission_withdraw_limit: [0, 1000000],
  commission_distribution_l1: [0, 100], commission_distribution_l2: [0, 100], commission_distribution_l3: [0, 100],
}
// 这些字段允许清空（落库为 null）；其余文本字段清空时回写空串。
const NULLABLE_FIELDS: ReadonlySet<string> = new Set(['logo', 'app_url', 'tos_url', 'frontend_background_url', 'commission_distribution_l1', 'commission_distribution_l2', 'commission_distribution_l3',
  'email_host', 'email_port', 'email_username', 'email_password', 'email_encryption', 'email_from_address', 'telegram_bot_token', 'telegram_webhook_url'])
const isHttpUrl = (text: string, httpsOnly = false) => { try { const u = new URL(text); return (u.protocol === 'https:' || (!httpsOnly && u.protocol === 'http:')) && u.hostname !== '' } catch { return false } }
const isSecretRef = (text: string) => /^env:SEVENBOARD_[A-Z0-9_]{0,85}$/.test(text) || (/^file:\//.test(text) && text.length <= 512)
// 与后端 validate 同口径的前置校验，用于指出具体是哪一项不合规（服务端 422 不区分字段）。
function fieldProblem(key: string, text: string): string | null {
  const label = LABELS[key] ?? key
  if (key === 'app_name' && text === '') return `「${label}」不能为空。`
  if (text === '') return key === 'secure_path' ? `「${label}」不能为空。` : null
  if (text.length > 4096) return `「${label}」过长。`
  if (['logo', 'app_url', 'tos_url', 'frontend_background_url'].includes(key) && !isHttpUrl(text)) return `「${label}」必须是 http:// 或 https:// 开头的有效地址。`
  if (key === 'telegram_webhook_url' && !isHttpUrl(text, true)) return `「${label}」必须是 https:// 开头的有效地址。`
  if ((key === 'email_password' || key === 'telegram_bot_token') && !isSecretRef(text)) return `「${label}」只接受 env:SEVENBOARD_* 或 file:/绝对路径 引用，不能填写明文。`
  if (key === 'email_host' && !/^[A-Za-z0-9.:[\]-]{1,253}$/.test(text)) return `「${label}」只能包含字母、数字、点、中划线和冒号。`
  if (key === 'email_from_address' && (!text.includes('@') || /[\s<>]/.test(text))) return `「${label}」必须是不含空格和尖括号的邮箱地址。`
  if (key === 'secure_path' && text !== 'admin' && (text.length < 8 || text.length > 64)) return `「${label}」长度需为 8 至 64 位。`
  if (key === 'secure_path' && (!/^[A-Za-z0-9_-]+$/.test(text) || ['api', 'theme', 'user', 'healthz', 'readyz', 'ws', 's'].includes(text))) return `「${label}」只能为字母、数字、下划线或连字符，且不能使用保留词。`
  if (key === 'frontend_theme_color' && !['default', 'blue', 'black', 'darkblue'].includes(text)) return `「${label}」只能是 default、blue、black 或 darkblue。`
  return null
}
const FIELD_ORDER = new Map(Object.keys(LABELS).map((key, index) => [key, index]))
const byLabelOrder = ([a]: [string, XboardConfigValue], [b]: [string, XboardConfigValue]) => (FIELD_ORDER.get(a) ?? 999) - (FIELD_ORDER.get(b) ?? 999) || a.localeCompare(b)

export function SystemConfigPage({ api }: { api: XboardAdminApi }) {
  const system = useMemo(() => createXboardSystemApi(api), [api])
  const [tab, setTab] = useState('site')
  const [config, setConfig] = useState<XboardConfigGroups | null>(null)
  const [draft, setDraft] = useState<Draft>({})
  const [phase, setPhase] = useState<'loading' | 'ready' | 'error'>('loading')
  const [error, setError] = useState<unknown>(null)
  const [busy, setBusy] = useState<string | null>(null)
  const [notice, setNotice] = useState<{ tone: 'ok' | 'error'; text: string } | null>(null)

  const load = useCallback(async () => {
    setPhase('loading'); setError(null)
    try {
      const groups = await system.fetchConfig()
      setConfig(groups)
      setDraft(Object.fromEntries(Object.values(groups).flatMap((g) => Object.entries(g).map(([k, v]) => [k, toDraft(k, v)]))))
      setPhase('ready')
    } catch (cause) { setError(cause); setPhase('error') }
  }, [system])
  useEffect(() => { void load() }, [load])

  const group = config?.[tab] ?? {}
  const changed = Object.entries(group).filter(([k, v]) => EDITABLE_CONFIG_FIELDS.has(k) && draft[k] !== toDraft(k, v))
  const save = async () => {
    const values: Record<string, XboardConfigValue> = {}
    for (const [key, original] of changed) {
      const value = draft[key]
      if (typeof original === 'boolean') values[key] = value === true
      else if (FLAG_FIELDS.has(key)) values[key] = value === true ? 1 : 0
      else if (Array.isArray(original)) values[key] = String(value).split(/[,，]/).map((s) => s.trim()).filter(Boolean)
      else if (typeof original === 'number' || key in NUMBER_RANGE) {
        const text = String(value).trim()
        if (text === '') values[key] = null
        else {
          const n = Number(text)
          const [min, max] = NUMBER_RANGE[key] ?? [-Infinity, Infinity]
          if (!Number.isFinite(n)) { setNotice({ tone: 'error', text: `「${LABELS[key] ?? key}」必须是数字。` }); return }
          if (!Number.isInteger(n) || n < min || n > max) { setNotice({ tone: 'error', text: `「${LABELS[key] ?? key}」必须是 ${Number.isFinite(min) ? min : '整数'}${Number.isFinite(max) ? ` 至 ${max}` : ''} 之间的整数。` }); return }
          values[key] = n
        }
      } else {
        const text = String(value).trim()
        const problem = fieldProblem(key, text)
        if (problem) { setNotice({ tone: 'error', text: problem }); return }
        values[key] = text === '' && NULLABLE_FIELDS.has(key) ? null : text
      }
    }
    const share = (key: string) => { const n = key in values ? values[key] : (config?.invite ?? {})[key]; return typeof n === 'number' ? n : 0 }
    if (['commission_distribution_l1', 'commission_distribution_l2', 'commission_distribution_l3'].reduce((sum, key) => sum + share(key), 0) > 100) { setNotice({ tone: 'error', text: '一至三级分销比例合计不能超过 100%。' }); return }
    setBusy('save'); setNotice(null)
    try { await system.saveConfig(values); setNotice({ tone: 'ok', text: `已保存 ${changed.length} 项设置。` }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const testMail = async () => {
    setBusy('mail'); setNotice(null)
    try {
      const log = await system.testSendMail()
      setNotice(log.error ? { tone: 'error', text: `测试邮件发送到 ${log.email} 失败：${log.error}` } : { tone: 'ok', text: `测试邮件已发送到 ${log.email}（模板 ${log.template_name}）。` })
    } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const webhook = async () => {
    if (!window.confirm('将调用 Telegram Bot API 为当前 Bot 设置 Webhook，覆盖已有设置。继续？')) return
    setBusy('tg'); setNotice(null)
    try { const r = await system.setTelegramWebhook(); setNotice({ tone: 'ok', text: `Webhook 已设置：${r.webhook_base_url}/api/v1/guest/telegram/webhook` }) } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }

  return <div className="xb-content-page">
    <div className="xb-page-title-row"><div><h2>系统配置</h2><p>站点、安全、邀请、邮件与 Telegram 设置。灰色字段尚无 7Board 运行时消费者，只展示默认值。</p></div><div className="xb-users-head-actions"><span className="xb-permission-badge">settings.manage</span></div></div>
    <div className="xb-sys-tabs" role="tablist">{[...GROUPS, ['mail_template', '邮件模板'] as [string, string], ['status', '系统状态'] as [string, string]].map(([key, label]) => <button key={key} type="button" role="tab" aria-selected={tab === key} className={tab === key ? 'is-active' : ''} onClick={() => { setTab(key); setNotice(null) }}>{label}</button>)}</div>
    {notice ? <div className={notice.tone === 'ok' ? 'xb-action-notice' : 'xb-editor-error'} role={notice.tone === 'ok' ? 'status' : 'alert'}>{notice.text}</div> : null}
    {tab === 'status' ? <SystemStatusPanel api={api} /> : tab === 'mail_template' ? <MailTemplatesPanel system={system} /> : <>
      {phase === 'error' ? <div className="xb-users-error" role="alert"><strong>无法加载系统配置</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
      {phase === 'loading' && !config ? <div className="xb-users-state" role="status">正在加载系统配置…</div> : null}
      {config && phase !== 'error' ? <section className="xb-users-table-card xb-sys-form">
        {Object.keys(group).length === 0 ? <div className="xb-users-state">该分组暂无配置项。</div> : Object.entries(group).sort(byLabelOrder).map(([key, original]) => {
          const editable = EDITABLE_CONFIG_FIELDS.has(key)
          const value = draft[key]
          return <label key={key} className={`xb-sys-row ${editable ? '' : 'is-readonly'}`}><span className="xb-sys-label">{LABELS[key] ?? key}<code>{key}</code></span>
            <span className="xb-sys-input">{isFlag(key, original)
              ? <input type="checkbox" checked={value === true} disabled={!editable} onChange={(e) => setDraft({ ...draft, [key]: e.target.checked })} />
              : key === 'email_encryption' ? <select value={String(value ?? '')} disabled={!editable} onChange={(e) => setDraft({ ...draft, [key]: e.target.value })}><option value="">不加密（仅本机）</option><option value="ssl">SSL</option><option value="tls">STARTTLS</option></select>
                : <input value={String(value ?? '')} disabled={!editable} type={key === 'email_password' || key === 'telegram_bot_token' ? 'password' : 'text'} autoComplete="off" onChange={(e) => setDraft({ ...draft, [key]: e.target.value })} />}
              {editable ? (HINTS[key] ? <small className="xb-field-hint">{HINTS[key]}</small> : null) : <small className="xb-field-hint">尚无运行时支持，仅展示默认值</small>}</span></label>
        })}
        <div className="xb-user-form-foot"><span>{changed.length ? `${changed.length} 项待保存；保存写入审计日志（仅记录字段名）。` : '没有未保存的修改。'}</span><div>
          {tab === 'email' ? <button type="button" className="xb-user-secondary" onClick={() => void testMail()} disabled={busy !== null || changed.length > 0} title={changed.length ? '请先保存修改' : undefined}>{busy === 'mail' ? '发送中…' : '发送测试邮件'}</button> : null}
          {tab === 'telegram' ? <button type="button" className="xb-user-secondary" onClick={() => void webhook()} disabled={busy !== null || changed.length > 0} title={changed.length ? '请先保存修改' : undefined}>{busy === 'tg' ? '设置中…' : '设置 Webhook'}</button> : null}
          <button type="button" className="xb-user-secondary" onClick={() => void load()} disabled={busy !== null || changed.length === 0}>放弃修改</button>
          <button type="button" className="xb-primary-button" onClick={() => void save()} disabled={busy !== null || changed.length === 0}>{busy === 'save' ? '保存中…' : '保存'}</button></div></div>
      </section> : null}
    </>}
  </div>
}
