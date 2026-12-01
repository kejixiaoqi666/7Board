import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react'
import { NODE_TYPES, batchServerNodes, copyServerNode, dropServerNode, fetchMachines, fetchServerGroups, fetchServerNodes, fetchServerRoutes, generateEchKey, resetServerNodeTraffic, saveServerNode, sortServerNodes, updateServerNode, updateServerNodeTrafficMode, type XboardAdminApi, type XboardMachine, type XboardNodeType, type XboardRateRange, type XboardServerGroup, type XboardServerNode, type XboardServerNodeInput, type XboardServerRoute } from '@sevenboard/admin-api'
import { Modal, NoticeBar, epochTime, opsErrorText, type Notice } from '../ops/common'
import { DEFAULTS, SCHEMA, get, set, type Field } from './nodeSchema'

const err = (e: unknown) => opsErrorText(e, '节点管理', 'owner')
const TYPE_LABEL: Record<XboardNodeType, string> = { vless: 'VLESS', vmess: 'VMess', trojan: 'Trojan', shadowsocks: 'Shadowsocks', hysteria: 'Hysteria', tuic: 'TUIC', anytls: 'AnyTLS', socks: 'SOCKS', naive: 'Naive', http: 'HTTP', mieru: 'Mieru' }
const STATUS: Record<number, [string, string]> = { 0: ['离线', ''], 1: ['在线·无推送', 'is-0'], 2: ['正常', 'is-3'] }

type Form = Omit<XboardServerNodeInput, 'tags' | 'excludes' | 'ips' | 'custom_outbounds' | 'custom_routes' | 'cert_config' | 'protocol_settings' | 'server_port' | 'rate'> & {
  tags: string; excludes: string; ips: string; custom_outbounds: string; custom_routes: string; cert_config: string; server_port: string; rate: string; ps: Record<string, unknown>; psRaw: string | null
}
const lines = (v: string) => v.split(/[\n,]/).map((s) => s.trim()).filter(Boolean)
const blank = (type: XboardNodeType = 'vless'): Form => ({ type, name: '', host: '', port: '443', server_port: '443', rate: '1', show: false, enabled: true, machine_id: null, parent_id: null, group_ids: [], route_ids: [], tags: '', excludes: '', ips: '', rate_time_enable: false, rate_time_ranges: [], custom_outbounds: '', custom_routes: '', cert_config: '', ps: { ...DEFAULTS[type] }, psRaw: null, code: '' })
const fromNode = (n: XboardServerNode): Form => ({ id: n.id, type: n.type, name: n.name, host: n.host, port: n.port, server_port: String(n.server_port), rate: String(n.rate), show: n.show, enabled: n.enabled, machine_id: n.machine_id, parent_id: n.parent_id, group_ids: n.group_ids, route_ids: n.route_ids, tags: n.tags.join(', '), excludes: n.excludes.join('\n'), ips: n.ips.join('\n'), rate_time_enable: n.rate_time_enable, rate_time_ranges: n.rate_time_ranges, custom_outbounds: n.custom_outbounds.length ? JSON.stringify(n.custom_outbounds, null, 2) : '', custom_routes: n.custom_routes.length ? JSON.stringify(n.custom_routes, null, 2) : '', cert_config: n.cert_config ? JSON.stringify(n.cert_config, null, 2) : '', ps: n.protocol_settings, psRaw: null, code: n.code ?? '' })

