import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { dropServerGroup, fetchServerGroups, saveServerGroup, type XboardAdminApi, type XboardServerGroup } from '@sevenboard/admin-api'
import { Modal, NoticeBar, epochTime, opsErrorText, type Notice } from '../ops/common'

const err = (e: unknown) => opsErrorText(e, '权限组管理', 'owner')

export function GroupsPage({ api }: { api: XboardAdminApi }) {
  const [groups, setGroups] = useState<XboardServerGroup[] | null>(null)
  const [error, setError] = useState<unknown>(null)
  const [busy, setBusy] = useState(false)
  const [notice, setNotice] = useState<Notice>(null)
  const [form, setForm] = useState<{ id?: number; name: string } | null>(null)
  const [formError, setFormError] = useState<string | null>(null)
  const load = useCallback(async () => { setBusy(true); setError(null); try { setGroups(await fetchServerGroups(api)) } catch (e) { setError(e) } finally { setBusy(false) } }, [api])
  useEffect(() => { void load() }, [load])
  const submit = async (e: FormEvent) => {
    e.preventDefault(); if (!form) return
    if (!form.name.trim()) { setFormError('请填写组名。'); return }
    setBusy(true); setFormError(null)
    try { await saveServerGroup(api, form); setNotice({ tone: 'ok', text: form.id ? '权限组已更新。' : '权限组已创建。' }); setForm(null); await load() } catch (cause) { setFormError(err(cause)) } finally { setBusy(false) }
  }
  const drop = async (g: XboardServerGroup) => {
    if (!window.confirm(`确认删除权限组「${g.name}」？被节点使用的组无法删除。`)) return
    try { await dropServerGroup(api, g.id); setNotice({ tone: 'ok', text: `权限组「${g.name}」已删除。` }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) }
  }
  return <div className="xb-orders-page">
    <div className="xb-page-title-row"><div><h2>权限组管理</h2><p>权限组决定节点对哪些订阅可见；节点在「节点管理」中选择所属权限组。</p></div><div className="xb-users-head-actions"><span className="xb-permission-badge">owner</span><button type="button" className="xb-user-secondary" onClick={() => void load()} disabled={busy}>刷新</button><button type="button" className="xb-primary-button" onClick={() => { setForm({ name: '' }); setFormError(null) }}>新建权限组</button></div></div>
    <NoticeBar notice={notice} />
    {error ? <div className="xb-users-error" role="alert"><strong>无法加载权限组</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
    {!groups && !error ? <div className="xb-users-state" role="status">正在加载…</div> : null}
    {groups && groups.length === 0 ? <div className="xb-users-state"><strong>暂无权限组</strong><span>点击「新建权限组」创建。</span></div> : null}
    {groups && groups.length > 0 ? <section className="xb-users-table-card"><div className="xb-users-table-scroll"><table className="xb-users-table xb-table-stack"><thead><tr><th>#</th><th>组名</th><th>节点数</th><th>更新时间</th><th>操作</th></tr></thead><tbody>
      {groups.map((g) => <tr key={g.id}><td data-label="#">#{g.id}</td><td data-label="组名"><strong>{g.name}</strong></td><td data-label="节点数">{g.server_count}</td><td data-label="更新">{epochTime(g.updated_at)}</td><td><div className="xb-user-actions"><button type="button" onClick={() => { setForm({ id: g.id, name: g.name }); setFormError(null) }}>编辑</button><button type="button" onClick={() => void drop(g)} disabled={g.server_count > 0} title={g.server_count > 0 ? '仍有节点使用该组' : undefined}>删除</button></div></td></tr>)}
    </tbody></table></div></section> : null}
    {form ? <Modal title={form.id ? `编辑权限组 #${form.id}` : '新建权限组'} kicker="Server group" onClose={() => !busy && setForm(null)} onSubmit={submit} footer={<><span>操作写入审计。</span><div><button type="button" className="xb-user-secondary" onClick={() => setForm(null)} disabled={busy}>取消</button><button type="submit" className="xb-primary-button" disabled={busy}>{busy ? '保存中…' : '保存'}</button></div></>}>
      <label className="xb-form-wide xb-ops-block"><span>组名 <b>*</b></span><input value={form.name} maxLength={100} onChange={(e) => setForm({ ...form, name: e.target.value })} required autoFocus /></label>
      {formError ? <div className="xb-editor-error" role="alert">{formError}</div> : null}
    </Modal> : null}
  </div>
}
