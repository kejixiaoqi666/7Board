import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { XboardApiError, assignOrder, type XboardAdminApi, type XboardPlan, type XboardOrder, type XboardOrderPage, type XboardOrderQuery, type XboardOrderStatus } from '@sevenboard/admin-api'
import { fmtNum } from '../../lib/format'

export const ORDER_STATUS: Record<XboardOrderStatus, string> = { 0: '待支付', 2: '已取消', 3: '已完成', 4: '已退款' }
export const ORDER_TYPE: Record<number, string> = { 1: '新购', 2: '续费', 3: '升级', 4: '流量重置' }
export const ORDER_PERIOD: Record<string, string> = {
  month_price: '月付', quarter_price: '季付', half_year_price: '半年付', year_price: '年付',
  two_year_price: '两年付', three_year_price: '三年付', onetime_price: '一次性', reset_price: '流量重置包',
}
const COMMISSION_STATUS: Record<number, string> = { 0: '待确认', 1: '发放中', 2: '已发放', 3: '已作废' }

export function money(minor: number): string { return `¥${(minor / 100).toFixed(2)}` }
function time(epoch: number | null): string {
  if (!epoch) return '—'
  const d = new Date(epoch * 1000)
  const p = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`
}
function errorText(error: unknown): string {
  if (error instanceof XboardApiError) {
    if (error.kind === 'unauthorized') return '管理员会话已失效，请重新登录。'
    if (error.kind === 'forbidden') return '当前账号没有订单管理权限（orders.manage）。'
    if (error.kind === 'unavailable') return '订单服务暂不可用，请稍后重试。'
    if (error.kind === 'network') return '无法连接订单服务，请检查控制面。'
    if (error.code === 'xboard_request_failed' || error.kind === 'bad_request') return '订单状态已变化或请求被拒绝，请刷新后重试。'
    return `订单服务请求失败（${error.code}）。`
  }
  return '订单服务返回了无法识别的错误。'
}

type Filters = { trade_no: string; email: string; status: XboardOrderStatus | ''; type: number | ''; period: string }
const emptyFilters: Filters = { trade_no: '', email: '', status: '', type: '', period: '' }

export function OrdersPage({ api }: { api: XboardAdminApi }) {
  const [draft, setDraft] = useState<Filters>(emptyFilters)
  const [filters, setFilters] = useState<Filters>(emptyFilters)
  const [current, setCurrent] = useState(1)
  const [page, setPage] = useState<XboardOrderPage | null>(null)
  const [phase, setPhase] = useState<'loading' | 'ready' | 'error'>('loading')
  const [error, setError] = useState<unknown>(null)
  const [notice, setNotice] = useState<{ tone: 'ok' | 'error'; text: string } | null>(null)
  const [busy, setBusy] = useState<string | null>(null)
  const [detail, setDetail] = useState<XboardOrder | null>(null)
  const [assign, setAssign] = useState<{ email: string; plan_id: string; period: string; amount: string } | null>(null)
  const [assignError, setAssignError] = useState<string | null>(null)
  const [plans, setPlans] = useState<XboardPlan[] | null>(null)
  const [commission, setCommission] = useState<{ order: XboardOrder; value: '0' | '1' | '3' } | null>(null)
  const [commissionError, setCommissionError] = useState<string | null>(null)

  const load = useCallback(async () => {
    setPhase('loading'); setError(null)
    const query: XboardOrderQuery = { current, pageSize: 20, ...filters }
    try { setPage(await api.fetchOrders(query)); setPhase('ready') } catch (cause) { setError(cause); setPhase('error') }
  }, [api, current, filters])
  useEffect(() => { void load() }, [load])

  const submit = (event: FormEvent) => { event.preventDefault(); setCurrent(1); setFilters({ ...draft, trade_no: draft.trade_no.trim(), email: draft.email.trim() }) }
  const reset = () => { setDraft(emptyFilters); setFilters(emptyFilters); setCurrent(1) }
  const quick = (status: XboardOrderStatus | '') => { const next = { ...filters, status }; setDraft(next); setFilters(next); setCurrent(1) }

  const run = async (order: XboardOrder, action: 'paid' | 'cancel') => {
    const verb = action === 'paid' ? '标记为已支付' : '取消'
    const extra = action === 'paid' ? `\n用户 ${order.user.email} 将立即获得「${order.plan?.name ?? '该套餐'}」权益，金额 ${money(order.total_amount)} 记为人工收款。` : ''
    if (!window.confirm(`确认将订单 ${order.trade_no} ${verb}？${extra}`)) return
    setBusy(order.trade_no); setNotice(null)
    try {
      if (action === 'paid') await api.markOrderPaid(order.trade_no); else await api.cancelOrder(order.trade_no)
      setNotice({ tone: 'ok', text: `订单 ${order.trade_no} 已${action === 'paid' ? '完成人工收款并开通' : '取消'}。` })
      if (detail?.trade_no === order.trade_no) setDetail(await api.orderDetail(order.trade_no))
      await load()
    } catch (cause) { setNotice({ tone: 'error', text: errorText(cause) }) } finally { setBusy(null) }
  }
  const openDetail = async (order: XboardOrder) => {
    setBusy(order.trade_no)
    try { setDetail(await api.orderDetail(order.trade_no)) } catch (cause) { setNotice({ tone: 'error', text: errorText(cause) }) } finally { setBusy(null) }
  }

  const openAssign = () => {
    setAssign({ email: '', plan_id: '', period: 'month_price', amount: '' }); setAssignError(null)
    if (!plans) api.fetchPlans().then(setPlans, (cause) => { setPlans([]); setAssignError(errorText(cause)) })
  }
  const pickPlan = (planId: string, period: string) => {
    const plan = plans?.find((p) => String(p.id) === planId)
    const price = plan ? (plan as unknown as Record<string, unknown>)[period] : null
    setAssign((a) => a ? { ...a, plan_id: planId, period, amount: typeof price === 'number' ? (price / 100).toFixed(2) : a.amount } : a)
  }
  const submitAssign = async (event: FormEvent) => {
    event.preventDefault(); if (!assign) return
    const email = assign.email.trim()
    if (!email.includes('@')) { setAssignError('请填写有效的用户邮箱。'); return }
    if (!assign.plan_id) { setAssignError('请选择订阅。'); return }
    if (!/^\d+(\.\d{1,2})?$/.test(assign.amount.trim())) { setAssignError('支付金额格式有误（元，最多两位小数）。'); return }
    const totalAmount = Math.round(Number(assign.amount.trim()) * 100)
    setBusy('assign'); setAssignError(null)
    try {
      const tradeNo = await assignOrder(api, { email, plan_id: Number(assign.plan_id), period: assign.period, total_amount: totalAmount })
      setAssign(null); setNotice({ tone: 'ok', text: `已为 ${email} 分配订单 ${tradeNo}（待支付，2 小时内有效），可在列表中标记已支付开通。` })
      await load()
    } catch (cause) {
      setAssignError(cause instanceof XboardApiError && cause.kind === 'bad_request' ? '分配被拒绝：用户/订阅不存在、用户有待支付订单，或流量重置不是用户当前订阅。' : errorText(cause))
    } finally { setBusy(null) }
  }

  const openCommission = (order: XboardOrder) => {
    setCommission({ order, value: '1' })
    setCommissionError(null)
  }
  const submitCommission = async (event: FormEvent) => {
    event.preventDefault()
    if (!commission) return
    const value = Number(commission.value) as 0 | 1 | 3
    setBusy(commission.order.trade_no)
    setCommissionError(null)
    try {
      await api.updateOrderCommission(commission.order.trade_no, value)
      setCommission(null)
      setNotice({ tone: 'ok', text: `订单 ${commission.order.trade_no} 的佣金状态已更新为「${COMMISSION_STATUS[value]}」。` })
      if (detail?.trade_no === commission.order.trade_no) setDetail(await api.orderDetail(commission.order.trade_no))
      await load()
    } catch (cause) {
      setCommissionError(cause instanceof XboardApiError && cause.kind === 'bad_request'
        ? '无法调整佣金：订单不存在，或该订单已发放/已作废，原生实现禁止回退已结算佣金。'
        : errorText(cause))
    } finally { setBusy(null) }
  }

  const totalPages = page ? Math.max(1, Math.ceil(page.total / page.pageSize)) : 1
  const commissionLocked = (order: XboardOrder) => order.commission_status === 2 || (order.commission_status === 3 && order.status === 4)
  const actions = (order: XboardOrder) => <div className="xb-user-actions">
    <button type="button" onClick={() => void openDetail(order)} disabled={busy === order.trade_no}>详情</button>
    {order.status === 0 ? <><button type="button" onClick={() => void run(order, 'paid')} disabled={busy === order.trade_no}>{busy === order.trade_no ? '处理中…' : '标记已支付'}</button><button type="button" onClick={() => void run(order, 'cancel')} disabled={busy === order.trade_no}>取消</button></> : null}
    {order.invite_user_id ? <button type="button" title={commissionLocked(order) ? '已发放或已作废的佣金不可回退' : '调整佣金状态'} onClick={() => openCommission(order)} disabled={busy === order.trade_no || commissionLocked(order)}>佣金</button> : null}
  </div>

  return <div className="xb-orders-page">
    <div className="xb-page-title-row"><div><h2>订单管理</h2><p>查看全部订单，人工收款开通或取消待支付订单；开通走与支付回调相同的权益结算。</p></div><div className="xb-users-head-actions"><span className="xb-permission-badge">orders.manage</span><button className="xb-user-secondary" type="button" onClick={() => void load()} disabled={phase === 'loading'}>{phase === 'loading' ? '加载中…' : '刷新订单'}</button><button className="xb-primary-button" type="button" onClick={openAssign}>分配订单</button></div></div>
    <div className="xb-order-tabs" role="tablist" aria-label="订单状态">
      {([['', '全部'], [0, '待支付'], [3, '已完成'], [2, '已取消'], [4, '已退款']] as Array<[XboardOrderStatus | '', string]>).map(([value, label]) => <button key={String(value)} type="button" role="tab" aria-selected={filters.status === value} className={filters.status === value ? 'is-active' : ''} onClick={() => quick(value)}>{label}</button>)}
    </div>
    <form className="xb-order-filters" onSubmit={submit}>
      <label><span>订单号</span><input value={draft.trade_no} onChange={(e) => setDraft({ ...draft, trade_no: e.target.value })} placeholder="支持部分匹配" /></label>
      <label><span>用户邮箱</span><input value={draft.email} onChange={(e) => setDraft({ ...draft, email: e.target.value })} placeholder="支持部分匹配" /></label>
      <label><span>类型</span><select value={String(draft.type)} onChange={(e) => setDraft({ ...draft, type: e.target.value === '' ? '' : Number(e.target.value) })}><option value="">全部</option>{Object.entries(ORDER_TYPE).map(([k, v]) => <option key={k} value={k}>{v}</option>)}</select></label>
      <label><span>周期</span><select value={draft.period} onChange={(e) => setDraft({ ...draft, period: e.target.value })}><option value="">全部</option>{Object.entries(ORDER_PERIOD).map(([k, v]) => <option key={k} value={k}>{v}</option>)}</select></label>
      <div className="xb-order-filter-actions"><button type="submit" className="xb-user-secondary">筛选</button><button type="button" className="xb-user-secondary" onClick={reset}>重置</button></div>
      <span className="xb-users-total">共 {fmtNum(page?.total ?? 0)} 笔</span>
    </form>
    {notice ? <div className={notice.tone === 'ok' ? 'xb-action-notice' : 'xb-editor-error'} role={notice.tone === 'ok' ? 'status' : 'alert'}>{notice.text}</div> : null}
    {phase === 'error' ? <div className="xb-users-error" role="alert"><strong>无法加载订单</strong><span>{errorText(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
    {phase === 'loading' && !page ? <div className="xb-users-state" role="status">正在加载订单…</div> : null}
    {phase !== 'error' && page && page.data.length === 0 ? <div className="xb-users-state"><strong>暂无订单</strong><span>{JSON.stringify(filters) === JSON.stringify(emptyFilters) ? '当前租户还没有订单。' : '没有符合筛选条件的订单。'}</span></div> : null}
    {phase !== 'error' && page && page.data.length > 0 ? <section className="xb-users-table-card">
      <div className="xb-users-table-scroll xb-orders-desktop"><table className="xb-users-table"><thead><tr><th>订单号</th><th>用户</th><th>套餐 / 周期</th><th>类型</th><th>实付</th><th>状态</th><th>佣金</th><th>创建时间</th><th>操作</th></tr></thead><tbody>
        {page.data.map((order) => <tr key={order.trade_no}><td><strong className="xb-mono">{order.trade_no}</strong><small>#{order.id}</small></td><td><strong>{order.user.email || '—'}</strong><small>用户 #{order.user.id}</small></td><td>{order.plan?.name ?? '已删除套餐'}<small>{ORDER_PERIOD[order.period] ?? order.period}</small></td><td>{ORDER_TYPE[order.type] ?? order.type}</td><td><strong>{money(order.total_amount)}</strong>{order.discount_amount || order.balance_amount ? <small>{order.discount_amount ? `优惠 ${money(order.discount_amount)} ` : ''}{order.balance_amount ? `余额 ${money(order.balance_amount)}` : ''}</small> : null}</td><td><span className={`xb-order-status is-${order.status}`}>{ORDER_STATUS[order.status]}</span></td><td>{order.invite_user_id ? <>{money(order.commission_balance)}<small>{COMMISSION_STATUS[order.commission_status] ?? '—'}</small></> : '—'}</td><td>{time(order.created_at)}</td><td>{actions(order)}</td></tr>)}
      </tbody></table></div>
      <ul className="xb-orders-mobile">{page.data.map((order) => <li key={order.trade_no}><div className="xb-order-card-head"><span className={`xb-order-status is-${order.status}`}>{ORDER_STATUS[order.status]}</span><strong>{money(order.total_amount)}</strong></div><div className="xb-order-card-body"><span>{order.plan?.name ?? '已删除套餐'} · {ORDER_PERIOD[order.period] ?? order.period} · {ORDER_TYPE[order.type] ?? ''}</span><span>{order.user.email}</span><span className="xb-mono">{order.trade_no}</span><span>{time(order.created_at)}</span></div>{actions(order)}</li>)}</ul>
      <div className="xb-users-pager"><span>第 {page.current} / {totalPages} 页</span><button type="button" disabled={current <= 1 || phase === 'loading'} onClick={() => setCurrent((v) => Math.max(1, v - 1))}>上一页</button><button type="button" disabled={current >= totalPages || phase === 'loading'} onClick={() => setCurrent((v) => Math.min(totalPages, v + 1))}>下一页</button></div>
    </section> : null}
    {assign ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(e) => { if (e.target === e.currentTarget && busy !== 'assign') setAssign(null) }}><section className="xb-user-modal" role="dialog" aria-modal="true" aria-labelledby="order-assign-title">
      <div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">Assign order</span><h3 id="order-assign-title">分配订单</h3><p>为指定用户创建待支付订单，金额由管理员确定；不检查套餐是否在售。</p></div><button type="button" className="xb-modal-close" onClick={() => setAssign(null)} disabled={busy === 'assign'} aria-label="关闭">×</button></div>
      <form className="xb-user-form" onSubmit={submitAssign}><div className="xb-user-form-body"><div className="xb-form-grid">
        <label className="xb-form-wide"><span>用户邮箱 <b>*</b></span><input type="email" value={assign.email} onChange={(e) => setAssign({ ...assign, email: e.target.value })} autoComplete="off" required /></label>
        <label><span>订阅 <b>*</b></span><select value={assign.plan_id} onChange={(e) => pickPlan(e.target.value, assign.period)} required><option value="">{plans === null ? '加载中…' : plans.length ? '请选择' : '暂无套餐'}</option>{(plans ?? []).map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}</select></label>
        <label><span>周期 <b>*</b></span><select value={assign.period} onChange={(e) => pickPlan(assign.plan_id, e.target.value)}>{Object.entries(ORDER_PERIOD).map(([k, v]) => <option key={k} value={k}>{v}</option>)}</select></label>
        <label><span>支付金额（元） <b>*</b></span><input inputMode="decimal" value={assign.amount} onChange={(e) => setAssign({ ...assign, amount: e.target.value })} placeholder="选择订阅后自动带入售价" required /></label>
      </div>{assignError ? <div className="xb-editor-error" role="alert">{assignError}</div> : null}</div>
      <div className="xb-user-form-foot"><span>订单类型（新购/续费/升级/重置）按用户当前订阅自动判定，操作写入审计。</span><div><button type="button" className="xb-user-secondary" onClick={() => setAssign(null)} disabled={busy === 'assign'}>取消</button><button type="submit" className="xb-primary-button" disabled={busy === 'assign'}>{busy === 'assign' ? '分配中…' : '确认分配'}</button></div></div></form>
    </section></div> : null}
    {commission ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(e) => { if (e.target === e.currentTarget && busy !== commission.order.trade_no) setCommission(null) }}><section className="xb-user-modal" role="dialog" aria-modal="true" aria-labelledby="order-commission-title">
      <div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">Invite commission</span><h3 id="order-commission-title">调整佣金状态</h3><p className="xb-mono">{commission.order.trade_no}</p></div><button type="button" className="xb-modal-close" onClick={() => setCommission(null)} disabled={busy === commission.order.trade_no} aria-label="关闭">×</button></div>
      <form className="xb-user-form" onSubmit={submitCommission}><div className="xb-user-form-body">
        <div className="xb-form-grid"><label className="xb-form-wide"><span>目标状态</span><select value={commission.value} onChange={(e) => setCommission({ ...commission, value: e.target.value as '0' | '1' | '3' })}>
          <option value="0">待确认（0）</option><option value="1">发放中（1）</option><option value="3">已作废（3）</option>
        </select></label></div>
        <dl className="xb-order-detail">
          <dt>当前状态</dt><dd>{COMMISSION_STATUS[commission.order.commission_status] ?? '—'}（{commission.order.commission_status}）</dd>
          <dt>佣金金额</dt><dd>{money(commission.order.commission_balance)}</dd>
          <dt>邀请人</dt><dd>#{commission.order.invite_user_id}</dd>
        </dl>
        <div className="xb-plain-warning" role="note">只修改佣金状态，不改订单金额、销售状态与用户权益。已发放（2）与退款作废的佣金不可回退。</div>
        {commissionError ? <div className="xb-editor-error" role="alert">{commissionError}</div> : null}
      </div>
      <div className="xb-user-form-foot"><span>变更写入审计，记录变更前后状态。</span><div><button type="button" className="xb-user-secondary" onClick={() => setCommission(null)} disabled={busy === commission.order.trade_no}>取消</button><button type="submit" className="xb-primary-button" disabled={busy === commission.order.trade_no}>{busy === commission.order.trade_no ? '保存中…' : '保存佣金状态'}</button></div></div></form>
    </section></div> : null}
    {detail ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(e) => { if (e.target === e.currentTarget) setDetail(null) }}><section className="xb-user-modal" role="dialog" aria-modal="true" aria-labelledby="order-detail-title">
      <div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">订单详情</span><h3 id="order-detail-title" className="xb-mono">{detail.trade_no}</h3><p><span className={`xb-order-status is-${detail.status}`}>{ORDER_STATUS[detail.status]}</span></p></div><button type="button" className="xb-modal-close" onClick={() => setDetail(null)} aria-label="关闭">×</button></div>
      <div className="xb-user-form-body"><dl className="xb-order-detail">
        <dt>用户</dt><dd>{detail.user.email} <small>#{detail.user.id}</small></dd>
        <dt>套餐</dt><dd>{detail.plan?.name ?? '已删除套餐'} · {ORDER_PERIOD[detail.period] ?? detail.period}</dd>
        <dt>类型</dt><dd>{ORDER_TYPE[detail.type] ?? detail.type}</dd>
        <dt>应付现金</dt><dd><strong>{money(detail.total_amount)}</strong></dd>
        <dt>优惠券抵扣</dt><dd>{money(detail.discount_amount)}</dd>
        <dt>余额抵扣</dt><dd>{money(detail.balance_amount)}</dd>
        <dt>升级折抵</dt><dd>{money(detail.surplus_amount)}</dd>
        <dt>已退款</dt><dd>{money(detail.refund_amount)}</dd>
        <dt>回调单号</dt><dd className="xb-mono">{detail.callback_no ?? '—'}</dd>
        <dt>邀请佣金</dt><dd>{detail.invite_user_id ? `${money(detail.commission_balance)} · ${COMMISSION_STATUS[detail.commission_status] ?? '—'} · 邀请人 #${detail.invite_user_id}` : '无'}</dd>
        <dt>创建时间</dt><dd>{time(detail.created_at)}</dd>
        <dt>支付时间</dt><dd>{time(detail.paid_at)}</dd>
      </dl></div>
      <div className="xb-user-form-foot"><span>人工收款会立即开通权益，操作写入审计。</span><div>{detail.status === 0 ? <><button type="button" className="xb-user-secondary" onClick={() => void run(detail, 'cancel')} disabled={busy !== null}>取消订单</button><button type="button" className="xb-primary-button" onClick={() => void run(detail, 'paid')} disabled={busy !== null}>{busy ? '处理中…' : '标记已支付'}</button></> : <button type="button" className="xb-user-secondary" onClick={() => setDetail(null)}>关闭</button>}</div></div>
    </section></div> : null}
  </div>
}