function toInput(f: Form): XboardServerNodeInput | string {
  const json = (v: string, label: string, array: boolean) => { if (!v.trim()) return array ? [] : null; try { const p = JSON.parse(v); if (array ? !Array.isArray(p) : (!p || typeof p !== 'object' || Array.isArray(p))) throw new Error(); return p } catch { throw new Error(`${label}需为 JSON ${array ? '数组' : '对象'}。`) } }
  try {
    let ps = f.ps
    if (f.psRaw !== null) { const p = json(f.psRaw, '协议配置', false); ps = (p as Record<string, unknown>) ?? {} }
    for (const field of SCHEMA[f.type]) if (field.required && (field.showIf ? field.showIf(ps) : true) && (get(ps, field.path) === undefined || get(ps, field.path) === '')) return `请填写「${field.label}」。`
    const serverPort = Number(f.server_port), rate = Number(f.rate)
    if (!Number.isInteger(serverPort) || serverPort < 1 || serverPort > 65535) return '服务端口需为 1-65535。'
    if (!Number.isFinite(rate) || rate < 0) return '倍率需为非负数。'
    return { id: f.id, type: f.type, name: f.name, host: f.host, port: f.port, server_port: serverPort, rate, show: f.show, enabled: f.enabled, machine_id: f.machine_id, parent_id: f.parent_id, group_ids: f.group_ids, route_ids: f.route_ids,
      tags: lines(f.tags), excludes: lines(f.excludes), ips: lines(f.ips), rate_time_enable: f.rate_time_enable, rate_time_ranges: f.rate_time_ranges,
      custom_outbounds: json(f.custom_outbounds, '自定义出站', true) as unknown[], custom_routes: json(f.custom_routes, '自定义路由', true) as unknown[], cert_config: json(f.cert_config, '证书配置', false) as Record<string, unknown> | null, protocol_settings: ps, code: f.code }
  } catch (e) { return e instanceof Error ? e.message : '输入有误。' }
}

function FieldInput({ field, ps, onChange }: { field: Field; ps: Record<string, unknown>; onChange: (v: unknown) => void }) {
  const value = get(ps, field.path)
  const label = <span>{field.label}{field.required ? <b> *</b> : null}</span>
  if (field.kind === 'bool') return <label className="xb-checkbox"><input type="checkbox" checked={value === true || value === 1} onChange={(e) => onChange(e.target.checked)} />{label}</label>
  if (field.kind === 'select') return <label>{label}<select value={value === undefined || value === null ? '' : String(value)} onChange={(e) => { const opt = field.options!.find(([k]) => String(k) === e.target.value); onChange(opt ? opt[0] : undefined) }}>{field.required ? null : <option value="">（默认）</option>}{field.options!.map(([k, v]) => <option key={String(k)} value={String(k)}>{v}</option>)}</select></label>
  if (field.kind === 'number') return <label>{label}<input inputMode="numeric" value={value === undefined || value === null ? '' : String(value)} onChange={(e) => onChange(e.target.value.trim() === '' ? undefined : Number.isFinite(Number(e.target.value)) ? Number(e.target.value) : e.target.value)} /></label>
  if (field.kind === 'list') return <label className="xb-form-wide">{label}<textarea rows={2} value={Array.isArray(value) ? value.join('\n') : ''} onChange={(e) => onChange(lines(e.target.value))} /></label>
  if (field.kind === 'json') return <JsonField label={field.label} value={value} placeholder={field.placeholder} onChange={onChange} />
  return <label>{label}<input value={typeof value === 'string' ? value : value === undefined || value === null ? '' : String(value)} placeholder={field.placeholder} onChange={(e) => onChange(e.target.value)} /></label>
}
function JsonField({ label, value, placeholder, onChange }: { label: string; value: unknown; placeholder?: string; onChange: (v: unknown) => void }) {
  const [text, setText] = useState(value === undefined ? '' : JSON.stringify(value, null, 2))
  const [bad, setBad] = useState(false)
  return <label className="xb-form-wide">{<span>{label}{bad ? <b> JSON 无效</b> : null}</span>}<textarea rows={3} className="xb-mono" value={text} placeholder={placeholder} onChange={(e) => { setText(e.target.value); if (!e.target.value.trim()) { setBad(false); onChange(undefined); return } try { onChange(JSON.parse(e.target.value)); setBad(false) } catch { setBad(true) } }} /></label>
}

