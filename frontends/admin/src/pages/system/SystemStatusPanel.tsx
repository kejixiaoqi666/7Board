import { useCallback, useEffect, useMemo, useState } from 'react'
import { createXboardQueueApi, type XboardAdminApi, type XboardFailedJobPage, type XboardQueueMaster, type XboardQueueStats, type XboardQueueWorkload, type XboardSystemStatus } from '@sevenboard/admin-api'
import { apiErrorText, unixTime } from '../shared'

const err = (e: unknown) => apiErrorText(e, '系统状态', 'settings.manage')
const duration = (s: number | null) => {
  if (s === null) return '—'
  const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60)
  return d ? `${d} 天 ${h} 小时` : h ? `${h} 小时 ${m} 分` : `${m} 分 ${s % 60} 秒`
}
interface Snapshot { status: XboardSystemStatus; stats: XboardQueueStats; workload: XboardQueueWorkload[]; masters: XboardQueueMaster[] }

export function SystemStatusPanel({ api }: { api: XboardAdminApi }) {
  const queue = useMemo(() => createXboardQueueApi(api), [api])
  const [snap, setSnap] = useState<Snapshot | null>(null)
  const [failed, setFailed] = useState<XboardFailedJobPage | null>(null)
  const [page, setPage] = useState(1)
  const [phase, setPhase] = useState<'loading' | 'ready' | 'error'>('loading')
  const [error, setError] = useState<unknown>(null)
  const [open, setOpen] = useState<string | null>(null)

  const load = useCallback(async () => {
    setPhase('loading'); setError(null)
    try {
      const [status, stats, workload, masters, jobs] = await Promise.all([queue.systemStatus(), queue.queueStats(), queue.queueWorkload(), queue.queueMasters(), queue.failedJobs(page, 10)])
      setSnap({ status, stats, workload, masters }); setFailed(jobs); setPhase('ready')
    } catch (cause) { setError(cause); setPhase('error') }
  }, [queue, page])
  useEffect(() => { void load() }, [load])

  if (phase === 'error') return <div className="xb-users-error" role="alert"><strong>无法加载系统状态</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div>
  if (!snap) return <div className="xb-users-state" role="status">正在加载系统状态…</div>
  const { status, stats, workload, masters } = snap
  const schemaOk = status.schema_version !== null && status.schema_version === status.expected_schema_version
  const pages = failed ? Math.max(1, Math.ceil(failed.total / failed.pageSize)) : 1
  return <>
    <div className="xb-action-notice" role="note">7Board 不使用 Horizon/Redis：队列数据来自 PostgreSQL 的 job_runs 与 mail_outbox；当前没有常驻队列进程，因此进程数为 0。在线更新已禁用，请通过部署流水线发布。</div>
    <section className="xb-sysstat-grid" aria-label="运行状态">
      <div className={`xb-sysstat-card ${status.database ? 'is-ok' : 'is-bad'}`}><span>数据库</span><strong>{status.database ? '正常' : '异常'}</strong><small>架构版本 {status.schema_version ?? '—'} / 期望 {status.expected_schema_version ?? '—'}{schemaOk ? '' : '（不一致）'}</small></div>
      <div className={`xb-sysstat-card ${status.schedule ? 'is-ok' : 'is-warn'}`}><span>后台任务</span><strong>{status.schedule ? '近 2 分钟有完成' : '近期无完成'}</strong><small>最后完成：{status.schedule_last_runtime ? unixTime(status.schedule_last_runtime) : '从未'}</small></div>
      <div className="xb-sysstat-card"><span>服务进程</span><strong>{duration(status.uptime_seconds)}</strong><small>构建 {status.build_id || '—'} · 启动 {status.started_at ? unixTime(status.started_at) : '—'}</small></div>
      <div className={`xb-sysstat-card ${stats.failedJobs ? 'is-bad' : 'is-ok'}`}><span>失败任务（{Math.round(stats.periods.failedJobs / 1440)} 天）</span><strong>{stats.failedJobs}</strong><small>近 {stats.periods.recentJobs} 分钟任务 {stats.recentJobs} · 每分钟完成 {stats.jobsPerMinute}</small></div>
    </section>
    <section className="xb-users-table-card"><div className="xb-content-group"><strong>队列负载</strong><small>吞吐最高：{stats.queueWithMaxThroughput ?? '—'} · 耗时最长：{stats.queueWithMaxRuntime ?? '—'}</small><button type="button" className="xb-user-secondary" onClick={() => void load()} disabled={phase === 'loading'}>{phase === 'loading' ? '刷新中…' : '刷新'}</button></div>
      {workload.length === 0 ? <div className="xb-users-state">暂无队列任务记录。</div> : <div className="xb-table-scroll"><table className="xb-sysstat-table"><thead><tr><th>队列</th><th>待处理</th><th>最长等待</th><th>进程</th></tr></thead>
        <tbody>{workload.map((q) => <tr key={q.name}><td><code>{q.name}</code></td><td>{q.length}</td><td>{q.length ? duration(q.wait) : '—'}</td><td>{q.processes}</td></tr>)}</tbody></table></div>}
    </section>
    <section className="xb-users-table-card"><div className="xb-content-group"><strong>服务实例</strong></div>
      <ul className="xb-content-list">{masters.map((m) => <li key={`${m.name}-${m.pid}`}><div className="xb-content-main"><div className="xb-content-title"><span className="xb-content-dot is-on" aria-hidden="true" /><strong>{m.name}</strong><span className="xb-content-tag">PID {m.pid}</span><span className="xb-content-tag">{m.status}</span></div><small>构建 {m.build_id || '—'} · 启动于 {m.started_at ? unixTime(m.started_at) : '—'}</small></div></li>)}</ul>
    </section>
    <section className="xb-users-table-card"><div className="xb-content-group"><strong>失败任务</strong><small>共 {failed?.total ?? 0} 条；不展示任务载荷与邮件变量</small></div>
      {!failed || failed.data.length === 0 ? <div className="xb-users-state">没有失败任务。</div> : <ul className="xb-content-list">{failed.data.map((j) => <li key={j.id}><div className="xb-content-main">
        <div className="xb-content-title"><span className="xb-content-dot" aria-hidden="true" /><strong>{j.queue}</strong><span className="xb-content-tag">尝试 {j.attempts} 次</span><span className="xb-content-tag">{unixTime(j.failed_at)}</span></div>
        <small className="xb-sysstat-error">{open === j.id ? j.exception || '（无错误信息）' : (j.exception || '（无错误信息）').slice(0, 120)}</small></div>
        <div className="xb-user-actions">{j.exception.length > 120 ? <button type="button" onClick={() => setOpen(open === j.id ? null : j.id)}>{open === j.id ? '收起' : '展开'}</button> : null}</div></li>)}</ul>}
      {failed && failed.total > failed.pageSize ? <div className="xb-user-form-foot"><span>第 {page} / {pages} 页</span><div><button type="button" className="xb-user-secondary" disabled={page <= 1 || phase === 'loading'} onClick={() => setPage(page - 1)}>上一页</button><button type="button" className="xb-user-secondary" disabled={page >= pages || phase === 'loading'} onClick={() => setPage(page + 1)}>下一页</button></div></div> : null}
    </section>
  </>
}
