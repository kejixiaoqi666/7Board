import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { COUPON_PERIODS, XboardApiError, dropCoupon, fetchCoupons, generateCouponBatch, saveCoupon, setCouponShow, type XboardAdminApi, type XboardCoupon, type XboardCouponInput, type XboardPage, type XboardPlan } from '@sevenboard/admin-api'
import { ORDER_PERIOD } from '../orders/OrdersPage'
import { Modal, NoticeBar, Pager, downloadText, epochTime, fromLocalInput, intOrNull, opsErrorText, toLocalInput, type Notice } from '../ops/common'

const PAGE_SIZE = 20
const err = (e: unknown) => opsErrorText(e, '优惠券管理', 'coupons.manage')
type Form = { id?: number; name: string; code: string; type: 1 | 2; value: string; started: string; ended: string; limitUse: string; limitUser: string; plans: number[]; periods: string[]; count: string }
const now = Math.floor(Date.now() / 1000)
const blank = (): Form => ({ name: '', code: '', type: 1, value: '', started: toLocalInput(now), ended: toLocalInput(now + 30 * 86400), limitUse: '', limitUser: '', plans: [], periods: [], count: '' })
const fromCoupon = (c: XboardCoupon): Form => ({ id: c.id, name: c.name, code: c.code, type: c.type, value: c.type === 1 ? (c.value / 100).toFixed(2) : String(c.value), started: toLocalInput(c.started_at), ended: toLocalInput(c.ended_at), limitUse: c.limit_use === null ? '' : String(c.limit_use), limitUser: c.limit_use_with_user === null ? '' : String(c.limit_use_with_user), plans: c.limit_plan_ids ?? [], periods: c.limit_period ?? [], count: '' })
const valueText = (c: XboardCoupon) => c.type === 2 ? `${c.value}% 折扣` : `减 ¥${(c.value / 100).toFixed(2)}`

function toInput(form: Form): XboardCouponInput | string {
  if (!form.name.trim()) return '请填写名称。'
  let value: number
  if (form.type === 1) { const yuan = Number(form.value); if (!/^\d+(\.\d{1,2})?$/.test(form.value.trim()) || !Number.isFinite(yuan)) return '金额格式有误（元，最多两位小数）。'; value = Math.round(yuan * 100) }
  else { const pct = intOrNull(form.value); if (pct === null || pct === 'invalid' || pct > 100) return '比例需为 0-100 的整数。'; value = pct }
  const started = fromLocalInput(form.started), ended = fromLocalInput(form.ended)
  if (started === null || ended === null || ended <= started) return '请填写有效的开始/结束时间（结束需晚于开始）。'
  const limitUse = intOrNull(form.limitUse), limitUser = intOrNull(form.limitUser), count = intOrNull(form.count)
  if (limitUse === 'invalid' || limitUser === 'invalid' || count === 'invalid') return '次数与数量需为非负整数。'
  if (count !== null && (count < 1 || count > 500)) return '批量生成数量为 1-500。'
  return { id: form.id, name: form.name.trim(), code: form.code.trim() || undefined, type: form.type, value, started_at: started, ended_at: ended, limit_use: limitUse, limit_use_with_user: limitUser, limit_plan_ids: form.plans, limit_period: form.periods, generate_count: form.id ? null : count }
}

