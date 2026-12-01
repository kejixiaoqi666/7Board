import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from 'react'
import { createXboardThemeApi, THEME_FILENAME, THEME_PACKAGE_MAX_BYTES, type XboardAdminApi, type XboardTheme, type XboardThemeConfig } from '@sevenboard/admin-api'
import { apiErrorText, unixTime } from '../shared'

const err = (e: unknown) => apiErrorText(e, '主题配置', 'settings.manage')
const size = (n: number | null) => (n === null ? '—' : n >= 1048576 ? `${(n / 1048576).toFixed(1)} MB` : `${Math.ceil(n / 1024)} KB`)

export function ThemesPage({ api }: { api: XboardAdminApi }) {
  const themes = useMemo(() => createXboardThemeApi(api), [api])
  const [list, setList] = useState<XboardTheme[] | null>(null)
  const [active, setActive] = useState('')
  const [phase, setPhase] = useState<'loading' | 'ready' | 'error'>('loading')
  const [error, setError] = useState<unknown>(null)
  const [busy, setBusy] = useState<string | null>(null)
  const [notice, setNotice] = useState<{ tone: 'ok' | 'error'; text: string } | null>(null)
  const [editing, setEditing] = useState<{ theme: XboardTheme; config: XboardThemeConfig } | null>(null)
  const [formError, setFormError] = useState<string | null>(null)
  const fileRef = useRef<HTMLInputElement>(null)

  const load = useCallback(async () => {
    setPhase('loading'); setError(null)
    try { const r = await themes.list(); setList(r.themes); setActive(r.active); setPhase('ready') } catch (cause) { setError(cause); setPhase('error') }
  }, [themes])
  useEffect(() => { void load() }, [load])

  const open = async (theme: XboardTheme) => {
    setBusy(theme.name); setNotice(null); setFormError(null)
    try { setEditing({ theme, config: await themes.config(theme.name) }) } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!editing) return
    setBusy('save'); setFormError(null)
    try { await themes.saveConfig(editing.theme.name, editing.config); setNotice({ tone: 'ok', text: `「${editing.theme.name}」配置已保存。` }); setEditing(null) } catch (cause) { setFormError(err(cause)) } finally { setBusy(null) }
  }
  const remove = async (theme: XboardTheme) => {
    if (!window.confirm(`确认删除主题「${theme.name}」？其已保存的配置也会被删除，且不可恢复。`)) return
    setBusy(theme.name); setNotice(null)
    try { await themes.remove(theme.name); setNotice({ tone: 'ok', text: `主题「${theme.name}」已删除。` }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const upload = async (file: File | undefined) => {
    if (fileRef.current) fileRef.current.value = ''
    if (!file) return
    if (!THEME_FILENAME.test(file.name)) { setNotice({ tone: 'error', text: '主题包必须是 .zip，文件名只能包含字母、数字、下划线、中划线和点。' }); return }
    if (file.size > THEME_PACKAGE_MAX_BYTES) { setNotice({ tone: 'error', text: '主题包大小不能超过 10MB。' }); return }
    setBusy('upload'); setNotice(null)
    try { await themes.upload(file, file.name); setNotice({ tone: 'ok', text: `主题包 ${file.name} 已通过校验并登记。` }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const setField = (name: string, value: string) => editing && setEditing({ ...editing, config: { ...editing.config, [name]: value === '' ? null : value } })

  return <div className="xb-content-page">
    <div className="xb-page-title-row"><div><h2>主题配置</h2><p>用户端主题与其配置项。7Board 只渲染内置 Xboard 主题；上传的主题包仅校验并登记清单（不解压、不执行模板），可预先保存配置。</p></div>
      <div className="xb-users-head-actions"><span className="xb-permission-badge">settings.manage</span>
        <input ref={fileRef} type="file" accept=".zip,application/zip" hidden onChange={(e) => void upload(e.target.files?.[0])} />
        <button type="button" className="xb-primary-button" disabled={busy !== null} onClick={() => fileRef.current?.click()}>{busy === 'upload' ? '上传中…' : '上传主题包'}</button></div></div>
    {notice ? <div className={notice.tone === 'ok' ? 'xb-action-notice' : 'xb-editor-error'} role={notice.tone === 'ok' ? 'status' : 'alert'}>{notice.text}</div> : null}
    {phase === 'error' ? <div className="xb-users-error" role="alert"><strong>无法加载主题</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
    {phase === 'loading' && !list ? <div className="xb-users-state" role="status">正在加载主题…</div> : null}
    {list && phase !== 'error' ? <section className="xb-users-table-card"><ul className="xb-content-list">{list.map((t) => <li key={t.name}>
      <div className="xb-content-main"><div className="xb-content-title"><span className={`xb-content-dot ${t.name === active ? 'is-on' : ''}`} aria-hidden="true" /><strong>{t.name}</strong><span className="xb-content-tag">v{t.version || '—'}</span>
        {t.name === active ? <span className="xb-content-tag">使用中</span> : null}{t.is_system ? <span className="xb-content-tag">系统主题</span> : null}{t.renderable ? null : <span className="xb-content-tag">仅登记，不渲染</span>}</div>
        <small>{t.description || '无描述'} · {t.configs.length} 个配置项{t.is_system ? '' : ` · ${size(t.package_bytes)} · SHA-256 ${t.package_sha256?.slice(0, 12) ?? '—'}… · 更新于 ${unixTime(t.updated_at)}`}</small></div>
      <div className="xb-user-actions"><button type="button" disabled={busy !== null || t.configs.length === 0} onClick={() => void open(t)}>{busy === t.name ? '处理中…' : '配置'}</button>
        {t.can_delete ? <button type="button" disabled={busy !== null} onClick={() => void remove(t)}>删除</button> : null}</div>
    </li>)}</ul></section> : null}
    {editing ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(e) => { if (e.target === e.currentTarget && busy !== 'save') setEditing(null) }}><section className="xb-user-modal" role="dialog" aria-modal="true" aria-labelledby="theme-cfg-title">
      <div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">v{editing.theme.version}</span><h3 id="theme-cfg-title">配置「{editing.theme.name}」</h3></div><button type="button" className="xb-modal-close" onClick={() => setEditing(null)} aria-label="关闭" disabled={busy === 'save'}>×</button></div>
      <form className="xb-user-form" onSubmit={(e) => void submit(e)}><div className="xb-user-form-body">
        {editing.theme.configs.map((f) => { const value = editing.config[f.field_name] ?? ''; return <label key={f.field_name} className="xb-sys-row"><span className="xb-sys-label">{f.label}<code>{f.field_name}</code></span><span className="xb-sys-input">
          {f.field_type === 'select' ? <select value={value} onChange={(e) => setField(f.field_name, e.target.value)}><option value="">（默认）</option>{Object.entries(f.select_options ?? {}).map(([k, l]) => <option key={k} value={k}>{l}</option>)}</select>
            : f.field_type === 'textarea' ? <textarea rows={4} maxLength={4096} value={value} placeholder={f.placeholder} onChange={(e) => setField(f.field_name, e.target.value)} />
              : <input maxLength={4096} value={value} placeholder={f.placeholder} onChange={(e) => setField(f.field_name, e.target.value)} />}</span></label> })}
        {formError ? <div className="xb-editor-error" role="alert">{formError}</div> : null}
      </div><div className="xb-user-form-foot"><span>保存写入审计日志（仅记录字段名）。</span><div><button type="button" className="xb-user-secondary" onClick={() => setEditing(null)} disabled={busy === 'save'}>取消</button><button type="submit" className="xb-primary-button" disabled={busy === 'save'}>{busy === 'save' ? '保存中…' : '保存'}</button></div></div></form>
    </section></div> : null}
  </div>
}
