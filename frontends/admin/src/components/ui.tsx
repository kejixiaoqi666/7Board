import type { ReactNode } from 'react'
import type { AdminApiError, CapabilityState, HealthState } from '../api/contract'
import type { ResourceState } from '../lib/useResource'

const STATE_LABEL: Record<string, string> = {
  ok: '正常',
  enabled: '读写',
  readonly: '只读',
  shadow: '兼容/影子',
  degraded: '降级',
  disabled: '未开放',
}

export function StatusBadge({ state }: { state: HealthState | CapabilityState | 'readonly' }) {
  return (
    <span className={`badge badge-${state}`}>
      <i aria-hidden="true" />
      {STATE_LABEL[state] ?? state}
    </span>
  )
}

export function PageHeader({ title, desc, actions }: { title: string; desc?: string; actions?: ReactNode }) {
  return (
    <header className="page-head">
      <div>
        <h1>{title}</h1>
        {desc ? <p>{desc}</p> : null}
      </div>
      {actions ? <div className="page-actions">{actions}</div> : null}
    </header>
  )
}

export function Loading({ label = '加载中' }: { label?: string }) {
  return (
    <div className="state state-loading" role="status" aria-live="polite">
      <span className="spinner" aria-hidden="true" />
      <span>{label}…</span>
    </div>
  )
}

export function Empty({ title, desc }: { title: string; desc?: string }) {
  return (
    <div className="state state-empty">
      <strong>{title}</strong>
      {desc ? <span>{desc}</span> : null}
    </div>
  )
}

/** 按 SDK 的错误 kind 给出文案；code 为稳定错误码，可安全展示。 */
export function describeFailure(err: AdminApiError): { title: string; desc: string } {
  switch (err.kind) {
    case 'unauthorized':
      return { title: '会话已失效', desc: '管理员会话已过期或无效，请重新登录。' }
    case 'forbidden':
      return { title: '无权访问', desc: '当前管理员账号没有访问该资源的权限。' }
    case 'unavailable':
      return { title: '服务暂不可用', desc: '后端当前处于降级或维护状态（503），请稍后重试。' }
    case 'rate_limited':
      return { title: '请求过于频繁', desc: '请稍后再试。' }
    case 'timeout':
      return { title: '请求超时', desc: '后端响应过慢，请重试。' }
    case 'network':
      return { title: '网络错误', desc: '无法连接管理接口，请检查网络。' }
    case 'invalid_response':
      return { title: '响应格式异常', desc: `接口返回了无法识别的数据（${err.code}）。` }
    case 'aborted':
      return { title: '请求已取消', desc: '请求被中止。' }
    default:
      return { title: err.status ? `请求失败（${err.status}）` : '请求失败', desc: `错误码：${err.code}` }
  }
}

export function ErrorState({
  error,
  onRetry,
  onRelogin,
}: {
  error: AdminApiError
  onRetry?: () => void
  onRelogin?: () => void
}) {
  const { title, desc } = describeFailure(error)
  const noRetry = error.kind === 'unauthorized' || error.kind === 'forbidden'
  return (
    <div className={`state state-error status-${error.status || 'net'}`} role="alert">
      {error.status ? <code className="http-code">{error.status}</code> : null}
      <strong>{title}</strong>
      <span>{desc}</span>
      <div className="state-actions">
        {error.kind === 'unauthorized' && onRelogin ? (
          <button className="btn btn-primary" onClick={onRelogin}>
            重新登录
          </button>
        ) : null}
        {!noRetry && onRetry ? (
          <button className="btn" onClick={onRetry}>
            重试
          </button>
        ) : null}
      </div>
    </div>
  )
}

/** 统一承载 loading / error / ready 三态。 */
export function Resource<T>({
  state,
  onRetry,
  onRelogin,
  children,
}: {
  state: ResourceState<T>
  onRetry: () => void
  onRelogin: () => void
  children: (data: T) => ReactNode
}) {
  if (state.phase === 'loading') return <Loading />
  if (state.phase === 'error') return <ErrorState error={state.error} onRetry={onRetry} onRelogin={onRelogin} />
  return <>{children(state.data)}</>
}

export function StatusBanner({ status, children }: { status: HealthState; children: ReactNode }) {
  if (status === 'ok') return null
  return (
    <div className={`banner banner-${status}`} role="status">
      <StatusBadge state={status} />
      <span>{children}</span>
    </div>
  )
}
