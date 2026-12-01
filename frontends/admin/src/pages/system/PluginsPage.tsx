import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from 'react'
import { createXboardPluginApi, type XboardAdminApi, type XboardPlugin, type XboardPluginAction, type XboardPluginConfig } from '@sevenboard/admin-api'
import { apiErrorText } from '../shared'

const err = (e: unknown) => apiErrorText(e, '插件管理', 'settings.manage')
const TYPES: Array<{ value: string; label: string }> = [{ value: '', label: '全部' }, { value: 'payment', label: '支付方式' }, { value: 'feature', label: '功能' }]
const TYPE_LABEL: Record<string, string> = { payment: '支付方式', feature: '功能' }
const ACTION_LABEL: Record<XboardPluginAction, string> = { install: '安装', uninstall: '卸载', enable: '启用', disable: '停用', upgrade: '升级' }
const isAbort = (e: unknown) => e instanceof DOMException && e.name === 'AbortError'
const asText = (v: unknown) => (v === null || v === undefined ? '' : typeof v === 'string' ? v : typeof v === 'number' || typeof v === 'boolean' ? String(v) : JSON.stringify(v))

type Editing = { plugin: XboardPlugin; schema: XboardPluginConfig; values: Record<string, unknown> }

export function PluginsPage({ api }: { api: XboardAdminApi }) {
  const plugins = useMemo(() => createXboardPluginApi(api), [api])
  const [type, setType] = useState('')
  const [list, setList] = useState<XboardPlugin[] | null>(null)
  const [phase, setPhase] = useState<'loading' | 'ready' | 'error'>('loading')
  const [error, setError] = useState<unknown>(null)
  const [busy, setBusy] = useState<string | null>(null)
  const [notice, setNotice] = useState<{ tone: 'ok' | 'error'; text: string } | null>(null)
  const [editing, setEditing] = useState<Editing | null>(null)
  const [formError, setFormError] = useState<string | null>(null)
  const readRef = useRef<AbortController | null>(null)
  const writing = useRef(false)
  const dialogRef = useRef<HTMLElement | null>(null)
  const returnFocusRef = useRef<HTMLElement | null>(null)

  useEffect(() => {
    if (!editing) return
    const trigger = returnFocusRef.current
    const dialog = dialogRef.current
    const first = dialog?.querySelector<HTMLElement>('input:not(:disabled),textarea:not(:disabled),select:not(:disabled),button:not(:disabled)')
    first?.focus()
    return () => { requestAnimationFrame(() => { if (trigger?.isConnected) trigger.focus() }) }
  }, [editing?.plugin.code])

  // 读请求：新请求取消旧请求，旧结果不得覆盖新结果。
  const load = useCallback(async (kind: string) => {
    readRef.current?.abort()
    const controller = new AbortController()
    readRef.current = controller
    setPhase('loading'); setError(null)
    try {
      const rows = await plugins.list(kind || undefined, controller.signal)
      if (readRef.current !== controller) return
      setList(rows); setPhase('ready')
    } catch (cause) {
      if (readRef.current !== controller || isAbort(cause) || controller.signal.aborted) return
      setError(cause); setPhase('error')
    }
  }, [plugins])
  useEffect(() => { void load(type); return () => readRef.current?.abort() }, [load, type])

  // 写入 single-flight：同一时间只允许一个写操作；成功后回读列表。
  const runWrite = async (key: string, work: () => Promise<unknown>, ok: string, onError?: (text: string) => void) => {
    if (writing.current) return false
    writing.current = true; setBusy(key); setNotice(null)
    try { await work(); setNotice({ tone: 'ok', text: ok }); await load(type); return true } catch (cause) { const text = err(cause); if (onError) onError(text); else setNotice({ tone: 'error', text }); return false } finally { writing.current = false; setBusy(null) }
  }

  const act = (p: XboardPlugin, action: XboardPluginAction) => {
    if (action === 'disable' && !window.confirm(`确认停用插件「${p.name}」？${p.type === 'payment' ? '依赖它的支付方式将无法下单。' : ''}`)) return
    if (action === 'uninstall' && !window.confirm(`确认卸载插件「${p.name}」？已保存的插件配置会被清空。`)) return
    void runWrite(`${p.code}:${action}`, () => plugins.action(action, p.code), `插件「${p.name}」已${ACTION_LABEL[action]}。`)
  }

  const open = async (p: XboardPlugin) => {
    if (writing.current) return
    returnFocusRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null
    setBusy(`${p.code}:config`); setNotice(null); setFormError(null)
    try {
      const schema = await plugins.config(p.code)
      setEditing({ plugin: p, schema, values: Object.fromEntries(Object.entries(schema).map(([k, f]) => [k, f.value ?? f.default ?? ''])) })
    } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const close = () => { if (busy !== 'save') setEditing(null) }
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!editing) return
    setFormError(null)
    const done = await runWrite('save', () => plugins.saveConfig(editing.plugin.code, editing.values), `「${editing.plugin.name}」配置已保存。`, setFormError)
    if (done) setEditing(null)
  }
  const setField = (key: string, value: unknown) => editing && setEditing({ ...editing, values: { ...editing.values, [key]: value } })

  useEffect(() => {
    if (!editing) return
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape') close() }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  })

  const locked = busy !== null
  const btn = (p: XboardPlugin, action: XboardPluginAction) => <button type="button" disabled={locked} onClick={() => act(p, action)}>{busy === `${p.code}:${action}` ? '处理中…' : ACTION_LABEL[action]}</button>

  return <div className="xb-content-page xb-plugin-page">
    <div className="xb-page-title-row"><div><h2>插件管理</h2><p>XBoard 插件的安装、启停与配置。7Board 当前仅 EPay 具备原生运行时；其他插件可安装并保存配置，但无法启用。外部插件上传与核心插件删除不受支持。</p></div>
      <div className="xb-users-head-actions"><span className="xb-permission-badge">settings.manage</span>
        <button type="button" className="xb-user-secondary" disabled={phase === 'loading'} onClick={() => void load(type)}>{phase === 'loading' ? '加载中…' : '刷新'}</button></div></div>
    <div className="xb-plugin-toolbar" role="group" aria-label="插件类型">{TYPES.map((t) => <button key={t.value || 'all'} type="button" className={type === t.value ? 'is-active' : ''} disabled={locked} aria-pressed={type === t.value} onClick={() => setType(t.value)}>{t.label}</button>)}</div>
    {notice ? <div className={notice.tone === 'ok' ? 'xb-action-notice' : 'xb-editor-error'} role={notice.tone === 'ok' ? 'status' : 'alert'}>{notice.text}</div> : null}
    {phase === 'error' ? <div className="xb-users-error" role="alert"><strong>无法加载插件</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load(type)}>重试</button></div> : null}
    {phase === 'loading' && !list ? <div className="xb-users-state" role="status">正在加载插件…</div> : null}
    {list && phase !== 'error' && list.length === 0 ? <div className="xb-users-state">该类型下没有插件。</div> : null}
    {list && phase !== 'error' && list.length > 0 ? <section className="xb-users-table-card" aria-busy={phase === 'loading'}><ul className="xb-content-list">{list.map((p) => <li key={p.code}>
      <div className="xb-content-main"><div className="xb-content-title"><span className={`xb-content-dot ${p.is_enabled ? 'is-on' : ''}`} aria-hidden="true" /><strong>{p.name}</strong><code className="xb-plugin-code">{p.code}</code><span className="xb-content-tag">v{p.installed_version ?? p.version ?? '—'}</span>
        <span className="xb-content-tag">{TYPE_LABEL[p.type] ?? (p.type || '未分类')}</span>
        <span className={`xb-content-tag xb-plugin-state ${p.is_enabled ? 'is-on' : p.is_installed ? 'is-idle' : ''}`}>{p.is_enabled ? '已启用' : p.is_installed ? '已安装 · 未启用' : '未安装'}</span>
        {p.runtime ? <span className="xb-content-tag">原生运行时</span> : <span className="xb-content-tag xb-plugin-warn">无原生运行时</span>}
        {p.need_upgrade ? <span className="xb-content-tag xb-plugin-warn">可升级至 v{p.version}</span> : null}
        {p.is_protected ? <span className="xb-content-tag">核心插件</span> : null}</div>
        <small>{p.description || '无描述'}{p.author ? ` · ${p.author}` : ''}{!p.runtime && p.is_installed ? ' · 可保存配置，7Board 暂无运行时故不可启用' : ''}{p.can_be_deleted ? '' : ' · 不可删除'}</small></div>
      <div className="xb-user-actions">
        {!p.is_installed ? btn(p, 'install') : null}
        {p.is_installed ? <button type="button" disabled={locked} onClick={() => void open(p)}>{busy === `${p.code}:config` ? '读取中…' : '配置'}</button> : null}
        {p.is_installed && p.need_upgrade ? btn(p, 'upgrade') : null}
        {p.is_installed && !p.is_enabled && p.runtime ? btn(p, 'enable') : null}
        {p.is_installed && !p.is_enabled && !p.runtime ? <button type="button" disabled title="7Board 未实现该插件的运行时，后端会拒绝启用">不可启用</button> : null}
        {p.is_enabled ? btn(p, 'disable') : null}
        {p.is_installed && !p.is_enabled ? btn(p, 'uninstall') : null}
      </div>
    </li>)}</ul></section> : null}
    {editing ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(e) => { if (e.target === e.currentTarget) close() }}><section ref={dialogRef} className="xb-user-modal" role="dialog" aria-modal="true" aria-labelledby="plugin-cfg-title" onKeyDown={(e) => {
      if (e.key !== 'Tab') return
      const controls = [...e.currentTarget.querySelectorAll<HTMLElement>('button:not(:disabled),input:not(:disabled),textarea:not(:disabled),select:not(:disabled),[tabindex="0"]')].filter(el => el.getClientRects().length > 0 && !el.matches(':disabled'))
      const first = controls[0], last = controls.at(-1)
      if (!first) { e.preventDefault(); return }
      if (e.shiftKey && (document.activeElement === first || !e.currentTarget.contains(document.activeElement))) { e.preventDefault(); last?.focus() }
      else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus() }
    }}>
      <div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">{editing.plugin.code}</span><h3 id="plugin-cfg-title">配置「{editing.plugin.name}」</h3></div><button type="button" className="xb-modal-close" onClick={close} aria-label="关闭" disabled={busy === 'save'}>×</button></div>
      <form className="xb-user-form" onSubmit={(e) => void submit(e)}><fieldset className="xb-user-form-body" style={{ border: 0, margin: 0, minWidth: 0 }} disabled={busy === 'save'}>
        {Object.keys(editing.schema).length === 0 ? <div className="xb-users-state">该插件没有可配置项。</div> : null}
        {Object.entries(editing.schema).map(([key, f]) => { const value = editing.values[key]; return <label key={key} className="xb-sys-row"><span className="xb-sys-label">{f.label}<code>{key}</code>{f.description ? <small className="xb-plugin-help">{f.description}</small> : null}</span><span className="xb-sys-input">
          {f.type === 'boolean' || f.type === 'switch' ? <input type="checkbox" className="xb-plugin-check" checked={value === true || value === 1 || value === '1' || value === 'true'} onChange={(e) => setField(key, e.target.checked)} />
            : f.type === 'select' ? <select value={asText(value)} onChange={(e) => setField(key, e.target.value)}><option value="">（未设置）</option>{f.options.map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}</select>
              : f.type === 'text' || f.type === 'textarea' || f.type === 'json' ? <textarea rows={4} maxLength={4096} value={asText(value)} placeholder={f.placeholder} onChange={(e) => setField(key, e.target.value)} />
                : f.type === 'number' ? <input type="number" value={asText(value)} placeholder={f.placeholder} onChange={(e) => setField(key, e.target.value === '' ? '' : Number(e.target.value))} />
                  : <input maxLength={4096} value={asText(value)} placeholder={f.placeholder} onChange={(e) => setField(key, e.target.value)} />}</span></label> })}
        {formError ? <div className="xb-editor-error" role="alert">{formError}</div> : null}
      </fieldset><div className="xb-user-form-foot"><span>{editing.plugin.runtime ? '保存写入审计日志（仅记录字段名）。' : '该插件暂无原生运行时：配置仅保存，不会生效。'}</span><div><button type="button" className="xb-user-secondary" onClick={close} disabled={busy === 'save'}>取消</button><button type="submit" className="xb-primary-button" disabled={busy !== null || Object.keys(editing.schema).length === 0}>{busy === 'save' ? '保存中…' : '保存'}</button></div></div></form>
    </section></div> : null}
  </div>
}
