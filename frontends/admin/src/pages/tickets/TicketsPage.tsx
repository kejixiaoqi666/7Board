import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { closeTicket, fetchTickets, replyTicket, ticketDetail, type XboardAdminApi, type XboardPage, type XboardTicket, type XboardTicketQuery } from '@sevenboard/admin-api'
import { Modal, NoticeBar, Pager, epochTime, opsErrorText, type Notice } from '../ops/common'

const LEVEL: Record<number, string> = { 0: '低', 1: '中', 2: '高' }
const PAGE_SIZE = 20
type Filters = { email: string; subject: string; status: 0 | 1 | ''; reply_status: 0 | 1 | ''; level: number | '' }
const empty: Filters = { email: '', subject: '', status: 0, reply_status: '', level: '' }
const err = (e: unknown) => opsErrorText(e, '工单管理', 'tickets.manage')

export function TicketsPage({ api }: { api: XboardAdminApi }) {
  const [draft, setDraft] = useState<Filters>(empty)
  const [filters, setFilters] = useState<Filters>(empty)
  const [current, setCurrent] = useState(1)
  const [page, setPage] = useState<XboardPage<XboardTicket> | null>(null)
  const [phase, setPhase] = useState<'loading' | 'ready' | 'error'>('loading')
  const [error, setError] = useState<unknown>(null)
  const [notice, setNotice] = useState<Notice>(null)
  const [open, setOpen] = useState<XboardTicket | null>(null)
  const [reply, setReply] = useState('')
  const [busy, setBusy] = useState(false)

  const load = useCallback(async () => {
    setPhase('loading'); setError(null)
    const query: XboardTicketQuery = { current, pageSize: PAGE_SIZE, ...filters }
    try { setPage(await fetchTickets(api, query)); setPhase('ready') } catch (cause) { setError(cause); setPhase('error') }
  }, [api, current, filters])
  useEffect(() => { void load() }, [load])

  const submit = (e: FormEvent) => { e.preventDefault(); setCurrent(1); setFilters({ ...draft, email: draft.email.trim(), subject: draft.subject.trim() }) }
  const tab = (status: 0 | 1 | '') => { const next = { ...filters, status }; setDraft(next); setFilters(next); setCurrent(1) }
  const view = async (ticket: XboardTicket) => {
    setBusy(true); setNotice(null)
    try { setOpen(await ticketDetail(api, ticket.id)); setReply('') } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(false) }
  }
  const send = async (e: FormEvent) => {
    e.preventDefault()
    if (!open || !reply.trim()) return
    setBusy(true); setNotice(null)
    try { await replyTicket(api, open.id, reply); setReply(''); setOpen(await ticketDetail(api, open.id)); setNotice({ tone: 'ok', text: `已回复工单 #${open.id}。` }); void load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(false) }
  }
  const close = async (ticket: XboardTicket) => {
    if (!window.confirm(`确认关闭工单 #${ticket.id}「${ticket.subject}」？关闭后无法继续回复。`)) return
    setBusy(true); setNotice(null)
    try { await closeTicket(api, ticket.id); setNotice({ tone: 'ok', text: `工单 #${ticket.id} 已关闭。` }); if (open?.id === ticket.id) setOpen(await ticketDetail(api, ticket.id)); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(false) }
  }

  const statusBadge = (t: XboardTicket) => t.status === 1 ? <span className="xb-order-status">已关闭</span> : t.reply_status === 1 ? <span className="xb-order-status is-3">已回复</span> : <span className="xb-order-status is-0">待回复</span>
  const actions = (t: XboardTicket) => <div className="xb-user-actions"><button type="button" onClick={() => void view(t)} disabled={busy}>查看 / 回复</button>{t.status === 0 ? <button type="button" onClick={() => void close(t)} disabled={busy}>关闭</button> : null}</div>

  return <div className="xb-orders-page">
    <div className="xb-page-title-row"><div><h2>工单管理</h2><p>处理用户工单：查看完整会话、回复用户并关闭已解决的工单。操作写入审计。</p></div><div className="xb-users-head-actions"><span className="xb-permission-badge">tickets.manage</span><button className="xb-primary-button" type="button" onClick={() => void load()} disabled={phase === 'loading'}>{phase === 'loading' ? '加载中…' : '刷新'}</button></div></div>
    <div className="xb-order-tabs" role="tablist" aria-label="工单状态">
      {([[0, '进行中'], [1, '已关闭'], ['', '全部']] as Array<[0 | 1 | '', string]>).map(([value, label]) => <button key={String(value)} type="button" role="tab" aria-selected={filters.status === value} className={filters.status === value ? 'is-active' : ''} onClick={() => tab(value)}>{label}</button>)}
    </div>
    <form className="xb-order-filters" onSubmit={submit}>
      <label><span>用户邮箱</span><input value={draft.email} onChange={(e) => setDraft({ ...draft, email: e.target.value })} placeholder="支持部分匹配" /></label>
      <label><span>主题</span><input value={draft.subject} onChange={(e) => setDraft({ ...draft, subject: e.target.value })} placeholder="支持部分匹配" /></label>
      <label><span>回复状态</span><select value={String(draft.reply_status)} onChange={(e) => setDraft({ ...draft, reply_status: e.target.value === '' ? '' : (Number(e.target.value) as 0 | 1) })}><option value="">全部</option><option value="0">待回复</option><option value="1">已回复</option></select></label>
      <label><span>优先级</span><select value={String(draft.level)} onChange={(e) => setDraft({ ...draft, level: e.target.value === '' ? '' : Number(e.target.value) })}><option value="">全部</option>{Object.entries(LEVEL).map(([k, v]) => <option key={k} value={k}>{v}</option>)}</select></label>
      <div className="xb-order-filter-actions"><button type="submit" className="xb-user-secondary">筛选</button><button type="button" className="xb-user-secondary" onClick={() => { setDraft(empty); setFilters(empty); setCurrent(1) }}>重置</button></div>
    </form>
    <NoticeBar notice={notice} />
    {phase === 'error' ? <div className="xb-users-error" role="alert"><strong>无法加载工单</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
    {phase === 'loading' && !page ? <div className="xb-users-state" role="status">正在加载工单…</div> : null}
    {phase !== 'error' && page && page.data.length === 0 ? <div className="xb-users-state"><strong>暂无工单</strong><span>没有符合条件的工单。</span></div> : null}
    {phase !== 'error' && page && page.data.length > 0 ? <section className="xb-users-table-card">
      <div className="xb-users-table-scroll xb-orders-desktop"><table className="xb-users-table"><thead><tr><th>#</th><th>主题</th><th>用户</th><th>优先级</th><th>状态</th><th>更新时间</th><th>操作</th></tr></thead><tbody>
        {page.data.map((t) => <tr key={t.id}><td>#{t.id}</td><td><strong>{t.subject}</strong></td><td>{t.user.email || '—'}<small>用户 #{t.user.id ?? '—'}</small></td><td>{LEVEL[t.level] ?? t.level}</td><td>{statusBadge(t)}</td><td>{epochTime(t.updated_at)}</td><td>{actions(t)}</td></tr>)}
      </tbody></table></div>
      <ul className="xb-orders-mobile">{page.data.map((t) => <li key={t.id}><div className="xb-order-card-head">{statusBadge(t)}<strong>#{t.id}</strong></div><div className="xb-order-card-body"><span>{t.subject}</span><span>{t.user.email}</span><span>优先级 {LEVEL[t.level] ?? t.level} · {epochTime(t.updated_at)}</span></div>{actions(t)}</li>)}</ul>
      <Pager current={current} total={page.total} pageSize={PAGE_SIZE} busy={phase === 'loading'} onPage={setCurrent} />
    </section> : null}
    {open ? <Modal title={`#${open.id} ${open.subject}`} kicker={<>工单会话 · <span style={{ textTransform: 'none' }}>{open.user.email}</span></>} onClose={() => setOpen(null)} wide
      footer={<><span>{open.status === 1 ? '工单已关闭，无法回复。' : '回复会将工单标记为已回复。'}</span><div>{open.status === 0 ? <button type="button" className="xb-user-secondary" onClick={() => void close(open)} disabled={busy}>关闭工单</button> : null}<button type="button" className="xb-user-secondary" onClick={() => setOpen(null)}>完成</button></div></>}>
      <div className="xb-ticket-thread" aria-live="polite">
        {open.messages.length === 0 ? <p className="xb-ops-muted">暂无消息。</p> : open.messages.map((m) => <div key={m.id} className={`xb-ticket-msg ${m.is_from_admin ? 'is-admin' : 'is-user'}`}><div className="xb-ticket-msg-meta">{m.is_from_admin ? (m.is_me ? '我（管理员）' : '管理员') : '用户'} · {epochTime(m.created_at)}</div><div className="xb-ticket-msg-body">{m.message}</div></div>)}
      </div>
      {open.status === 0 ? <form className="xb-ticket-reply" onSubmit={send}><textarea value={reply} onChange={(e) => setReply(e.target.value)} maxLength={10000} rows={4} placeholder="输入回复内容…" aria-label="回复内容" /><button type="submit" className="xb-primary-button" disabled={busy || !reply.trim()}>{busy ? '发送中…' : '发送回复'}</button></form> : null}
    </Modal> : null}
  </div>
}
