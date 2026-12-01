import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { dropMachine, fetchMachines, machineHistory, machineInstallCommand, machineNodes, resetMachineToken, saveMachine, type XboardAdminApi, type XboardMachine, type XboardMachineLoad, type XboardMachineNode } from '@sevenboard/admin-api'
import { fmtBytes } from '../../lib/format'
import { Modal, NoticeBar, epochTime, opsErrorText, type Notice } from '../ops/common'

const err = (e: unknown) => opsErrorText(e, '服务器管理', 'owner')
type Secret = { title: string; token?: string; command?: string }

export function MachinesPage({ api }: { api: XboardAdminApi }) {
  const [machines, setMachines] = useState<XboardMachine[] | null>(null)
  const [error, setError] = useState<unknown>(null)
  const [busy, setBusy] = useState(false)
  const [notice, setNotice] = useState<Notice>(null)
  const [form, setForm] = useState<{ id?: number; name: string; notes: string; is_active: boolean } | null>(null)
  const [formError, setFormError] = useState<string | null>(null)
  const [secret, setSecret] = useState<Secret | null>(null)
  const [detail, setDetail] = useState<{ machine: XboardMachine; nodes: XboardMachineNode[] | null; history: XboardMachineLoad[] | null; error: string | null } | null>(null)
  const load = useCallback(async () => { setBusy(true); setError(null); try { setMachines(await fetchMachines(api)) } catch (e) { setError(e) } finally { setBusy(false) } }, [api])
  useEffect(() => { void load() }, [load])
  const submit = async (e: FormEvent) => {
    e.preventDefault(); if (!form) return
    if (!form.name.trim()) { setFormError('请填写名称。'); return }
    setBusy(true); setFormError(null)
    try {
      const created = await saveMachine(api, form)
      setForm(null)
      if (created) setSecret({ title: `机器 #${created.id} 已创建`, token: created.token, command: created.install_command })
      else setNotice({ tone: 'ok', text: '机器已更新。' })
      await load()
    } catch (cause) { setFormError(err(cause)) } finally { setBusy(false) }
  }
  const reset = async (m: XboardMachine) => {
    if (!window.confirm(`重置「${m.name}」的 Token？旧 Token 立即失效，需要在机器上重新配置。`)) return
    try { const token = await resetMachineToken(api, m.id); setSecret({ title: `「${m.name}」的新 Token`, token }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) }
  }
  const install = async (m: XboardMachine) => {
    try { setSecret({ title: `「${m.name}」一键安装命令`, command: await machineInstallCommand(api, m.id) }); await load() }
    catch (cause) { setNotice({ tone: 'error', text: cause && typeof cause === 'object' && 'kind' in cause && (cause as { kind: string }).kind === 'bad_request' ? 'Token 仅展示一次。请先「重置 Token」，再获取安装命令。' : err(cause) }) }
  }
  const drop = async (m: XboardMachine) => {
    if (!window.confirm(`确认删除机器「${m.name}」？其下 ${m.servers_count} 个节点将解除绑定（节点本身保留）。`)) return
    try { await dropMachine(api, m.id); setNotice({ tone: 'ok', text: `机器「${m.name}」已删除。` }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) }
  }
  const openDetail = async (m: XboardMachine) => {
    setDetail({ machine: m, nodes: null, history: null, error: null })
    try { const [nodes, history] = await Promise.all([machineNodes(api, m.id), machineHistory(api, m.id, 24)]); setDetail({ machine: m, nodes, history, error: null }) } catch (cause) { setDetail({ machine: m, nodes: [], history: [], error: err(cause) }) }
  }
  const copy = (text: string) => void navigator.clipboard?.writeText(text).then(() => setNotice({ tone: 'ok', text: '已复制到剪贴板。' }), () => setNotice({ tone: 'error', text: '复制失败，请手动选择复制。' }))
  const online = (m: XboardMachine) => m.last_seen_at !== null && Date.now() / 1000 - m.last_seen_at < 300
  const load1 = (m: XboardMachine) => { const cpu = m.load_status.cpu; return typeof cpu === 'number' ? `CPU ${cpu.toFixed(1)}%` : '—' }
  return <div className="xb-orders-page">
    <div className="xb-page-title-row"><div><h2>服务器管理</h2><p>以「机器」为单位管理多节点部署：创建后获取一次性 Token 与一键安装命令，查看负载与所属节点。</p></div><div className="xb-users-head-actions"><span className="xb-permission-badge">owner</span><button type="button" className="xb-user-secondary" onClick={() => void load()} disabled={busy}>刷新</button><button type="button" className="xb-primary-button" onClick={() => { setForm({ name: '', notes: '', is_active: true }); setFormError(null) }}>添加机器</button></div></div>
    <NoticeBar notice={notice} />
    {error ? <div className="xb-users-error" role="alert"><strong>无法加载机器</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
    {!machines && !error ? <div className="xb-users-state" role="status">正在加载…</div> : null}
    {machines && machines.length === 0 ? <div className="xb-users-state"><strong>暂无机器</strong><span>点击「添加机器」创建并获取安装命令。</span></div> : null}
    {machines && machines.length > 0 ? <section className="xb-users-table-card"><div className="xb-users-table-scroll"><table className="xb-users-table xb-table-stack"><thead><tr><th>#</th><th>名称</th><th>状态</th><th>负载</th><th>节点</th><th>最后在线</th><th>操作</th></tr></thead><tbody>
      {machines.map((m) => <tr key={m.id}><td data-label="#">#{m.id}</td><td data-label="名称"><strong>{m.name}</strong>{m.notes ? <small>{m.notes}</small> : null}</td><td data-label="状态"><span className={`xb-order-status ${!m.is_active ? '' : online(m) ? 'is-3' : 'is-0'}`}>{!m.is_active ? '已停用' : online(m) ? '在线' : '离线'}</span>{m.token_pending ? <small>有待领取的 Token</small> : null}</td><td data-label="负载">{load1(m)}</td><td data-label="节点">{m.servers_count}</td><td data-label="在线">{epochTime(m.last_seen_at)}</td><td><div className="xb-user-actions"><button type="button" onClick={() => void openDetail(m)}>详情</button><button type="button" onClick={() => void install(m)}>安装命令</button><button type="button" onClick={() => void reset(m)}>重置 Token</button><button type="button" onClick={() => { setForm({ id: m.id, name: m.name, notes: m.notes ?? '', is_active: m.is_active }); setFormError(null) }}>编辑</button><button type="button" onClick={() => void drop(m)}>删除</button></div></td></tr>)}
    </tbody></table></div></section> : null}
    {form ? <Modal title={form.id ? `编辑机器 #${form.id}` : '添加机器'} kicker="Machine" onClose={() => !busy && setForm(null)} onSubmit={submit} footer={<><span>{form.id ? '修改不会影响 Token。' : '创建后 Token 仅展示一次，请妥善保存。'}</span><div><button type="button" className="xb-user-secondary" onClick={() => setForm(null)} disabled={busy}>取消</button><button type="submit" className="xb-primary-button" disabled={busy}>{busy ? '保存中…' : '保存'}</button></div></>}>
      <div className="xb-form-grid"><label><span>名称 <b>*</b></span><input value={form.name} maxLength={100} onChange={(e) => setForm({ ...form, name: e.target.value })} required /></label><label className="xb-checkbox"><input type="checkbox" checked={form.is_active} onChange={(e) => setForm({ ...form, is_active: e.target.checked })} /><span>启用</span></label></div>
      <label className="xb-form-wide xb-ops-block"><span>备注</span><textarea rows={3} value={form.notes} onChange={(e) => setForm({ ...form, notes: e.target.value })} /></label>
      {formError ? <div className="xb-editor-error" role="alert">{formError}</div> : null}
    </Modal> : null}
    {secret ? <Modal title={secret.title} kicker="仅展示一次" onClose={() => setSecret(null)} footer={<><span>关闭后无法再次查看，如遗失请重置 Token。</span><div><button type="button" className="xb-primary-button" onClick={() => setSecret(null)}>我已保存</button></div></>}>
      {secret.token ? <div className="xb-ops-secret"><span>Token</span><code className="xb-mono">{secret.token}</code><button type="button" className="xb-user-secondary" onClick={() => copy(secret.token!)}>复制</button></div> : null}
      {secret.command ? <div className="xb-ops-secret"><span>一键安装命令</span><code className="xb-mono">{secret.command}</code><button type="button" className="xb-user-secondary" onClick={() => copy(secret.command!)}>复制</button></div> : null}
    </Modal> : null}
    {detail ? <Modal title={detail.machine.name} kicker={`机器 #${detail.machine.id}`} onClose={() => setDetail(null)} wide footer={<><span>负载为最近 24 小时采样。</span><div><button type="button" className="xb-primary-button" onClick={() => setDetail(null)}>关闭</button></div></>}>
      {detail.error ? <div className="xb-editor-error" role="alert">{detail.error}</div> : null}
      <h4 className="xb-ops-subtitle">所属节点</h4>
      {detail.nodes === null ? <p className="xb-ops-muted">加载中…</p> : detail.nodes.length === 0 ? <p className="xb-ops-muted">暂无节点绑定到此机器。</p> : <div className="xb-history-list">{detail.nodes.map((n) => <article key={n.id} className="xb-history-item"><div><strong>#{n.id} {n.name}</strong><span>{n.type} · {n.enabled ? '启用' : '停用'} · {n.show ? '显示' : '隐藏'}</span></div></article>)}</div>}
      <h4 className="xb-ops-subtitle">负载历史</h4>
      {detail.history === null ? <p className="xb-ops-muted">加载中…</p> : detail.history.length === 0 ? <p className="xb-ops-muted">最近 24 小时没有负载上报。</p> : <>
        <div className="xb-ops-bars" aria-label="CPU 使用率">{detail.history.map((h) => <div key={h.recorded_at} title={`${epochTime(h.recorded_at)} CPU ${h.cpu.toFixed(1)}%`}><i style={{ height: `${Math.max(2, Math.min(100, h.cpu))}%` }} /></div>)}</div>
        {(() => { const last = detail.history[detail.history.length - 1]; return <p className="xb-ops-muted">最新：CPU {last.cpu.toFixed(1)}% · 内存 {fmtBytes(last.mem_used)} / {fmtBytes(last.mem_total)} · 磁盘 {fmtBytes(last.disk_used)} / {fmtBytes(last.disk_total)} · ↓{fmtBytes(last.net_in_speed)}/s ↑{fmtBytes(last.net_out_speed)}/s</p> })()}
      </>}
    </Modal> : null}
  </div>
}
