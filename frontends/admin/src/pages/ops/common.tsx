import { XboardApiError } from '@sevenboard/admin-api'

export function opsErrorText(error: unknown, area: string, permission: string): string {
  if (error instanceof XboardApiError) {
    if (error.kind === 'unauthorized') return '管理员会话已失效，请重新登录。'
    if (error.kind === 'forbidden') return `当前账号没有${area}权限（${permission}）。`
    if (error.kind === 'unavailable') return `${area}服务暂不可用，请稍后重试。`
    if (error.kind === 'network') return `无法连接${area}服务，请检查控制面。`
    if (error.code === 'xboard_request_failed' || error.kind === 'bad_request') return '请求被拒绝或数据已变化，请检查输入后刷新重试。'
    return `${area}服务请求失败（${error.code}）。`
  }
  return `${area}服务返回了无法识别的错误。`
}

export function epochTime(epoch: number | null | undefined): string {
  if (!epoch) return '—'
  const d = new Date(epoch * 1000)
  const p = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`
}

export type Notice = { tone: 'ok' | 'error'; text: string } | null
export function NoticeBar({ notice }: { notice: Notice }) {
  if (!notice) return null
  return <div className={notice.tone === 'ok' ? 'xb-action-notice' : 'xb-editor-error'} role={notice.tone === 'ok' ? 'status' : 'alert'}>{notice.text}</div>
}

export function Pager({ current, total, pageSize, busy, onPage }: { current: number; total: number; pageSize: number; busy: boolean; onPage: (page: number) => void }) {
  const pages = Math.max(1, Math.ceil(total / pageSize))
  return <div className="xb-users-pager"><span>第 {current} / {pages} 页 · 共 {total} 条</span><button type="button" disabled={current <= 1 || busy} onClick={() => onPage(current - 1)}>上一页</button><button type="button" disabled={current >= pages || busy} onClick={() => onPage(current + 1)}>下一页</button></div>
}

export function Modal({ title, kicker, onClose, children, footer, wide, onSubmit }: { title: string; kicker?: React.ReactNode; onClose: () => void; children: React.ReactNode; footer?: React.ReactNode; wide?: boolean; onSubmit?: (event: React.FormEvent) => void }) {
  const inner = <>
    <div className="xb-user-form-body">{children}</div>
    {footer ? <div className="xb-user-form-foot">{footer}</div> : null}
  </>
  return <div className="xb-modal-backdrop" role="presentation" onMouseDown={(e) => { if (e.target === e.currentTarget) onClose() }}>
    <section className={`xb-user-modal${wide ? ' xb-ops-modal-wide' : ''}`} role="dialog" aria-modal="true" aria-label={title}>
      <div className="xb-user-modal-head"><div>{kicker ? <span className="xb-placeholder-kicker">{kicker}</span> : null}<h3>{title}</h3></div><button type="button" className="xb-modal-close" onClick={onClose} aria-label="关闭">×</button></div>
      {onSubmit ? <form className="xb-user-form" onSubmit={onSubmit}>{inner}</form> : inner}
    </section>
  </div>
}

/** Saves text as a file (UTF-8 with BOM for Excel compatibility when missing). */
export function downloadText(text: string, filename: string, type = 'text/csv;charset=utf-8') {
  const body = text.startsWith('\uFEFF') ? text : `\uFEFF${text}`
  const url = URL.createObjectURL(new Blob([body], { type }))
  const a = document.createElement('a')
  a.href = url; a.download = filename; document.body.appendChild(a); a.click(); a.remove()
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}

/** yyyy-mm-ddThh:mm (local) <-> epoch seconds for datetime-local inputs. */
export function toLocalInput(epoch: number | null | undefined): string {
  if (!epoch) return ''
  const d = new Date(epoch * 1000)
  const p = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}T${p(d.getHours())}:${p(d.getMinutes())}`
}
export function fromLocalInput(value: string): number | null {
  if (!value) return null
  const ms = new Date(value).getTime()
  return Number.isFinite(ms) ? Math.floor(ms / 1000) : null
}
export function intOrNull(value: string): number | null | 'invalid' {
  const t = value.trim()
  if (!t) return null
  if (!/^\d+$/.test(t)) return 'invalid'
  const n = Number(t)
  return Number.isSafeInteger(n) ? n : 'invalid'
}