export function NodesPage({ api }: { api: XboardAdminApi }) {
  const [nodes, setNodes] = useState<XboardServerNode[] | null>(null)
  const [groups, setGroups] = useState<XboardServerGroup[]>([])
  const [routes, setRoutes] = useState<XboardServerRoute[]>([])
  const [machines, setMachines] = useState<XboardMachine[]>([])
  const [error, setError] = useState<unknown>(null)
  const [busy, setBusy] = useState(false)
  const [notice, setNotice] = useState<Notice>(null)
  const [form, setForm] = useState<Form | null>(null)
  const [formError, setFormError] = useState<string | null>(null)
  const [selected, setSelected] = useState<number[]>([])
  const [filter, setFilter] = useState('')
  const [typeFilter, setTypeFilter] = useState<XboardNodeType | ''>('')
  const [dirtyOrder, setDirtyOrder] = useState(false)
  const [ech, setEch] = useState<{ key: string; config: string } | null>(null)

  const load = useCallback(async () => {
    setBusy(true); setError(null)
    try { setNodes(await fetchServerNodes(api)); setDirtyOrder(false); setSelected([]) } catch (e) { setError(e) } finally { setBusy(false) }
    Promise.all([fetchServerGroups(api), fetchServerRoutes(api), fetchMachines(api)]).then(([g, r, m]) => { setGroups(g); setRoutes(r); setMachines(m) }, () => undefined)
  }, [api])
  useEffect(() => { void load() }, [load])
  const visible = useMemo(() => (nodes ?? []).filter((n) => (!typeFilter || n.type === typeFilter) && (!filter.trim() || `${n.id} ${n.name} ${n.host} ${n.tags.join(' ')}`.toLowerCase().includes(filter.trim().toLowerCase()))), [nodes, filter, typeFilter])
  const run = async (fn: () => Promise<unknown>, text: string) => { setBusy(true); setNotice(null); try { await fn(); setNotice({ tone: 'ok', text }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(false) } }
  const submit = async (e: FormEvent) => {
    e.preventDefault(); if (!form) return
    const input = toInput(form); if (typeof input === 'string') { setFormError(input); return }
    setBusy(true); setFormError(null)
    try { await saveServerNode(api, input); setForm(null); setNotice({ tone: 'ok', text: form.id ? `节点「${form.name}」已更新。` : `节点「${form.name}」已创建。` }); await load() } catch (cause) { setFormError(err(cause)) } finally { setBusy(false) }
  }
  const move = (id: number, delta: number) => setNodes((list) => { if (!list) return list; const i = list.findIndex((n) => n.id === id); const j = i + delta; if (i < 0 || j < 0 || j >= list.length) return list; const next = [...list]; [next[i], next[j]] = [next[j], next[i]]; setDirtyOrder(true); return next })
  const setF = <K extends keyof Form>(k: K, v: Form[K]) => setForm((f) => (f ? { ...f, [k]: v } : f))
  const toggleId = (k: 'group_ids' | 'route_ids', id: number) => setForm((f) => (f ? { ...f, [k]: f[k].includes(id) ? f[k].filter((x) => x !== id) : [...f[k], id] } : f))
  const batch = (action: Parameters<typeof batchServerNodes>[1], label: string) => { if (selected.length === 0) return; if ((action === 'delete' || action === 'resetTraffic') && !window.confirm(`确认对选中的 ${selected.length} 个节点执行「${label}」？`)) return; void run(() => batchServerNodes(api, action, selected), `已对 ${selected.length} 个节点执行「${label}」。`) }
  const genEch = async () => { const name = form ? (String(get(form.ps, 'tls_settings.server_name') ?? get(form.ps, 'tls.server_name') ?? '') || form.host) : ''; try { setEch(await generateEchKey(api, name || 'ech.example.com')) } catch (cause) { setFormError(err(cause)) } }
  const applyEch = (base: 'tls_settings' | 'tls') => { if (!form || !ech) return; let ps = set(form.ps, `${base}.ech.enabled`, true); ps = set(ps, `${base}.ech.config`, ech.config); ps = set(ps, `${base}.ech.key`, ech.key); setForm({ ...form, ps, psRaw: null }); setEch(null) }

  const row = (n: XboardServerNode, i: number) => {
    const [label, cls] = STATUS[n.available_status] ?? STATUS[0]
    return <tr key={n.id}>
      <td className="xb-select-column"><input type="checkbox" checked={selected.includes(n.id)} onChange={() => setSelected((s) => s.includes(n.id) ? s.filter((x) => x !== n.id) : [...s, n.id])} aria-label={`选择 ${n.name}`} /></td>
      <td data-label="排序"><div className="xb-user-actions"><button type="button" onClick={() => move(n.id, -1)} disabled={i === 0 || busy || !!filter || !!typeFilter} aria-label="上移">↑</button><button type="button" onClick={() => move(n.id, 1)} disabled={busy || !!filter || !!typeFilter || i === (nodes?.length ?? 0) - 1} aria-label="下移">↓</button></div></td>
      <td data-label="节点"><strong>#{n.id} {n.name}</strong><small>{TYPE_LABEL[n.type]} · {n.host}:{n.port}{n.parent ? ` · 父 #${n.parent.id}` : ''}</small></td>
      <td data-label="状态"><span className={`xb-order-status ${cls}`}>{label}</span><small>{n.online} 在线 · {epochTime(n.last_check_at)}</small><small>流量：{n.traffic_mode === 'batch_v1' ? '批次' : n.traffic_mode === 'mixed' ? '混合' : '旧式'}</small></td>
      <td data-label="倍率">×{n.rate}{n.rate_time_enable ? <small>分时倍率</small> : null}</td>
      <td data-label="权限组">{n.groups.map((g) => g.name).join('、') || '—'}{n.tags.length ? <small>{n.tags.join(' · ')}</small> : null}</td>
      <td data-label="显示"><label className="xb-switch"><input type="checkbox" checked={n.show} disabled={busy} onChange={(e) => void run(() => updateServerNode(api, n.id, { show: e.target.checked }), `节点「${n.name}」已${e.target.checked ? '显示' : '隐藏'}。`)} /><span>{n.show ? '显示' : '隐藏'}</span></label></td>
      <td data-label="启用"><label className="xb-switch"><input type="checkbox" checked={n.enabled} disabled={busy} onChange={(e) => void run(() => updateServerNode(api, n.id, { enabled: e.target.checked }), `节点「${n.name}」已${e.target.checked ? '启用' : '停用'}。`)} /><span>{n.enabled ? '启用' : '停用'}</span></label></td>
      <td><div className="xb-user-actions"><button type="button" onClick={() => { setForm(fromNode(n)); setFormError(null) }}>编辑</button><button type="button" onClick={() => { const next = n.traffic_mode === 'batch_v1' ? 'legacy' : 'batch_v1'; if (n.traffic_mode === 'mixed' || window.confirm(`节点「${n.name}」将切换为${next === 'batch_v1' ? '批次' : '旧式'}流量模式。请确认已停止节点并完成未清批次对账。`)) void run(() => updateServerNodeTrafficMode(api, n.id, next), `节点「${n.name}」已切换为${next === 'batch_v1' ? '批次' : '旧式'}流量模式。`) }} disabled={busy || n.traffic_mode === 'mixed'}>{n.traffic_mode === 'batch_v1' ? '切回旧式' : '切到批次'}</button><button type="button" onClick={() => void run(() => copyServerNode(api, n.id), `已复制节点「${n.name}」。`)}>复制</button><button type="button" onClick={() => { if (window.confirm(`重置节点「${n.name}」的流量统计？`)) void run(() => resetServerNodeTraffic(api, n.id), '节点流量已重置。') }}>重置流量</button><button type="button" onClick={() => { if (window.confirm(`确认删除节点「${n.name}」？`)) void run(() => dropServerNode(api, n.id), `节点「${n.name}」已删除。`) }}>删除</button></div></td>
    </tr>
  }
  return <div className="xb-nodes-page">
    <div className="xb-page-title-row"><div><h2>节点管理</h2><p>按 XBoard 节点模型管理协议配置、权限组、路由、父节点、倍率与展示；秘密字段以 [REDACTED] 显示，保存时保持原值。</p></div><div className="xb-nodes-head-actions"><span className="xb-owner-badge">仅 Owner 可管理</span>{dirtyOrder ? <button type="button" className="xb-user-secondary" onClick={() => void run(() => sortServerNodes(api, (nodes ?? []).map((n) => n.id)), '节点排序已保存。')} disabled={busy}>保存排序</button> : null}<button className="xb-user-secondary" type="button" onClick={() => void load()} disabled={busy}>刷新</button><button className="xb-primary-button" type="button" onClick={() => { setForm(blank()); setFormError(null) }}>新增节点</button></div></div>
    <NoticeBar notice={notice} />
    <div className="xb-order-filters"><label><span>搜索</span><input value={filter} onChange={(e) => setFilter(e.target.value)} placeholder="ID / 名称 / 地址 / 标签" /></label><label><span>类型</span><select value={typeFilter} onChange={(e) => setTypeFilter(e.target.value as XboardNodeType | '')}><option value="">全部</option>{NODE_TYPES.map((t) => <option key={t} value={t}>{TYPE_LABEL[t]}</option>)}</select></label>
      {selected.length ? <div className="xb-order-filter-actions"><span className="xb-users-total">已选 {selected.length}</span><button type="button" className="xb-user-secondary" onClick={() => batch('show', '显示')}>显示</button><button type="button" className="xb-user-secondary" onClick={() => batch('hide', '隐藏')}>隐藏</button><button type="button" className="xb-user-secondary" onClick={() => batch('enable', '启用')}>启用</button><button type="button" className="xb-user-secondary" onClick={() => batch('disable', '停用')}>停用</button><button type="button" className="xb-user-secondary" onClick={() => batch('resetTraffic', '重置流量')}>重置流量</button><button type="button" className="xb-user-secondary" onClick={() => batch('delete', '删除')}>删除</button></div> : null}</div>
    {error ? <div className="xb-users-error" role="alert"><strong>无法加载节点</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
    {!nodes && !error ? <div className="xb-users-state" role="status">正在加载节点…</div> : null}
    {nodes && visible.length === 0 ? <div className="xb-users-state"><strong>暂无节点</strong><span>{nodes.length ? '没有符合筛选条件的节点。' : '点击「新增节点」创建第一个节点。'}</span></div> : null}
    {nodes && visible.length > 0 ? <section className="xb-nodes-table-card"><div className="xb-nodes-table-scroll"><table className="xb-nodes-table xb-table-stack"><thead><tr><th className="xb-select-column"><input type="checkbox" aria-label="全选" checked={visible.every((n) => selected.includes(n.id))} onChange={(e) => setSelected(e.target.checked ? visible.map((n) => n.id) : [])} /></th><th>排序</th><th>节点</th><th>状态</th><th>倍率</th><th>权限组 / 标签</th><th>显示</th><th>启用</th><th>操作</th></tr></thead><tbody>{visible.map(row)}</tbody></table></div></section> : null}
    {form ? <Modal title={form.id ? `编辑节点 #${form.id}` : '新增节点'} kicker={TYPE_LABEL[form.type]} wide onClose={() => !busy && setForm(null)} onSubmit={submit} footer={<><span>保存后节点配置版本 +1，节点下次拉取生效。</span><div><button type="button" className="xb-user-secondary" onClick={() => setForm(null)} disabled={busy}>取消</button><button type="submit" className="xb-primary-button" disabled={busy}>{busy ? '保存中…' : '保存'}</button></div></>}>
      <h4 className="xb-ops-subtitle">基础信息</h4>
      <div className="xb-form-grid">
        <label><span>协议类型 <b>*</b></span><select value={form.type} disabled={!!form.id} onChange={(e) => { const t = e.target.value as XboardNodeType; setForm({ ...form, type: t, ps: { ...DEFAULTS[t] }, psRaw: null }) }}>{NODE_TYPES.map((t) => <option key={t} value={t}>{TYPE_LABEL[t]}</option>)}</select></label>
        <label><span>节点名称 <b>*</b></span><input value={form.name} maxLength={160} onChange={(e) => setF('name', e.target.value)} required /></label>
        <label><span>节点地址 <b>*</b></span><input value={form.host} onChange={(e) => setF('host', e.target.value)} placeholder="域名或 IP" required /></label>
        <label><span>连接端口 <b>*</b></span><input value={form.port} onChange={(e) => setF('port', e.target.value)} placeholder="443 或 20000-30000" required /></label>
        <label><span>服务端口 <b>*</b></span><input inputMode="numeric" value={form.server_port} onChange={(e) => setF('server_port', e.target.value)} required /></label>
        <label><span>倍率 <b>*</b></span><input inputMode="decimal" value={form.rate} onChange={(e) => setF('rate', e.target.value)} required /></label>
        <label><span>标签（逗号分隔）</span><input value={form.tags} onChange={(e) => setF('tags', e.target.value)} /></label>
        <label><span>机器</span><select value={form.machine_id ?? ''} onChange={(e) => setF('machine_id', e.target.value ? Number(e.target.value) : null)}><option value="">不绑定</option>{machines.map((m) => <option key={m.id} value={m.id}>#{m.id} {m.name}</option>)}</select></label>
        <label><span>父节点</span><select value={form.parent_id ?? ''} onChange={(e) => setF('parent_id', e.target.value ? Number(e.target.value) : null)}><option value="">无</option>{(nodes ?? []).filter((n) => n.id !== form.id).map((n) => <option key={n.id} value={n.id}>#{n.id} {n.name}</option>)}</select></label>
        <label><span>自定义节点 ID（code）</span><input value={form.code ?? ''} onChange={(e) => setF('code', e.target.value)} /></label>
      </div>
      <fieldset className="xb-ops-chips"><legend>状态</legend><label><input type="checkbox" checked={form.show} onChange={(e) => setF('show', e.target.checked)} />对用户显示</label><label><input type="checkbox" checked={form.enabled} onChange={(e) => setF('enabled', e.target.checked)} />启用</label></fieldset>
      <fieldset className="xb-ops-chips"><legend>权限组</legend>{groups.length === 0 ? <span className="xb-ops-muted">暂无权限组，可在「权限组管理」中创建。</span> : groups.map((g) => <label key={g.id}><input type="checkbox" checked={form.group_ids.includes(g.id)} onChange={() => toggleId('group_ids', g.id)} />{g.name}</label>)}</fieldset>
      <fieldset className="xb-ops-chips"><legend>路由（按勾选顺序下发）</legend>{routes.length === 0 ? <span className="xb-ops-muted">暂无路由。</span> : routes.map((r) => <label key={r.id}><input type="checkbox" checked={form.route_ids.includes(r.id)} onChange={() => toggleId('route_ids', r.id)} />{r.remarks}{form.route_ids.includes(r.id) ? ` (${form.route_ids.indexOf(r.id) + 1})` : ''}</label>)}</fieldset>
      <h4 className="xb-ops-subtitle">协议配置 · {TYPE_LABEL[form.type]} <button type="button" className="xb-user-secondary" onClick={() => setForm({ ...form, psRaw: form.psRaw === null ? JSON.stringify(form.ps, null, 2) : null })}>{form.psRaw === null ? '编辑原始 JSON' : '返回表单'}</button>{['vless', 'vmess', 'socks', 'http', 'hysteria', 'tuic', 'anytls'].includes(form.type) ? <button type="button" className="xb-user-secondary" onClick={() => void genEch()}>生成 ECH 密钥</button> : null}</h4>
      {form.psRaw !== null ? <label className="xb-form-wide xb-ops-block"><span>protocol_settings（JSON 对象）</span><textarea rows={12} className="xb-mono" value={form.psRaw} onChange={(e) => setF('psRaw', e.target.value)} /></label>
        : <div className="xb-form-grid">{SCHEMA[form.type].filter((f) => !f.showIf || f.showIf(form.ps)).map((f) => <FieldInput key={`${form.type}:${f.path}`} field={f} ps={form.ps} onChange={(v) => setForm((cur) => (cur ? { ...cur, ps: set(cur.ps, f.path, v) } : cur))} />)}</div>}
      {ech ? <div className="xb-ops-secret"><span>已生成 ECH（public_name 取自 SNI/地址）</span><code className="xb-mono">{ech.config}</code><div className="xb-user-actions"><button type="button" onClick={() => applyEch(['hysteria', 'tuic', 'anytls'].includes(form.type) ? 'tls' : 'tls_settings')}>填入 ECH 配置</button><button type="button" onClick={() => setEch(null)}>放弃</button></div></div> : null}
      <h4 className="xb-ops-subtitle">倍率时段</h4>
      <fieldset className="xb-ops-chips"><legend>分时倍率</legend><label><input type="checkbox" checked={form.rate_time_enable} onChange={(e) => setF('rate_time_enable', e.target.checked)} />启用</label></fieldset>
      {form.rate_time_enable ? <div className="xb-ops-ranges">{form.rate_time_ranges.map((r, i) => <div key={i} className="xb-ops-range"><input type="time" value={r.start} onChange={(e) => setF('rate_time_ranges', form.rate_time_ranges.map((x, j) => j === i ? { ...x, start: e.target.value } : x))} aria-label="开始" /><span>—</span><input type="time" value={r.end} onChange={(e) => setF('rate_time_ranges', form.rate_time_ranges.map((x, j) => j === i ? { ...x, end: e.target.value } : x))} aria-label="结束" /><input inputMode="decimal" value={String(r.rate)} onChange={(e) => setF('rate_time_ranges', form.rate_time_ranges.map((x, j) => j === i ? { ...x, rate: Number(e.target.value) } : x))} aria-label="倍率" /><button type="button" className="xb-user-secondary" onClick={() => setF('rate_time_ranges', form.rate_time_ranges.filter((_, j) => j !== i))}>移除</button></div>)}<button type="button" className="xb-user-secondary" onClick={() => setF('rate_time_ranges', [...form.rate_time_ranges, { start: '00:00', end: '08:00', rate: 1 } as XboardRateRange])}>添加时段</button></div> : null}
      <details className="xb-ops-details"><summary>高级（排除地区、IP、自定义出站/路由、证书）</summary>
        <div className="xb-form-grid">
          <label><span>排除（每行一个）</span><textarea rows={3} value={form.excludes} onChange={(e) => setF('excludes', e.target.value)} /></label>
          <label><span>IP 列表（每行一个）</span><textarea rows={3} value={form.ips} onChange={(e) => setF('ips', e.target.value)} /></label>
        </div>
        <label className="xb-form-wide xb-ops-block"><span>自定义出站（JSON 数组）</span><textarea rows={4} className="xb-mono" value={form.custom_outbounds} onChange={(e) => setF('custom_outbounds', e.target.value)} /></label>
        <label className="xb-form-wide xb-ops-block"><span>自定义路由（JSON 数组）</span><textarea rows={4} className="xb-mono" value={form.custom_routes} onChange={(e) => setF('custom_routes', e.target.value)} /></label>
        <label className="xb-form-wide xb-ops-block"><span>证书配置（JSON 对象，私钥请用 *_ref 引用）</span><textarea rows={4} className="xb-mono" value={form.cert_config} onChange={(e) => setF('cert_config', e.target.value)} /></label>
      </details>
      {formError ? <div className="xb-editor-error" role="alert">{formError}</div> : null}
    </Modal> : null}
  </div>
}
