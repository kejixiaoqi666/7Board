import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { deleteGiftCode, deleteGiftTemplate, fetchGiftCodes, fetchGiftStatistics, fetchGiftTemplates, fetchGiftUsages, generateGiftCodes, generateGiftCodesCsv, saveGiftTemplate, toggleGiftCode, updateGiftCode, type XboardAdminApi, type XboardGiftCode, type XboardGiftStats, type XboardGiftTemplate, type XboardGiftType, type XboardGiftUsage, type XboardPage, type XboardPlan } from '@sevenboard/admin-api'
import { fmtBytes } from '../../lib/format'
import { Modal, NoticeBar, Pager, downloadText, epochTime, fromLocalInput, intOrNull, opsErrorText, toLocalInput, type Notice } from '../ops/common'

const err = (e: unknown) => opsErrorText(e, '礼品卡管理', 'giftcard.manage')
const TYPE: Record<number, string> = { 1: '通用礼品卡', 2: '套餐礼品卡', 3: '盲盒礼品卡' }
const CODE_STATUS: Record<number, string> = { 0: '未使用', 1: '已使用', 2: '已过期', 3: '已禁用' }
const PAGE_SIZE = 20
const GIB = 1024 ** 3
type Tab = 'templates' | 'codes' | 'usages' | 'stats'

