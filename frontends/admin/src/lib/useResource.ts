import { useCallback, useEffect, useRef, useState } from 'react'
import { AdminApiError, normalizeError } from '../api/contract'
import { XboardApiError } from '@sevenboard/admin-api'

export type ResourceState<T> =
  | { phase: 'loading' }
  | { phase: 'error'; error: AdminApiError }
  | { phase: 'ready'; data: T }

/** 通用加载器：切换/卸载时取消在途请求，reload 可重试。 */
export function useResource<T>(load: (signal: AbortSignal) => Promise<T>, deps: unknown[]) {
  const [state, setState] = useState<ResourceState<T>>({ phase: 'loading' })
  const [tick, setTick] = useState(0)
  const loadRef = useRef(load)
  loadRef.current = load

  useEffect(() => {
    const ctl = new AbortController()
    setState({ phase: 'loading' })
    loadRef.current(ctl.signal).then(
      (data) => {
        if (!ctl.signal.aborted) setState({ phase: 'ready', data })
      },
      (err) => {
        if (!ctl.signal.aborted) {
          const error = err instanceof XboardApiError
            ? new AdminApiError({ kind: err.kind === 'network' ? 'network' : err.kind === 'unavailable' ? 'unavailable' : err.kind === 'unauthorized' ? 'unauthorized' : err.kind === 'forbidden' ? 'forbidden' : err.kind === 'server_error' ? 'server_error' : 'bad_request', status: err.status, code: err.code })
            : normalizeError(err)
          setState({ phase: 'error', error })
        }
      },
    )
    return () => ctl.abort()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, tick])

  const reload = useCallback(() => setTick((t) => t + 1), [])
  return { state, reload }
}
