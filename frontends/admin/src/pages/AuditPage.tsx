import { useCallback, useEffect, useRef, useState } from 'react'
import { useAdminApi } from '../api/client'
import { normalizeError, type AdminApiError, type AdminAuditEvent } from '../api/contract'
import { Empty, ErrorState, Loading, PageHeader } from '../components/ui'
import { fmtTime } from '../lib/format'

const PAGE_SIZE = 50

type Phase = 'loading' | 'ready' | 'error'

function outcomeClass(o: string): string {
  if (o === 'success' || o === 'ok') return 'success'
  if (o === 'denied' || o === 'forbidden') return 'denied'
  return 'failed'
}

export function AuditPage({ onRelogin }: { onRelogin: () => void }) {
  const api = useAdminApi()
  const [items, setItems] = useState<AdminAuditEvent[]>([])
  const [cursor, setCursor] = useState<number | null>(null)
  const [phase, setPhase] = useState<Phase>('loading')
  const [error, setError] = useState<AdminApiError | null>(null)
  const [more, setMore] = useState(false)
  const [moreError, setMoreError] = useState<AdminApiError | null>(null)
  const ctl = useRef<AbortController | null>(null)

  const loadFirst = useCallback(() => {
    ctl.current?.abort()
    const c = new AbortController()
    ctl.current = c
    setPhase('loading')
    setMoreError(null)
    api.audit({ limit: PAGE_SIZE }, { signal: c.signal }).then(
      (p) => {
        if (c.signal.aborted) return
        setItems(p.items)
        setCursor(p.next_cursor)
        setPhase('ready')
      },
      (e) => {
        if (c.signal.aborted) return
        setError(normalizeError(e))
        setPhase('error')
      },
    )
  }, [api])

  useEffect(() => {
    loadFirst()
    return () => ctl.current?.abort()
  }, [loadFirst])

  async function loadMore() {
    if (cursor === null || more) return
    const c = ctl.current
    setMore(true)
    setMoreError(null)
    try {
      const p = await api.audit({ cursor, limit: PAGE_SIZE }, c ? { signal: c.signal } : undefined)
      if (c?.signal.aborted) return
      setItems((prev) => [...prev, ...p.items])
      setCursor(p.next_cursor)
    } catch (e) {
      const f = normalizeError(e)
      if (f.kind === 'unauthorized') {
        setError(f)
        setPhase('error')
      } else if (f.kind !== 'aborted') {
        setMoreError(f)
      }
    } finally {
      setMore(false)
    }
  }

  return (
    <>
      <PageHeader
        title="审计日志"
        desc="管理操作记录，按 id 倒序，使用 cursor 分页"
        actions={<button className="btn" onClick={loadFirst}>刷新</button>}
      />
      {phase === 'loading' ? <Loading /> : null}
      {phase === 'error' && error ? <ErrorState error={error} onRetry={loadFirst} onRelogin={onRelogin} /> : null}
      {phase === 'ready' ? (
        items.length === 0 ? (
          <Empty title="暂无审计记录" desc="还没有任何管理操作被记录。" />
        ) : (
          <>
          <section className="audit-summary" aria-label="审计摘要">
            <div><span>已加载</span><strong>{items.length}</strong><em>每页 {PAGE_SIZE} 条</em></div>
            <div><span>成功</span><strong>{items.filter((i) => outcomeClass(i.outcome) === 'success').length}</strong><em>outcome 成功</em></div>
            <div><span>拒绝 / 失败</span><strong>{items.filter((i) => outcomeClass(i.outcome) !== 'success').length}</strong><em>需关注的操作</em></div>
            <div><span>ID 范围</span><strong className="mono">{items[items.length - 1].id}–{items[0].id}</strong><em>{cursor !== null ? '还有更早记录' : '已含全部记录'}</em></div>
            <div><span>时间跨度</span><strong className="mono small">{fmtTime(items[items.length - 1].created_at)}</strong><em>至 {fmtTime(items[0].created_at)}</em></div>
          </section>
          <section className="panel">
            <table className="table">
              <thead>
                <tr><th>ID</th><th>时间</th><th>操作者</th><th>动作</th><th>资源</th><th>结果</th><th>请求</th></tr>
              </thead>
              <tbody>
                {items.map((i) => (
                  <tr key={i.id}>
                    <td className="mono muted">{i.id}</td>
                    <td className="mono">{fmtTime(i.created_at)}</td>
                    <td>{i.actor_admin_id === null ? '系统' : `#${i.actor_admin_id}`}</td>
                    <td className="mono">{i.action}</td>
                    <td className="mono muted">
                      {i.resource_type}
                      {i.resource_id ? `:${i.resource_id}` : ''}
                    </td>
                    <td><span className={`result result-${outcomeClass(i.outcome)}`}>{i.outcome}</span></td>
                    <td className="mono muted">{i.request_id ?? '—'}</td>
                  </tr>
                ))}
              </tbody>
            </table>
            <div className="pager">
              {moreError ? (
                <span className="form-error inline" role="alert">
                  加载下一页失败{moreError.status ? `（${moreError.status}）` : ''}：{moreError.code}
                </span>
              ) : null}
              {cursor !== null ? (
                <span className="muted pager-note">已显示 {items.length} 条，仍有更多</span>
              ) : null}
              {cursor !== null ? (
                <button className="btn" onClick={loadMore} disabled={more}>
                  {more ? '加载中…' : moreError ? '重试下一页' : '加载下一页'}
                </button>
              ) : (
                <span className="muted">第 1–{items.length} 条 · 已到末页，共 {items.length} 条</span>
              )}
            </div>
          </section>
          </>
        )
      ) : null}
    </>
  )
}
