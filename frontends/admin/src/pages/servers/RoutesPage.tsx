import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { dropServerRoute, fetchServerRoutes, saveServerRoute, sortServerRoutes, type XboardAdminApi, type XboardRouteAction, type XboardServerRoute } from '@sevenboard/admin-api'
import { Modal, NoticeBar, opsErrorText, type Notice } from '../ops/common'

const err = (e: unknown) => opsErrorText(e, '路由管理', 'owner')
const ACTION: Record<XboardRouteAction, string> = { block: '禁止访问', direct: '直连', dns: '指定 DNS', proxy: '指定出站' }
type Form = { id?: number; remarks: string; match: string; action: XboardRouteAction; action_value: string }

export function RoutesPage({ api }: { api: XboardAdminApi }) {
  const [routes, setRoutes] = useState<XboardServerRoute[] | null>(null)
  const [error, setError] = useState<unknown>(null)
  const [busy, setBusy] = useState(false)
  const [notice, setNotice] = useState<Notice>(null)
  const [form, setForm] = useState<Form | null>(null)
  const [formError, setFormError] = useState<string | null>(null)
  const [dirtyOrder, setDirtyOrder] = useState(false)
  const load = useCallback(async () => { setBusy(true); setError(null); try { setRoutes(await fetchServerRoutes(api)); setDirtyOrder(false) } catch (e) { setError(e) } finally { setBusy(false) } }, [api])
  useEffect(() => { void load() }, [load])
  const submit = async (e: FormEvent) => {
    e.preventDefault(); if (!form) return
    const match = form.match.split(/[\n,]/).map((m) => m.trim()).filter(Boolean)
    if (!form.remarks.trim()) { setFormError('请填写备注。'); return }
    if (match.length === 0) { setFormError('请至少填写一条匹配规则。'); return }
    if ((form.action === 'dns' || form.action === 'proxy') && !form.action_value.trim()) { setFormError(form.action === 'dns' ? '请填写 DNS 服务器地址。' : '请填写出站标识。'); return }
    setBusy(true); setFormError(null)
    try { await saveServerRoute(api, { id: form.id, remarks: form.remarks, match, action: form.action, action_value: form.action_value }); setNotice({ tone: 'ok', text: form.id ? '路由已更新。' : '路由已创建。' }); setForm(null); await load() } catch (cause) { setFormError(err(cause)) } finally { setBusy(false) }
  }
  const drop = async (r: XboardServerRoute) => {
    if (!window.confirm(`确认删除路由「${r.remarks}」？已绑定该路由的节点将不再下发此规则。`)) return
    try { await dropServerRoute(api, r.id); setNotice({ tone: 'ok', text: `路由「${r.remarks}」已删除。` }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) }
  }
  const move = (index: number, delta: number) => setRoutes((list) => { if (!list) return list; const next = [...list]; const target = index + delta; if (target < 0 || target >= next.length) return list; [next[index], next[target]] = [next[target], next[index]]; setDirtyOrder(true); return next })
  const saveOrder = async () => { if (!routes) return; setBusy(true); try { await sortServerRoutes(api, routes.map((r) => r.id)); setNotice({ tone: 'ok', text: '路由顺序已保存。' }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(false) } }
  return <div className="xb-orders-page">
    <div className="xb-page-title-row"><div><h2>路由管理</h2><p>维护节点下发的路由规则（域名 / IP / geosite / geoip 匹配），在「节点管理」中为节点选择要启用的路由。</p></div><div className="xb-users-head-actions"><span className="xb-permission-badge">owner</span>{dirtyOrder ? <button type="button" className="xb-user-secondary" onClick={() => void saveOrder()} disabled={busy}>保存排序</button> : null}<button type="button" className="xb-user-secondary" onClick={() => void load()} disabled={busy}>刷新</button><button type="button" className="xb-primary-button" onClick={() => { setForm({ remarks: '', match: '', action: 'block', action_value: '' }); setFormError(null) }}>新建路由</button></div></div>
    <NoticeBar notice={notice} />
    {error ? <div className="xb-users-error" role="alert"><strong>无法加载路由</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
    {!routes && !error ? <div className="xb-users-state" role="status">正在加载…</div> : null}
    {routes && routes.length === 0 ? <div className="xb-users-state"><strong>暂无路由</strong><span>点击「新建路由」添加第一条规则。</span></div> : null}
    {routes && routes.length > 0 ? <section className="xb-users-table-card"><div className="xb-users-table-scroll"><table className="xb-users-table xb-table-stack"><thead><tr><th>顺序</th><th>#</th><th>备注</th><th>匹配</th><th>动作</th><th>操作</th></tr></thead><tbody>
      {routes.map((r, i) => <tr key={r.id}><td data-label="顺序"><div className="xb-user-actions"><button type="button" onClick={() => move(i, -1)} disabled={i === 0 || busy} aria-label="上移">↑</button><button type="button" onClick={() => move(i, 1)} disabled={i === routes.length - 1 || busy} aria-label="下移">↓</button></div></td><td data-label="#">#{r.id}</td><td data-label="备注"><strong>{r.remarks}</strong></td><td data-label="匹配"><span className="xb-mono xb-ops-wrap">{r.match.slice(0, 3).join(', ')}{r.match.length > 3 ? ` 等 ${r.match.length} 条` : ''}</span></td><td data-label="动作">{ACTION[r.action]}{r.action_value ? <small className="xb-mono">{r.action_value}</small> : null}</td><td><div className="xb-user-actions"><button type="button" onClick={() => { setForm({ id: r.id, remarks: r.remarks, match: r.match.join('\n'), action: r.action, action_value: r.action_value ?? '' }); setFormError(null) }}>编辑</button><button type="button" onClick={() => void drop(r)}>删除</button></div></td></tr>)}
    </tbody></table></div></section> : null}
    {form ? <Modal title={form.id ? `编辑路由 #${form.id}` : '新建路由'} kicker="Server route" onClose={() => !busy && setForm(null)} onSubmit={submit} footer={<><span>空行会被忽略。</span><div><button type="button" className="xb-user-secondary" onClick={() => setForm(null)} disabled={busy}>取消</button><button type="submit" className="xb-primary-button" disabled={busy}>{busy ? '保存中…' : '保存'}</button></div></>}>
      <div className="xb-form-grid">
        <label><span>备注 <b>*</b></span><input value={form.remarks} maxLength={100} onChange={(e) => setForm({ ...form, remarks: e.target.value })} required /></label>
        <label><span>动作</span><select value={form.action} onChange={(e) => setForm({ ...form, action: e.target.value as XboardRouteAction })}>{Object.entries(ACTION).map(([k, v]) => <option key={k} value={k}>{v}</option>)}</select></label>
        {form.action === 'dns' || form.action === 'proxy' ? <label className="xb-form-wide"><span>{form.action === 'dns' ? 'DNS 服务器 *' : '出站标识 *'}</span><input value={form.action_value} onChange={(e) => setForm({ ...form, action_value: e.target.value })} placeholder={form.action === 'dns' ? '例如 223.5.5.5' : '出站 tag'} /></label> : null}
      </div>
      <label className="xb-form-wide xb-ops-block"><span>匹配规则（每行一条，如 domain:example.com、geosite:cn、geoip:private）<b>*</b></span><textarea rows={8} value={form.match} onChange={(e) => setForm({ ...form, match: e.target.value })} className="xb-mono" /></label>
      {formError ? <div className="xb-editor-error" role="alert">{formError}</div> : null}
    </Modal> : null}
  </div>
}