function rewardText(r: Record<string, unknown>, plans: XboardPlan[]): string {
  const parts: string[] = []
  if (Number(r.balance) > 0) parts.push(`余额 ¥${(Number(r.balance) / 100).toFixed(2)}`)
  if (Number(r.transfer_enable) > 0) parts.push(`流量 ${fmtBytes(Number(r.transfer_enable))}`)
  if (Number(r.expire_days) > 0) parts.push(`延期 ${r.expire_days} 天`)
  if (Number(r.device_limit) > 0) parts.push(`设备 +${r.device_limit}`)
  if (r.reset_package === true || r.reset_package === 1) parts.push('重置流量')
  if (Number(r.plan_id) > 0) parts.push(`套餐 ${plans.find((p) => p.id === Number(r.plan_id))?.name ?? `#${r.plan_id}`}${Number(r.plan_validity_days) > 0 ? ` ${r.plan_validity_days} 天` : ''}`)
  if (Array.isArray(r.random_rewards)) parts.push(`随机奖励 ${r.random_rewards.length} 项`)
  return parts.join('，') || '—'
}

type TplForm = { id?: number; name: string; description: string; type: XboardGiftType; status: boolean; sort: string; balance: string; trafficGib: string; expireDays: string; deviceLimit: string; resetPackage: boolean; planId: string; planDays: string; randomJson: string; maxPerUser: string; cooldownHours: string; newUserOnly: boolean; newUserMaxDays: string; paidUserOnly: boolean; requireInvite: boolean }
const blankTpl = (): TplForm => ({ name: '', description: '', type: 1, status: true, sort: '0', balance: '', trafficGib: '', expireDays: '', deviceLimit: '', resetPackage: false, planId: '', planDays: '', randomJson: '[]', maxPerUser: '', cooldownHours: '', newUserOnly: false, newUserMaxDays: '', paidUserOnly: false, requireInvite: false })
const s = (v: unknown) => (v === undefined || v === null ? '' : String(v))
function tplForm(t: XboardGiftTemplate): TplForm {
  const r = t.rewards, c = t.conditions, l = t.limits
  return { id: t.id, name: t.name, description: t.description ?? '', type: t.type, status: t.status, sort: String(t.sort), balance: Number(r.balance) > 0 ? (Number(r.balance) / 100).toFixed(2) : '', trafficGib: Number(r.transfer_enable) > 0 ? String(Number(r.transfer_enable) / GIB) : '', expireDays: s(r.expire_days), deviceLimit: s(r.device_limit), resetPackage: r.reset_package === true || r.reset_package === 1, planId: s(r.plan_id), planDays: s(r.plan_validity_days), randomJson: JSON.stringify(r.random_rewards ?? [], null, 2), maxPerUser: s(l.max_use_per_user), cooldownHours: s(l.cooldown_hours), newUserOnly: c.new_user_only === true, newUserMaxDays: s(c.new_user_max_days), paidUserOnly: c.paid_user_only === true, requireInvite: c.require_invite === true }
}
function tplInput(f: TplForm) {
  if (!f.name.trim()) return '请填写模板名称。'
  const rewards: Record<string, unknown> = {}
  const int = (v: string, label: string) => { const n = intOrNull(v); if (n === 'invalid') throw new Error(`${label}需为非负整数。`); return n }
  try {
    if (f.balance.trim()) { if (!/^\d+(\.\d{1,2})?$/.test(f.balance.trim())) return '余额格式有误（元）。'; rewards.balance = Math.round(Number(f.balance) * 100) }
    if (f.trafficGib.trim()) { const g = Number(f.trafficGib); if (!Number.isFinite(g) || g < 0) return '流量格式有误（GiB）。'; rewards.transfer_enable = Math.round(g * GIB) }
    const exp = int(f.expireDays, '延期天数'); if (exp) rewards.expire_days = exp
    const dev = int(f.deviceLimit, '设备数'); if (dev) rewards.device_limit = dev
    if (f.resetPackage) rewards.reset_package = true
    if (f.type === 2) { const p = int(f.planId, '套餐'); if (!p) return '套餐礼品卡需要选择套餐。'; rewards.plan_id = p; const d = int(f.planDays, '套餐天数'); if (d) rewards.plan_validity_days = d }
    if (f.type === 3) { let parsed: unknown; try { parsed = JSON.parse(f.randomJson || '[]') } catch { return '随机奖励需为 JSON 数组。' } if (!Array.isArray(parsed) || parsed.length === 0) return '盲盒礼品卡需配置至少一项随机奖励（含 weight）。'; rewards.random_rewards = parsed }
    const limits: Record<string, unknown> = {}
    const mpu = int(f.maxPerUser, '每人次数'); if (mpu) limits.max_use_per_user = mpu
    const cd = int(f.cooldownHours, '冷却小时'); if (cd) limits.cooldown_hours = cd
    const conditions: Record<string, unknown> = {}
    if (f.newUserOnly) { conditions.new_user_only = true; const d = int(f.newUserMaxDays, '新用户天数'); if (d) conditions.new_user_max_days = d }
    if (f.paidUserOnly) conditions.paid_user_only = true
    if (f.requireInvite) conditions.require_invite = true
    const sort = int(f.sort, '排序')
    return { id: f.id, name: f.name.trim(), description: f.description, type: f.type, status: f.status, sort: sort ?? 0, rewards, limits, conditions }
  } catch (e) { return e instanceof Error ? e.message : '输入有误。' }
}

export function GiftCardPage({ api }: { api: XboardAdminApi }) {
  const [tab, setTab] = useState<Tab>('templates')
  const [notice, setNotice] = useState<Notice>(null)
  const [plans, setPlans] = useState<XboardPlan[]>([])
  const [templates, setTemplates] = useState<XboardGiftTemplate[]>([])
  const [codeFilter, setCodeFilter] = useState<{ template_id?: number; batch_id?: string }>({})
  useEffect(() => { api.fetchPlans().then(setPlans, () => setPlans([])) }, [api])
  const loadTemplateOptions = useCallback(() => fetchGiftTemplates(api, { per_page: 500 }).then((p) => setTemplates(p.data), () => undefined), [api])
  useEffect(() => { void loadTemplateOptions() }, [loadTemplateOptions])
  const showCodes = (filter: { template_id?: number; batch_id?: string }) => { setCodeFilter(filter); setTab('codes') }
  return <div className="xb-orders-page">
    <div className="xb-page-title-row"><div><h2>礼品卡管理</h2><p>配置礼品卡模板、批量生成兑换码并跟踪使用情况；模板变更不会影响已生成兑换码的奖励快照。</p></div><div className="xb-users-head-actions"><span className="xb-permission-badge">giftcard.manage</span></div></div>
    <div className="xb-order-tabs" role="tablist">{([['templates', '模板'], ['codes', '兑换码'], ['usages', '使用记录'], ['stats', '统计']] as Array<[Tab, string]>).map(([k, v]) => <button key={k} type="button" role="tab" aria-selected={tab === k} className={tab === k ? 'is-active' : ''} onClick={() => setTab(k)}>{v}</button>)}</div>
    <NoticeBar notice={notice} />
    {tab === 'templates' ? <TemplatesTab api={api} plans={plans} setNotice={setNotice} onChanged={loadTemplateOptions} onShowCodes={showCodes} /> : null}
    {tab === 'codes' ? <CodesTab api={api} templates={templates} filter={codeFilter} setFilter={setCodeFilter} setNotice={setNotice} /> : null}
    {tab === 'usages' ? <UsagesTab api={api} templates={templates} /> : null}
    {tab === 'stats' ? <StatsTab api={api} /> : null}
  </div>
}

function useList<T>(fetcher: () => Promise<XboardPage<T>>) {
  const [page, setPage] = useState<XboardPage<T> | null>(null)
  const [phase, setPhase] = useState<'loading' | 'ready' | 'error'>('loading')
  const [error, setError] = useState<unknown>(null)
  const load = useCallback(async () => { setPhase('loading'); setError(null); try { setPage(await fetcher()); setPhase('ready') } catch (e) { setError(e); setPhase('error') } }, [fetcher])
  useEffect(() => { void load() }, [load])
  return { page, phase, error, load }
}
function ListState({ phase, error, empty, onRetry, children }: { phase: string; error: unknown; empty: boolean; onRetry: () => void; children: React.ReactNode }) {
  if (phase === 'error') return <div className="xb-users-error" role="alert"><strong>加载失败</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={onRetry}>重试</button></div>
  if (phase === 'loading' && empty) return <div className="xb-users-state" role="status">正在加载…</div>
  if (empty) return <div className="xb-users-state"><strong>暂无数据</strong></div>
  return <>{children}</>
}

function TemplatesTab({ api, plans, setNotice, onChanged, onShowCodes }: { api: XboardAdminApi; plans: XboardPlan[]; setNotice: (n: Notice) => void; onChanged: () => void; onShowCodes: (f: { template_id?: number; batch_id?: string }) => void }) {
  const [current, setCurrent] = useState(1)
  const fetcher = useCallback(() => fetchGiftTemplates(api, { page: current, per_page: PAGE_SIZE }), [api, current])
  const { page, phase, error, load } = useList(fetcher)
  const [form, setForm] = useState<TplForm | null>(null)
  const [gen, setGen] = useState<{ template: XboardGiftTemplate; count: string; prefix: string; expires: string; maxUsage: string; csv: boolean } | null>(null)
  const [formError, setFormError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const set = <K extends keyof TplForm>(k: K, v: TplForm[K]) => setForm((f) => (f ? { ...f, [k]: v } : f))
  const save = async (e: FormEvent) => {
    e.preventDefault(); if (!form) return
    const input = tplInput(form); if (typeof input === 'string') { setFormError(input); return }
    setBusy(true); setFormError(null)
    try { await saveGiftTemplate(api, input); setForm(null); setNotice({ tone: 'ok', text: input.id ? '模板已更新。' : '模板已创建。' }); onChanged(); await load() } catch (cause) { setFormError(err(cause)) } finally { setBusy(false) }
  }
  const remove = async (t: XboardGiftTemplate) => {
    if (!window.confirm(`确认删除模板「${t.name}」？已生成兑换码的模板无法删除。`)) return
    try { await deleteGiftTemplate(api, t.id); setNotice({ tone: 'ok', text: `模板「${t.name}」已删除。` }); onChanged(); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) }
  }
  const toggle = async (t: XboardGiftTemplate) => {
    try { await saveGiftTemplate(api, { ...t, status: !t.status }); setNotice({ tone: 'ok', text: `模板「${t.name}」已${t.status ? '停用' : '启用'}。` }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) }
  }
  const generate = async (e: FormEvent) => {
    e.preventDefault(); if (!gen) return
    const count = intOrNull(gen.count), hours = intOrNull(gen.expires), max = intOrNull(gen.maxUsage)
    if (count === null || count === 'invalid' || count < 1 || count > 10000) { setFormError('生成数量为 1-10000。'); return }
    if (hours === 'invalid' || max === 'invalid') { setFormError('有效期与使用次数需为正整数。'); return }
    if (gen.prefix && !/^[A-Z0-9]{1,10}$/.test(gen.prefix)) { setFormError('前缀只能是 1-10 位大写字母或数字。'); return }
    setBusy(true); setFormError(null)
    const input = { template_id: gen.template.id, count, prefix: gen.prefix || undefined, expires_hours: hours, max_usage: max ?? 1 }
    try {
      if (gen.csv) { downloadText(await generateGiftCodesCsv(api, input), `gift-codes-${gen.template.id}.csv`); setNotice({ tone: 'ok', text: `已生成 ${count} 个兑换码，CSV 已下载。` }); setGen(null) }
      else { const r = await generateGiftCodes(api, input); setNotice({ tone: 'ok', text: `已生成 ${r.count} 个兑换码（批次 ${r.batch_id}）。` }); setGen(null); onShowCodes({ batch_id: r.batch_id }) }
      await load()
    } catch (cause) { setFormError(err(cause)) } finally { setBusy(false) }
  }
  const actions = (t: XboardGiftTemplate) => <div className="xb-user-actions"><button type="button" onClick={() => { setForm(tplForm(t)); setFormError(null) }}>编辑</button><button type="button" onClick={() => { setGen({ template: t, count: '10', prefix: 'GC', expires: '', maxUsage: '1', csv: false }); setFormError(null) }} disabled={!t.status}>生成兑换码</button><button type="button" onClick={() => onShowCodes({ template_id: t.id })}>兑换码</button><button type="button" onClick={() => void toggle(t)}>{t.status ? '停用' : '启用'}</button><button type="button" onClick={() => void remove(t)}>删除</button></div>
  return <>
    <div className="xb-ops-toolbar"><button type="button" className="xb-primary-button" onClick={() => { setForm(blankTpl()); setFormError(null) }}>新建模板</button><button type="button" className="xb-user-secondary" onClick={() => void load()} disabled={phase === 'loading'}>刷新</button></div>
    <ListState phase={phase} error={error} empty={!page || page.data.length === 0} onRetry={() => void load()}>{page ? <section className="xb-users-table-card">
      <div className="xb-users-table-scroll xb-orders-desktop"><table className="xb-users-table"><thead><tr><th>#</th><th>名称</th><th>类型</th><th>奖励</th><th>兑换码 / 已用</th><th>状态</th><th>操作</th></tr></thead><tbody>
        {page.data.map((t) => <tr key={t.id}><td>#{t.id}</td><td><strong>{t.name}</strong>{t.description ? <small>{t.description}</small> : null}</td><td>{TYPE[t.type]}</td><td>{rewardText(t.rewards, plans)}</td><td>{t.codes_count} / {t.used_count}</td><td><span className={`xb-order-status ${t.status ? 'is-3' : ''}`}>{t.status ? '启用' : '停用'}</span></td><td>{actions(t)}</td></tr>)}
      </tbody></table></div>
      <ul className="xb-orders-mobile">{page.data.map((t) => <li key={t.id}><div className="xb-order-card-head"><span className={`xb-order-status ${t.status ? 'is-3' : ''}`}>{t.status ? '启用' : '停用'}</span><strong>{t.name}</strong></div><div className="xb-order-card-body"><span>{TYPE[t.type]} · 兑换码 {t.codes_count} / 已用 {t.used_count}</span><span>{rewardText(t.rewards, plans)}</span></div>{actions(t)}</li>)}</ul>
      <Pager current={current} total={page.total} pageSize={PAGE_SIZE} busy={phase === 'loading'} onPage={setCurrent} />
    </section> : null}</ListState>
    {form ? <Modal title={form.id ? `编辑模板 #${form.id}` : '新建礼品卡模板'} kicker="Gift card template" onClose={() => !busy && setForm(null)} onSubmit={save} wide footer={<><span>已生成的兑换码保留生成时的奖励快照。</span><div><button type="button" className="xb-user-secondary" onClick={() => setForm(null)} disabled={busy}>取消</button><button type="submit" className="xb-primary-button" disabled={busy}>{busy ? '保存中…' : '保存'}</button></div></>}>
      <div className="xb-form-grid">
        <label><span>名称 <b>*</b></span><input value={form.name} onChange={(e) => set('name', e.target.value)} maxLength={255} required /></label>
        <label><span>类型</span><select value={form.type} onChange={(e) => set('type', Number(e.target.value) as XboardGiftType)}>{Object.entries(TYPE).map(([k, v]) => <option key={k} value={k}>{v}</option>)}</select></label>
        <label className="xb-form-wide"><span>描述</span><input value={form.description} onChange={(e) => set('description', e.target.value)} maxLength={1000} /></label>
        <label><span>余额奖励（元）</span><input inputMode="decimal" value={form.balance} onChange={(e) => set('balance', e.target.value)} /></label>
        <label><span>流量奖励（GiB）</span><input inputMode="decimal" value={form.trafficGib} onChange={(e) => set('trafficGib', e.target.value)} /></label>
        <label><span>延长有效期（天）</span><input inputMode="numeric" value={form.expireDays} onChange={(e) => set('expireDays', e.target.value)} /></label>
        <label><span>增加设备数</span><input inputMode="numeric" value={form.deviceLimit} onChange={(e) => set('deviceLimit', e.target.value)} /></label>
        {form.type === 2 ? <><label><span>赠送套餐 <b>*</b></span><select value={form.planId} onChange={(e) => set('planId', e.target.value)}><option value="">请选择</option>{plans.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}</select></label><label><span>套餐有效天数</span><input inputMode="numeric" value={form.planDays} onChange={(e) => set('planDays', e.target.value)} /></label></> : null}
        <label><span>每用户可用次数</span><input inputMode="numeric" value={form.maxPerUser} onChange={(e) => set('maxPerUser', e.target.value)} placeholder="留空不限" /></label>
        <label><span>冷却时间（小时）</span><input inputMode="numeric" value={form.cooldownHours} onChange={(e) => set('cooldownHours', e.target.value)} placeholder="留空不限" /></label>
        <label><span>排序</span><input inputMode="numeric" value={form.sort} onChange={(e) => set('sort', e.target.value)} /></label>
        {form.newUserOnly ? <label><span>新用户注册天数内</span><input inputMode="numeric" value={form.newUserMaxDays} onChange={(e) => set('newUserMaxDays', e.target.value)} /></label> : null}
      </div>
      {form.type === 3 ? <label className="xb-form-wide xb-ops-block"><span>随机奖励（JSON 数组，每项含 weight 及奖励字段，如 {'{"weight":50,"balance":100}'}）</span><textarea rows={5} value={form.randomJson} onChange={(e) => set('randomJson', e.target.value)} className="xb-mono" /></label> : null}
      <fieldset className="xb-ops-chips"><legend>选项</legend>
        <label><input type="checkbox" checked={form.status} onChange={(e) => set('status', e.target.checked)} />启用</label>
        <label><input type="checkbox" checked={form.resetPackage} onChange={(e) => set('resetPackage', e.target.checked)} />兑换时重置已用流量</label>
        <label><input type="checkbox" checked={form.newUserOnly} onChange={(e) => set('newUserOnly', e.target.checked)} />仅限新用户</label>
        <label><input type="checkbox" checked={form.paidUserOnly} onChange={(e) => set('paidUserOnly', e.target.checked)} />仅限付费用户</label>
        <label><input type="checkbox" checked={form.requireInvite} onChange={(e) => set('requireInvite', e.target.checked)} />需有邀请人</label>
      </fieldset>
      {formError ? <div className="xb-editor-error" role="alert">{formError}</div> : null}
    </Modal> : null}
    {gen ? <Modal title={`生成兑换码 · ${gen.template.name}`} kicker="Generate codes" onClose={() => !busy && setGen(null)} onSubmit={generate} footer={<><span>兑换码仅在生成结果与导出中出现，不写入审计。</span><div><button type="button" className="xb-user-secondary" onClick={() => setGen(null)} disabled={busy}>取消</button><button type="submit" className="xb-primary-button" disabled={busy}>{busy ? '生成中…' : '生成'}</button></div></>}>
      <div className="xb-form-grid">
        <label><span>数量 <b>*</b></span><input inputMode="numeric" value={gen.count} onChange={(e) => setGen({ ...gen, count: e.target.value })} /></label>
        <label><span>前缀</span><input value={gen.prefix} onChange={(e) => setGen({ ...gen, prefix: e.target.value.toUpperCase() })} maxLength={10} /></label>
        <label><span>有效期（小时）</span><input inputMode="numeric" value={gen.expires} onChange={(e) => setGen({ ...gen, expires: e.target.value })} placeholder="留空长期有效" /></label>
        <label><span>每码最大使用次数</span><input inputMode="numeric" value={gen.maxUsage} onChange={(e) => setGen({ ...gen, maxUsage: e.target.value })} /></label>
      </div>
      <fieldset className="xb-ops-chips"><legend>输出</legend><label><input type="checkbox" checked={gen.csv} onChange={(e) => setGen({ ...gen, csv: e.target.checked })} />生成后直接下载 CSV</label></fieldset>
      {formError ? <div className="xb-editor-error" role="alert">{formError}</div> : null}
    </Modal> : null}
  </>
}

function CodesTab({ api, templates, filter, setFilter, setNotice }: { api: XboardAdminApi; templates: XboardGiftTemplate[]; filter: { template_id?: number; batch_id?: string }; setFilter: (f: { template_id?: number; batch_id?: string }) => void; setNotice: (n: Notice) => void }) {
  const [current, setCurrent] = useState(1)
  const [status, setStatus] = useState<number | ''>('')
  const [batchDraft, setBatchDraft] = useState(filter.batch_id ?? '')
  const fetcher = useCallback(() => fetchGiftCodes(api, { page: current, per_page: PAGE_SIZE, status, ...filter }), [api, current, status, filter])
  const { page, phase, error, load } = useList(fetcher)
  const [edit, setEdit] = useState<{ code: XboardGiftCode; maxUsage: string; expires: string } | null>(null)
  const [editError, setEditError] = useState<string | null>(null)
  const act = async (fn: () => Promise<unknown>, text: string) => { try { await fn(); setNotice({ tone: 'ok', text }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } }
  const saveEdit = async (e: FormEvent) => {
    e.preventDefault(); if (!edit) return
    const max = intOrNull(edit.maxUsage); if (max === null || max === 'invalid' || max < 1 || max > 1000) { setEditError('最大使用次数为 1-1000，且不小于已用次数。'); return }
    try { await updateGiftCode(api, edit.code.id, { max_usage: max, expires_at: edit.expires ? fromLocalInput(edit.expires) : null }); setEdit(null); setNotice({ tone: 'ok', text: '兑换码已更新。' }); await load() } catch (cause) { setEditError(err(cause)) }
  }
  const actions = (c: XboardGiftCode) => <div className="xb-user-actions">
    <button type="button" onClick={() => void navigator.clipboard?.writeText(c.code).then(() => setNotice({ tone: 'ok', text: '兑换码已复制。' }), () => setNotice({ tone: 'error', text: '复制失败，请手动选择。' }))}>复制</button>
    {c.status === 3 ? <button type="button" onClick={() => void act(() => toggleGiftCode(api, c.id, true), '兑换码已启用。')}>启用</button> : c.status === 0 ? <button type="button" onClick={() => void act(() => toggleGiftCode(api, c.id, false), '兑换码已禁用。')}>禁用</button> : null}
    <button type="button" onClick={() => { setEdit({ code: c, maxUsage: String(c.max_usage), expires: toLocalInput(c.expires_at) }); setEditError(null) }}>编辑</button>
    {c.usage_count === 0 ? <button type="button" onClick={() => { if (window.confirm('确认删除该未使用的兑换码？')) void act(() => deleteGiftCode(api, c.id), '兑换码已删除。') }}>删除</button> : null}
  </div>
  return <>
    <form className="xb-order-filters" onSubmit={(e) => { e.preventDefault(); setCurrent(1); setFilter({ ...filter, batch_id: batchDraft.trim() || undefined }) }}>
      <label><span>模板</span><select value={filter.template_id ?? ''} onChange={(e) => { setCurrent(1); setFilter({ ...filter, template_id: e.target.value ? Number(e.target.value) : undefined }) }}><option value="">全部</option>{templates.map((t) => <option key={t.id} value={t.id}>{t.name}</option>)}</select></label>
      <label><span>状态</span><select value={String(status)} onChange={(e) => { setCurrent(1); setStatus(e.target.value === '' ? '' : Number(e.target.value)) }}><option value="">全部</option>{Object.entries(CODE_STATUS).map(([k, v]) => <option key={k} value={k}>{v}</option>)}</select></label>
      <label><span>批次号</span><input value={batchDraft} onChange={(e) => setBatchDraft(e.target.value)} /></label>
      <div className="xb-order-filter-actions"><button type="submit" className="xb-user-secondary">筛选</button><button type="button" className="xb-user-secondary" onClick={() => { setBatchDraft(''); setStatus(''); setFilter({}) }}>重置</button></div>
    </form>
    <ListState phase={phase} error={error} empty={!page || page.data.length === 0} onRetry={() => void load()}>{page ? <section className="xb-users-table-card">
      <div className="xb-users-table-scroll xb-orders-desktop"><table className="xb-users-table"><thead><tr><th>兑换码</th><th>模板</th><th>状态</th><th>使用</th><th>使用者</th><th>有效期</th><th>批次</th><th>操作</th></tr></thead><tbody>
        {page.data.map((c) => <tr key={c.id}><td><strong className="xb-mono">{c.code}</strong></td><td>{c.template_name}</td><td><span className={`xb-order-status ${c.status === 0 ? 'is-3' : c.status === 3 ? 'is-4' : ''}`}>{CODE_STATUS[c.status] ?? c.status_name}</span></td><td>{c.usage_count} / {c.max_usage}</td><td>{c.user_email ?? '—'}<small>{epochTime(c.used_at)}</small></td><td>{c.expires_at ? epochTime(c.expires_at) : '长期有效'}</td><td className="xb-mono">{c.batch_id ?? '—'}</td><td>{actions(c)}</td></tr>)}
      </tbody></table></div>
      <ul className="xb-orders-mobile">{page.data.map((c) => <li key={c.id}><div className="xb-order-card-head"><span className="xb-order-status">{CODE_STATUS[c.status]}</span><strong className="xb-mono">{c.code}</strong></div><div className="xb-order-card-body"><span>{c.template_name} · {c.usage_count}/{c.max_usage}</span><span>{c.expires_at ? `有效期至 ${epochTime(c.expires_at)}` : '长期有效'}</span></div>{actions(c)}</li>)}</ul>
      <Pager current={current} total={page.total} pageSize={PAGE_SIZE} busy={phase === 'loading'} onPage={setCurrent} />
    </section> : null}</ListState>
    {edit ? <Modal title={`编辑兑换码`} kicker={edit.code.code} onClose={() => setEdit(null)} onSubmit={saveEdit} footer={<><span>已使用次数：{edit.code.usage_count}</span><div><button type="button" className="xb-user-secondary" onClick={() => setEdit(null)}>取消</button><button type="submit" className="xb-primary-button">保存</button></div></>}>
      <div className="xb-form-grid"><label><span>最大使用次数</span><input inputMode="numeric" value={edit.maxUsage} onChange={(e) => setEdit({ ...edit, maxUsage: e.target.value })} /></label><label><span>过期时间（留空长期有效）</span><input type="datetime-local" value={edit.expires} onChange={(e) => setEdit({ ...edit, expires: e.target.value })} /></label></div>
      {editError ? <div className="xb-editor-error" role="alert">{editError}</div> : null}
    </Modal> : null}
  </>
}

function UsagesTab({ api, templates }: { api: XboardAdminApi; templates: XboardGiftTemplate[] }) {
  const [current, setCurrent] = useState(1)
  const [templateId, setTemplateId] = useState<number | undefined>()
  const fetcher = useCallback(() => fetchGiftUsages(api, { page: current, per_page: PAGE_SIZE, template_id: templateId }), [api, current, templateId])
  const { page, phase, error, load } = useList<XboardGiftUsage>(fetcher)
  return <>
    <div className="xb-order-filters"><label><span>模板</span><select value={templateId ?? ''} onChange={(e) => { setCurrent(1); setTemplateId(e.target.value ? Number(e.target.value) : undefined) }}><option value="">全部</option>{templates.map((t) => <option key={t.id} value={t.id}>{t.name}</option>)}</select></label></div>
    <ListState phase={phase} error={error} empty={!page || page.data.length === 0} onRetry={() => void load()}>{page ? <section className="xb-users-table-card">
      <div className="xb-history-list xb-ops-pad">{page.data.map((u) => <article className="xb-history-item" key={u.id}><div><strong>{u.user_email} · {u.template_name}</strong><span className="xb-mono">{u.code}</span><span>{rewardText(u.rewards_given, [])}{u.multiplier_applied > 1 ? ` · 倍率 ×${u.multiplier_applied}` : ''}</span></div><time>{epochTime(u.created_at)}</time></article>)}</div>
      <Pager current={current} total={page.total} pageSize={PAGE_SIZE} busy={phase === 'loading'} onPage={setCurrent} />
    </section> : null}</ListState>
  </>
}

function StatsTab({ api }: { api: XboardAdminApi }) {
  const [stats, setStats] = useState<XboardGiftStats | null>(null)
  const [error, setError] = useState<unknown>(null)
  const load = useCallback(async () => { setError(null); try { setStats(await fetchGiftStatistics(api)) } catch (e) { setError(e) } }, [api])
  useEffect(() => { void load() }, [load])
  if (error) return <div className="xb-users-error" role="alert"><strong>无法加载统计</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div>
  if (!stats) return <div className="xb-users-state" role="status">正在加载…</div>
  const labels: Record<string, string> = { templates_count: '模板总数', active_templates_count: '启用模板', codes_count: '兑换码总数', used_codes_count: '已用兑换码', usages_count: '兑换次数' }
  const max = Math.max(1, ...stats.daily.map((d) => d.count))
  return <div className="xb-ops-stats">
    <div className="xb-ops-stat-grid">{Object.entries(labels).map(([k, v]) => <div key={k} className="xb-ops-stat"><span>{v}</span><strong>{stats.total[k] ?? 0}</strong></div>)}</div>
    <h4 className="xb-ops-subtitle">近 30 天每日兑换</h4>
    {stats.daily.length === 0 ? <p className="xb-ops-muted">该时间段内没有兑换记录。</p> : <div className="xb-ops-bars">{stats.daily.map((d) => <div key={d.date} title={`${d.date}: ${d.count}`}><i style={{ height: `${Math.max(4, (d.count / max) * 100)}%` }} /><small>{d.date.slice(5)}</small></div>)}</div>}
    <h4 className="xb-ops-subtitle">按模板</h4>
    {stats.types.length === 0 ? <p className="xb-ops-muted">暂无。</p> : <div className="xb-history-list">{stats.types.map((t, i) => <article key={i} className="xb-history-item"><div><strong>{t.template_name}</strong><span>{t.type_name}</span></div><time>{t.count} 次</time></article>)}</div>}
  </div>
}
