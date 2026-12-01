import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { XboardApiError, type XboardMailTemplate, type XboardMailTemplateRow, type XboardSystemApi } from '@sevenboard/admin-api'
import { apiErrorText, unixTime } from '../shared'
import { missingPlaceholders } from './mailTemplateForm'

const err = (e: unknown) => apiErrorText(e, '邮件模板', 'settings.manage')
// 测试发送：422 表示邮件配置不可用（未配置、密码引用无法解析、非本机地址未加密），500 表示 SMTP 传输失败。
const testError = (e: unknown) => {
  if (e instanceof XboardApiError && e.status === 422) return '测试邮件未发送：请先在「邮件」分组配置 SMTP 服务器；密码引用必须能被解析，非本机地址需选择 SSL 或 STARTTLS。'
  if (e instanceof XboardApiError && e.status === 500) return '测试邮件发送失败：无法连接 SMTP 服务器，或服务器拒绝了邮件。请检查服务器地址、端口、账号与收件地址。'
  return err(e)
}

export function MailTemplatesPanel({ system }: { system: XboardSystemApi }) {
  const [rows, setRows] = useState<XboardMailTemplateRow[] | null>(null)
  const [phase, setPhase] = useState<'loading' | 'ready' | 'error'>('loading')
  const [error, setError] = useState<unknown>(null)
  const [editing, setEditing] = useState<XboardMailTemplate | null>(null)
  const [busy, setBusy] = useState<string | null>(null)
  const [notice, setNotice] = useState<{ tone: 'ok' | 'error'; text: string } | null>(null)
  const [formError, setFormError] = useState<string | null>(null)
  const [testEmail, setTestEmail] = useState('')

  const load = useCallback(async () => {
    setPhase('loading'); setError(null)
    try { setRows(await system.mailTemplates()); setPhase('ready') } catch (cause) { setError(cause); setPhase('error') }
  }, [system])
  useEffect(() => { void load() }, [load])

  const open = async (name: string) => {
    setBusy(name); setNotice(null); setFormError(null)
    try { setEditing(await system.mailTemplate(name)) } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const reset = async (row: XboardMailTemplateRow) => {
    if (!window.confirm(`确认将「${row.label}」恢复为默认模板？自定义内容会被删除。`)) return
    setBusy(row.name); setNotice(null)
    try { await system.resetMailTemplate(row.name); setNotice({ tone: 'ok', text: `「${row.label}」已恢复默认。` }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const test = async (row: XboardMailTemplateRow) => {
    setBusy(row.name); setNotice(null)
    try { await system.testMailTemplate(row.name, testEmail.trim() || undefined); setNotice({ tone: 'ok', text: `「${row.label}」测试邮件已发送${testEmail.trim() ? `到 ${testEmail.trim()}` : '到当前管理员邮箱'}。` }) } catch (cause) { setNotice({ tone: 'error', text: testError(cause) }) } finally { setBusy(null) }
  }
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!editing) return
    const missing = missingPlaceholders(editing.content, editing.required_vars)
    if (missing.length) { setFormError(`缺少必要占位符：${missing.map((v) => `{{${v}}}`).join('、')}`); return }
    setBusy('save'); setFormError(null)
    try { await system.saveMailTemplate(editing); setEditing(null); setNotice({ tone: 'ok', text: '模板已保存。' }); await load() } catch (cause) { setFormError(err(cause)) } finally { setBusy(null) }
  }

  return <>
    {notice ? <div className={notice.tone === 'ok' ? 'xb-action-notice' : 'xb-editor-error'} role={notice.tone === 'ok' ? 'status' : 'alert'}>{notice.text}</div> : null}
    {phase === 'error' ? <div className="xb-users-error" role="alert"><strong>无法加载邮件模板</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
    {phase === 'loading' && !rows ? <div className="xb-users-state" role="status">正在加载邮件模板…</div> : null}
    {rows && phase !== 'error' ? <section className="xb-users-table-card">
      <div className="xb-content-group"><label className="xb-sys-inline">测试收件地址<input type="email" value={testEmail} placeholder="留空发送到当前管理员邮箱" onChange={(e) => setTestEmail(e.target.value)} /></label></div>
      <ul className="xb-content-list">{rows.map((row) => <li key={row.name}>
        <div className="xb-content-main"><div className="xb-content-title"><span className={`xb-content-dot ${row.customized ? 'is-on' : ''}`} aria-hidden="true" /><strong>{row.label}</strong><span className="xb-content-tag">{row.name}</span><span className="xb-content-tag">{row.customized ? '已自定义' : '默认模板'}</span></div>
          <small>{row.customized ? `主题：${row.subject ?? ''} · 更新于 ${unixTime(row.updated_at)}` : '使用内置默认模板'}</small></div>
        <div className="xb-user-actions"><button type="button" onClick={() => void open(row.name)} disabled={busy !== null}>编辑</button><button type="button" onClick={() => void test(row)} disabled={busy !== null}>{busy === row.name ? '处理中…' : '发送测试'}</button><button type="button" onClick={() => void reset(row)} disabled={busy !== null || !row.customized}>恢复默认</button></div>
      </li>)}</ul>
    </section> : null}
    {editing ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(e) => { if (e.target === e.currentTarget && busy !== 'save') setEditing(null) }}><section className="xb-user-modal xb-modal-wide" role="dialog" aria-modal="true" aria-labelledby="mail-tpl-title">
      <div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">{editing.name}</span><h3 id="mail-tpl-title">编辑「{editing.label}」</h3></div><button type="button" className="xb-modal-close" onClick={() => setEditing(null)} aria-label="关闭" disabled={busy === 'save'}>×</button></div>
      <form className="xb-user-form" onSubmit={(e) => void submit(e)}><div className="xb-user-form-body">
        <p className="xb-field-hint">必需占位符：{editing.required_vars.length ? editing.required_vars.map((v) => `{{${v}}}`).join('、') : '无'}；可选：{editing.optional_vars.map((v) => `{{${v}}}`).join('、')}。支持 {'{{变量|默认值}}'}。</p>
        <label className="xb-form-wide"><span>邮件主题 <b>*</b></span><input value={editing.subject} maxLength={255} onChange={(e) => setEditing({ ...editing, subject: e.target.value })} required /></label>
        <label className="xb-form-wide"><span>HTML 内容 <b>*</b></span><textarea className="xb-code-area" rows={16} value={editing.content} onChange={(e) => setEditing({ ...editing, content: e.target.value })} required /></label>
        {formError ? <div className="xb-editor-error" role="alert">{formError}</div> : null}
      </div><div className="xb-user-form-foot"><span>保存写入审计日志。</span><div><button type="button" className="xb-user-secondary" onClick={() => setEditing(null)} disabled={busy === 'save'}>取消</button><button type="submit" className="xb-primary-button" disabled={busy === 'save'}>{busy === 'save' ? '保存中…' : '保存'}</button></div></div></form>
    </section></div> : null}
  </>
}
