import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react'
import { createXboardPaymentApi, type XboardAdminApi, type XboardPayment, type XboardPaymentFormField } from '@sevenboard/admin-api'
import { apiErrorText, moved } from '../shared'

type Draft = { id?: number; name: string; payment: string; icon: string; fixed: string; percent: string; enable: boolean; values: Record<string, string> }
const err = (e: unknown) => apiErrorText(e, '支付配置', 'payments.manage')
const DRIVER_LABEL: Record<string, string> = { Manual: '线下/人工确认', EPay: '易支付 EPay', Stripe: 'Stripe' }
const money = (cents: number) => (cents / 100).toFixed(2)

export function PaymentsPage({ api }: { api: XboardAdminApi }) {
  const pay = useMemo(() => createXboardPaymentApi(api), [api])
  const [rows, setRows] = useState<XboardPayment[] | null>(null)
  const [methods, setMethods] = useState<string[]>([])
  const [phase, setPhase] = useState<'loading' | 'ready' | 'error'>('loading')
  const [error, setError] = useState<unknown>(null)
  const [notice, setNotice] = useState<{ tone: 'ok' | 'error'; text: string } | null>(null)
  const [busy, setBusy] = useState<number | 'sort' | 'save' | 'form' | null>(null)
  const [draft, setDraft] = useState<Draft | null>(null)
  const [fields, setFields] = useState<XboardPaymentFormField[]>([])
  const [formError, setFormError] = useState<string | null>(null)
  const [order, setOrder] = useState<XboardPayment[] | null>(null)

  const load = useCallback(async () => {
    setPhase('loading'); setError(null)
    try {
      const [list, drivers] = await Promise.all([pay.fetchPayments(), pay.paymentMethods()])
      setRows(list); setMethods(drivers); setPhase('ready')
    } catch (cause) { setError(cause); setPhase('error') }
  }, [pay])
  useEffect(() => { void load() }, [load])

  const loadForm = async (base: Draft) => {
    setDraft(base); setBusy('form'); setFormError(null); setFields([])
    try {
      const form = await pay.paymentForm(base.payment, base.id)
      setFields(form)
      setDraft({ ...base, values: Object.fromEntries(form.map((f) => [f.key, f.value])) })
    } catch (cause) { setFormError(err(cause)) } finally { setBusy(null) }
  }
  const openNew = () => { void loadForm({ name: '', payment: methods[0] ?? 'Manual', icon: '', fixed: '0', percent: '', enable: true, values: {} }) }
  const openEdit = (row: XboardPayment) => {
    const base: Draft = { id: row.id, name: row.name, payment: row.payment, icon: row.icon ?? '', fixed: money(row.handling_fee_fixed), percent: row.handling_fee_percent ? String(row.handling_fee_percent) : '', enable: row.enable, values: {} }
    void loadForm(base)
  }
  const act = async (row: XboardPayment, kind: 'show' | 'drop') => {
    if (kind === 'drop' && !window.confirm(`确认删除支付方式「${row.name}」？已有支付记录的方式不能删除，只能停用。`)) return
    setBusy(row.id); setNotice(null)
    try {
      if (kind === 'drop') await pay.dropPayment(row.id); else await pay.togglePayment(row.id)
      setNotice({ tone: 'ok', text: kind === 'drop' ? `支付方式「${row.name}」已删除。` : `支付方式「${row.name}」已${row.enable ? '停用' : '启用'}。` })
      await load()
    } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!draft) return
    if (!draft.name.trim()) { setFormError('显示名称不能为空。'); return }
    const fixed = Math.round(Number(draft.fixed || '0') * 100)
    if (!Number.isFinite(fixed) || fixed < 0) { setFormError('固定手续费必须是非负金额。'); return }
    const config: Record<string, string | number> = {}
    for (const field of fields) {
      const raw = (draft.values[field.key] ?? '').trim()
      if (!raw) continue
      if (field.type === 'number') { const n = Number(raw); if (!Number.isInteger(n)) { setFormError(`「${field.label}」必须是整数。`); return } config[field.key] = n } else config[field.key] = raw
    }
    setBusy('save'); setFormError(null)
    try {
      await pay.savePayment({ id: draft.id, name: draft.name, payment: draft.payment, icon: draft.icon || null, handling_fee_fixed: fixed, handling_fee_percent: draft.percent, enable: draft.enable, config })
      setDraft(null); setNotice({ tone: 'ok', text: draft.id ? '支付方式已更新。' : '支付方式已创建。' }); await load()
    } catch (cause) { setFormError(err(cause)) } finally { setBusy(null) }
  }
  const saveOrder = async () => {
    if (!order) return
    setBusy('sort'); setNotice(null)
    try { await pay.sortPayments(order.map((r) => r.id)); setOrder(null); setNotice({ tone: 'ok', text: '支付方式排序已保存。' }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const list = order ?? rows ?? []

  return <div className="xb-content-page">
    <div className="xb-page-title-row"><div><h2>支付配置</h2><p>管理用户下单可选的支付方式。密钥只保存为 env:/file: 引用，页面与接口均不回显。</p></div><div className="xb-users-head-actions"><span className="xb-permission-badge">payments.manage</span>
      {order ? <><button type="button" className="xb-user-secondary" onClick={() => setOrder(null)} disabled={busy === 'sort'}>取消排序</button><button type="button" className="xb-primary-button" onClick={() => void saveOrder()} disabled={busy === 'sort'}>{busy === 'sort' ? '保存中…' : '保存排序'}</button></>
        : <><button type="button" className="xb-user-secondary" onClick={() => rows && setOrder(rows)} disabled={!rows || rows.length < 2}>调整排序</button><button type="button" className="xb-primary-button" onClick={openNew} disabled={methods.length === 0}>添加支付方式</button></>}
    </div></div>
    {notice ? <div className={notice.tone === 'ok' ? 'xb-action-notice' : 'xb-editor-error'} role={notice.tone === 'ok' ? 'status' : 'alert'}>{notice.text}</div> : null}
    {phase === 'error' ? <div className="xb-users-error" role="alert"><strong>无法加载支付配置</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
    {phase === 'loading' && !rows ? <div className="xb-users-state" role="status">正在加载支付配置…</div> : null}
    {phase !== 'error' && rows && rows.length === 0 ? <div className="xb-users-state"><strong>暂无支付方式</strong><span>点击「添加支付方式」配置第一个收款渠道。</span></div> : null}
    {phase !== 'error' && list.length > 0 ? <section className="xb-users-table-card"><ul className="xb-content-list">
      {list.map((row, index) => <li key={row.id}>
        <div className="xb-content-main"><div className="xb-content-title"><span className={`xb-content-dot ${row.enable ? 'is-on' : ''}`} aria-hidden="true" /><strong>{row.name}</strong><span className="xb-content-tag">{DRIVER_LABEL[row.payment] ?? row.payment}</span>{row.secret_configured ? <span className="xb-content-tag">密钥已配置</span> : null}</div>
          <small>#{row.id} · 排序 {row.sort} · {row.enable ? '已启用' : '已停用'} · 手续费 {money(row.handling_fee_fixed)} 元 + {row.handling_fee_percent}%</small></div>
        <div className="xb-user-actions">{order ? <><button type="button" onClick={() => setOrder(moved(order, index, -1))} disabled={index === 0}>上移</button><button type="button" onClick={() => setOrder(moved(order, index, 1))} disabled={index === order.length - 1}>下移</button></>
          : <><button type="button" onClick={() => openEdit(row)}>编辑</button><button type="button" onClick={() => void act(row, 'show')} disabled={busy === row.id}>{row.enable ? '停用' : '启用'}</button><button type="button" onClick={() => void act(row, 'drop')} disabled={busy === row.id}>删除</button></>}</div>
      </li>)}
    </ul></section> : null}
    {draft ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(e) => { if (e.target === e.currentTarget && busy !== 'save') setDraft(null) }}><section className="xb-user-modal" role="dialog" aria-modal="true" aria-labelledby="payment-editor-title">
      <div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">{draft.id ? `支付方式 #${draft.id}` : '新支付方式'}</span><h3 id="payment-editor-title">{draft.id ? '编辑支付方式' : '添加支付方式'}</h3></div><button type="button" className="xb-modal-close" onClick={() => setDraft(null)} aria-label="关闭" disabled={busy === 'save'}>×</button></div>
      <form className="xb-user-form" onSubmit={(e) => void submit(e)}><div className="xb-user-form-body">
        <div className="xb-form-grid xb-form-wide"><label><span>显示名称 <b>*</b></span><input value={draft.name} maxLength={100} onChange={(e) => setDraft({ ...draft, name: e.target.value })} required /></label>
          <label><span>支付接口</span><select value={draft.payment} disabled={draft.id !== undefined || busy === 'form'} onChange={(e) => void loadForm({ ...draft, payment: e.target.value })}>{methods.map((m) => <option key={m} value={m}>{DRIVER_LABEL[m] ?? m}</option>)}</select></label></div>
        <div className="xb-form-grid xb-form-wide"><label><span>固定手续费（元）</span><input inputMode="decimal" value={draft.fixed} onChange={(e) => setDraft({ ...draft, fixed: e.target.value })} /></label><label><span>百分比手续费（%）</span><input inputMode="decimal" value={draft.percent} placeholder="0-100，最多 3 位小数" onChange={(e) => setDraft({ ...draft, percent: e.target.value })} /></label></div>
        <label className="xb-form-wide"><span>图标 URL</span><input value={draft.icon} maxLength={512} placeholder="https://…" onChange={(e) => setDraft({ ...draft, icon: e.target.value })} /></label>
        {busy === 'form' ? <div className="xb-users-state" role="status">正在加载接口参数…</div> : fields.map((field) => <label className="xb-form-wide" key={field.key}><span>{field.label}{field.configured ? '（已配置，留空保持不变）' : ''}</span>
          {field.type === 'text' ? <textarea rows={3} value={draft.values[field.key] ?? ''} onChange={(e) => setDraft({ ...draft, values: { ...draft.values, [field.key]: e.target.value } })} />
            : field.type === 'select' ? <select value={draft.values[field.key] ?? ''} onChange={(e) => setDraft({ ...draft, values: { ...draft.values, [field.key]: e.target.value } })}><option value="">—</option>{field.options.map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}</select>
              : <input type={field.type === 'password' ? 'password' : 'text'} autoComplete="off" inputMode={field.type === 'number' ? 'numeric' : undefined} placeholder={field.placeholder} value={draft.values[field.key] ?? ''} onChange={(e) => setDraft({ ...draft, values: { ...draft.values, [field.key]: e.target.value } })} />}
          {field.description ? <small className="xb-field-hint">{field.description}</small> : null}</label>)}
        <label className="xb-checkbox"><input type="checkbox" checked={draft.enable} onChange={(e) => setDraft({ ...draft, enable: e.target.checked })} />启用（用户下单时可选）</label>
        {formError ? <div className="xb-editor-error" role="alert">{formError}</div> : null}
      </div><div className="xb-user-form-foot"><span>保存写入审计日志；明文密钥会被拒绝。</span><div><button type="button" className="xb-user-secondary" onClick={() => setDraft(null)} disabled={busy === 'save'}>取消</button><button type="submit" className="xb-primary-button" disabled={busy === 'save' || busy === 'form'}>{busy === 'save' ? '保存中…' : '保存'}</button></div></div></form>
    </section></div> : null}
  </div>
}