export function CouponsPage({ api }: { api: XboardAdminApi }) {
  const [search, setSearch] = useState('')
  const [query, setQuery] = useState('')
  const [current, setCurrent] = useState(1)
  const [page, setPage] = useState<XboardPage<XboardCoupon> | null>(null)
  const [phase, setPhase] = useState<'loading' | 'ready' | 'error'>('loading')
  const [error, setError] = useState<unknown>(null)
  const [notice, setNotice] = useState<Notice>(null)
  const [busy, setBusy] = useState<number | 'form' | null>(null)
  const [form, setForm] = useState<Form | null>(null)
  const [formError, setFormError] = useState<string | null>(null)
  const [plans, setPlans] = useState<XboardPlan[]>([])

  const load = useCallback(async () => {
    setPhase('loading'); setError(null)
    try { setPage(await fetchCoupons(api, { current, pageSize: PAGE_SIZE, name: query })); setPhase('ready') } catch (cause) { setError(cause); setPhase('error') }
  }, [api, current, query])
  useEffect(() => { void load() }, [load])
  useEffect(() => { api.fetchPlans().then(setPlans, () => setPlans([])) }, [api])

  const open = (f: Form) => { setForm(f); setFormError(null) }
  const submit = async (e: FormEvent) => {
    e.preventDefault(); if (!form) return
    const input = toInput(form)
    if (typeof input === 'string') { setFormError(input); return }
    setBusy('form'); setFormError(null)
    try {
      if (input.generate_count) {
        const csv = await generateCouponBatch(api, input)
        downloadText(csv, `coupons-${new Date().toISOString().slice(0, 10)}.csv`)
        setNotice({ tone: 'ok', text: `已批量生成 ${input.generate_count} 张优惠券，CSV 已下载。` })
      } else {
        await saveCoupon(api, input)
        setNotice({ tone: 'ok', text: input.id ? `优惠券 #${input.id} 已更新。` : '优惠券已创建。' })
      }
      setForm(null); await load()
    } catch (cause) { setFormError(cause instanceof XboardApiError && cause.code === 'http_500' ? '保存失败：券码可能已存在，或提交内容被服务端拒绝。请更换券码后重试。' : err(cause)) } finally { setBusy(null) }
  }
  const toggle = async (c: XboardCoupon) => {
    setBusy(c.id); setNotice(null)
    try { await setCouponShow(api, c.id, !c.show); setNotice({ tone: 'ok', text: `优惠券 ${c.code} 已${c.show ? '停用' : '启用'}。` }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const drop = async (c: XboardCoupon) => {
    if (!window.confirm(`确认删除优惠券「${c.name}」(${c.code})？已被订单使用的优惠券无法删除。`)) return
    setBusy(c.id); setNotice(null)
    try { await dropCoupon(api, c.id); setNotice({ tone: 'ok', text: `优惠券 ${c.code} 已删除。` }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const planName = (id: number) => plans.find((p) => p.id === id)?.name ?? `#${id}`
  const actions = (c: XboardCoupon) => <div className="xb-user-actions"><button type="button" onClick={() => open(fromCoupon(c))} disabled={busy !== null}>编辑</button><button type="button" onClick={() => void toggle(c)} disabled={busy !== null}>{c.show ? '停用' : '启用'}</button><button type="button" onClick={() => void drop(c)} disabled={busy !== null}>删除</button></div>
  const limits = (c: XboardCoupon) => [c.limit_use !== null ? `剩余 ${c.limit_use} 次` : '不限次数', c.limit_use_with_user !== null ? `每人 ${c.limit_use_with_user} 次` : null].filter(Boolean).join(' · ')
  const scope = (c: XboardCoupon) => [c.limit_plan_ids?.length ? c.limit_plan_ids.map(planName).join('、') : '全部套餐', c.limit_period?.length ? c.limit_period.map((p) => ORDER_PERIOD[p] ?? p).join('、') : null].filter(Boolean).join(' / ')
  const set = <K extends keyof Form>(key: K, value: Form[K]) => setForm((f) => (f ? { ...f, [key]: value } : f))
  const toggleIn = (key: 'plans' | 'periods', value: number | string) => setForm((f) => { if (!f) return f; const list = f[key] as Array<number | string>; return { ...f, [key]: list.includes(value) ? list.filter((x) => x !== value) : [...list, value] } })

  return <div className="xb-orders-page">
    <div className="xb-page-title-row"><div><h2>优惠券管理</h2><p>创建、批量生成（导出 CSV）、启停与删除优惠券；可限定套餐、周期与使用次数。</p></div><div className="xb-users-head-actions"><span className="xb-permission-badge">coupons.manage</span><button className="xb-primary-button" type="button" onClick={() => open(blank())}>新建优惠券</button></div></div>
    <form className="xb-order-filters" onSubmit={(e) => { e.preventDefault(); setCurrent(1); setQuery(search.trim()) }}>
      <label><span>名称</span><input value={search} onChange={(e) => setSearch(e.target.value)} placeholder="支持部分匹配" /></label>
      <div className="xb-order-filter-actions"><button type="submit" className="xb-user-secondary">搜索</button><button type="button" className="xb-user-secondary" onClick={() => void load()} disabled={phase === 'loading'}>刷新</button></div>
    </form>
    <NoticeBar notice={notice} />
    {phase === 'error' ? <div className="xb-users-error" role="alert"><strong>无法加载优惠券</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
    {phase === 'loading' && !page ? <div className="xb-users-state" role="status">正在加载优惠券…</div> : null}
    {phase !== 'error' && page && page.data.length === 0 ? <div className="xb-users-state"><strong>暂无优惠券</strong><span>{query ? '没有符合条件的优惠券。' : '点击「新建优惠券」创建第一张。'}</span></div> : null}
    {phase !== 'error' && page && page.data.length > 0 ? <section className="xb-users-table-card">
      <div className="xb-users-table-scroll xb-orders-desktop"><table className="xb-users-table"><thead><tr><th>#</th><th>名称 / 券码</th><th>优惠</th><th>次数</th><th>适用范围</th><th>有效期</th><th>状态</th><th>操作</th></tr></thead><tbody>
        {page.data.map((c) => <tr key={c.id}><td>#{c.id}</td><td><strong>{c.name}</strong><small className="xb-mono">{c.code}</small></td><td>{valueText(c)}</td><td>{limits(c)}</td><td>{scope(c)}</td><td>{epochTime(c.started_at)}<small>至 {epochTime(c.ended_at)}</small></td><td><span className={`xb-order-status ${c.show ? 'is-3' : ''}`}>{c.show ? '启用' : '停用'}</span></td><td>{actions(c)}</td></tr>)}
      </tbody></table></div>
      <ul className="xb-orders-mobile">{page.data.map((c) => <li key={c.id}><div className="xb-order-card-head"><span className={`xb-order-status ${c.show ? 'is-3' : ''}`}>{c.show ? '启用' : '停用'}</span><strong>{valueText(c)}</strong></div><div className="xb-order-card-body"><span>{c.name} · <span className="xb-mono">{c.code}</span></span><span>{limits(c)}</span><span>{scope(c)}</span><span>{epochTime(c.started_at)} 至 {epochTime(c.ended_at)}</span></div>{actions(c)}</li>)}</ul>
      <Pager current={current} total={page.total} pageSize={PAGE_SIZE} busy={phase === 'loading'} onPage={setCurrent} />
    </section> : null}
    {form ? <Modal title={form.id ? `编辑优惠券 #${form.id}` : '新建优惠券'} kicker="Coupon" onClose={() => busy !== 'form' && setForm(null)} onSubmit={submit}
      footer={<><span>{form.id ? '已被使用的优惠券不可修改金额/比例。' : '填写生成数量将批量生成随机券码并下载 CSV。'}</span><div><button type="button" className="xb-user-secondary" onClick={() => setForm(null)} disabled={busy === 'form'}>取消</button><button type="submit" className="xb-primary-button" disabled={busy === 'form'}>{busy === 'form' ? '保存中…' : form.id ? '保存修改' : form.count.trim() ? '批量生成' : '创建'}</button></div></>}>
      <div className="xb-form-grid">
        <label><span>名称 <b>*</b></span><input value={form.name} onChange={(e) => set('name', e.target.value)} maxLength={255} required /></label>
        <label><span>券码</span><input value={form.code} onChange={(e) => set('code', e.target.value)} maxLength={64} placeholder="留空自动生成" disabled={!!form.count.trim() && !form.id} /></label>
        <label><span>类型</span><select value={form.type} onChange={(e) => set('type', Number(e.target.value) as 1 | 2)}><option value={1}>按金额（元）</option><option value={2}>按比例（%）</option></select></label>
        <label><span>{form.type === 1 ? '减免金额（元）' : '折扣比例（%）'} <b>*</b></span><input inputMode="decimal" value={form.value} onChange={(e) => set('value', e.target.value)} required /></label>
        <label><span>开始时间 <b>*</b></span><input type="datetime-local" value={form.started} onChange={(e) => set('started', e.target.value)} required /></label>
        <label><span>结束时间 <b>*</b></span><input type="datetime-local" value={form.ended} onChange={(e) => set('ended', e.target.value)} required /></label>
        <label><span>最大使用次数</span><input inputMode="numeric" value={form.limitUse} onChange={(e) => set('limitUse', e.target.value)} placeholder="留空不限" /></label>
        <label><span>每用户可用次数</span><input inputMode="numeric" value={form.limitUser} onChange={(e) => set('limitUser', e.target.value)} placeholder="留空不限" /></label>
        {!form.id ? <label><span>批量生成数量</span><input inputMode="numeric" value={form.count} onChange={(e) => set('count', e.target.value)} placeholder="留空只创建一张（1-500）" /></label> : null}
      </div>
      <fieldset className="xb-ops-chips"><legend>限定套餐（不选为全部）</legend>{plans.length === 0 ? <span className="xb-ops-muted">暂无套餐</span> : plans.map((p) => <label key={p.id}><input type="checkbox" checked={form.plans.includes(p.id)} onChange={() => toggleIn('plans', p.id)} />{p.name}</label>)}</fieldset>
      <fieldset className="xb-ops-chips"><legend>限定周期（不选为全部）</legend>{COUPON_PERIODS.map((p) => <label key={p}><input type="checkbox" checked={form.periods.includes(p)} onChange={() => toggleIn('periods', p)} />{ORDER_PERIOD[p] ?? p}</label>)}</fieldset>
      {formError ? <div className="xb-editor-error" role="alert">{formError}</div> : null}
    </Modal> : null}
  </div>
}
