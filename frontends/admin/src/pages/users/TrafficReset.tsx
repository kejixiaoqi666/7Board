import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { fetchTrafficResetLogs, fetchTrafficResetStats, fetchUserTrafficResetHistory, resetUserTraffic, type XboardAdminApi, type XboardPage, type XboardTrafficResetHistory, type XboardTrafficResetLog, type XboardTrafficResetStats } from '@sevenboard/admin-api'
import { fmtBytes } from '../../lib/format'
import { Modal, Pager, epochTime, opsErrorText } from '../ops/common'

const err = (e: unknown) => opsErrorText(e, '流量重置', 'users.manage')
const SOURCES: Record<string, string> = { manual: '手动重置', cron: '定时任务', order: '订单', gift_card: '礼品卡' }
const TYPES: Record<string, string> = { monthly: '按月重置', first_day_month: '每月1号', yearly: '按年重置', first_day_year: '每年1月1日', manual: '手动重置', purchase: '购买重置包' }
const PAGE_SIZE = 20

/** 全局流量重置日志 + 统计（用户管理页「重置日志」入口）。 */
export function TrafficResetLogsModal({ api, onClose }: { api: XboardAdminApi; onClose: () => void }) {
  const [draft, setDraft] = useState({ user_email: '', trigger_source: '', reset_type: '', start_date: '', end_date: '' })
  const [filters, setFilters] = useState(draft)
  const [current, setCurrent] = useState(1)
  const [page, setPage] = useState<XboardPage<XboardTrafficResetLog> | null>(null)
  const [stats, setStats] = useState<XboardTrafficResetStats | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(true)
  const load = useCallback(async () => {
    setBusy(true); setError(null)
    try {
      const [p, s] = await Promise.all([fetchTrafficResetLogs(api, { page: current, per_page: PAGE_SIZE, ...filters }), fetchTrafficResetStats(api, 30)])
      setPage(p); setStats(s)
    } catch (cause) { setError(err(cause)) } finally { setBusy(false) }
  }, [api, current, filters])
  useEffect(() => { void load() }, [load])
  const submit = (e: FormEvent) => { e.preventDefault(); if (draft.start_date && draft.end_date && draft.end_date < draft.start_date) { setError('结束日期不能早于开始日期。'); return } setCurrent(1); setFilters({ ...draft, user_email: draft.user_email.trim() }) }
  return <Modal title="流量重置日志" kicker="Traffic reset" onClose={onClose} wide footer={<><span>近 30 天：共 {stats?.total_resets ?? '—'} 次，手动 {stats?.manual_resets ?? '—'}，定时 {stats?.cron_resets ?? '—'}，购买 {stats?.purchase_resets ?? '—'}</span><div><button type="button" className="xb-primary-button" onClick={onClose}>关闭</button></div></>}>
    <form className="xb-order-filters" onSubmit={submit}>
      <label><span>用户邮箱</span><input value={draft.user_email} onChange={(e) => setDraft({ ...draft, user_email: e.target.value })} placeholder="部分匹配" /></label>
      <label><span>来源</span><select value={draft.trigger_source} onChange={(e) => setDraft({ ...draft, trigger_source: e.target.value })}><option value="">全部</option>{Object.entries(SOURCES).map(([k, v]) => <option key={k} value={k}>{v}</option>)}</select></label>
      <label><span>类型</span><select value={draft.reset_type} onChange={(e) => setDraft({ ...draft, reset_type: e.target.value })}><option value="">全部</option>{Object.entries(TYPES).map(([k, v]) => <option key={k} value={k}>{v}</option>)}</select></label>
      <label><span>开始日期</span><input type="date" value={draft.start_date} onChange={(e) => setDraft({ ...draft, start_date: e.target.value })} /></label>
      <label><span>结束日期</span><input type="date" value={draft.end_date} onChange={(e) => setDraft({ ...draft, end_date: e.target.value })} /></label>
      <div className="xb-order-filter-actions"><button type="submit" className="xb-user-secondary">筛选</button></div>
    </form>
    {error ? <div className="xb-users-error" role="alert"><strong>无法加载日志</strong><span>{error}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
    {busy && !page ? <div className="xb-users-state" role="status">正在加载…</div> : null}
    {page && page.data.length === 0 ? <div className="xb-users-state"><strong>暂无重置记录</strong></div> : null}
    {page && page.data.length > 0 ? <><ResetList logs={page.data} showUser /><Pager current={current} total={page.total} pageSize={PAGE_SIZE} busy={busy} onPage={setCurrent} /></> : null}
  </Modal>
}

function ResetList({ logs, showUser }: { logs: XboardTrafficResetLog[]; showUser?: boolean }) {
  return <div className="xb-history-list">{logs.map((l) => <article className="xb-history-item" key={l.id}><div><strong>{showUser ? `${l.user_email} · ` : ''}{l.trigger_source_name} · {l.reset_type_name}</strong><span>重置前 {fmtBytes(l.old_total)}（↑{fmtBytes(l.old_upload)} ↓{fmtBytes(l.old_download)}）{l.reason ? ` · 原因：${l.reason}` : ''}</span></div><time>{epochTime(l.reset_time)}</time></article>)}</div>
}

/** 单个用户的重置历史 + 带原因的手动重置。 */
export function UserTrafficResetModal({ api, userId, email, onClose, onDone }: { api: XboardAdminApi; userId: number; email: string; onClose: () => void; onDone: (text: string) => void }) {
  const [data, setData] = useState<XboardTrafficResetHistory | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [reason, setReason] = useState('')
  const [busy, setBusy] = useState(false)
  const load = useCallback(async () => { setError(null); try { setData(await fetchUserTrafficResetHistory(api, userId, 20)) } catch (cause) { setError(err(cause)) } }, [api, userId])
  useEffect(() => { void load() }, [load])
  const submit = async (e: FormEvent) => {
    e.preventDefault()
    if (!window.confirm(`确认将 ${email} 的已用流量清零？该操作会记录到重置日志与审计。`)) return
    setBusy(true); setError(null)
    try { await resetUserTraffic(api, userId, reason); setReason(''); await load(); onDone(`${email} 的流量已重置。`) } catch (cause) { setError(cause && typeof cause === 'object' && 'kind' in cause && (cause as { kind: string }).kind === 'bad_request' ? '该用户当前不可重置（需有效订阅且未封禁/未过期）。' : err(cause)) } finally { setBusy(false) }
  }
  return <Modal title="流量重置" kicker={<span style={{ textTransform: 'none' }}>{email}</span>} onClose={onClose} onSubmit={submit} footer={<><span>{data ? `累计重置 ${data.user.reset_count} 次 · 上次 ${epochTime(data.user.last_reset_at)} · 下次 ${epochTime(data.user.next_reset_at)}` : '加载中…'}</span><div><button type="button" className="xb-user-secondary" onClick={onClose} disabled={busy}>关闭</button><button type="submit" className="xb-primary-button" disabled={busy}>{busy ? '重置中…' : '立即重置流量'}</button></div></>}>
    <label className="xb-form-wide"><span>重置原因（可选，最多 255 字）</span><input value={reason} maxLength={255} onChange={(e) => setReason(e.target.value)} placeholder="例如：客服补偿" /></label>
    {error ? <div className="xb-editor-error" role="alert">{error}</div> : null}
    <h4 className="xb-ops-subtitle">最近重置记录</h4>
    {!data && !error ? <div className="xb-users-state" role="status">正在加载…</div> : null}
    {data && data.history.length === 0 ? <p className="xb-ops-muted">暂无重置记录。</p> : null}
    {data && data.history.length > 0 ? <ResetList logs={data.history} /> : null}
  </Modal>
}
