// 用户端业务页共享：API 实例、鉴权失效判定、金额/流量/时间格式化、通用加载器。
import { onBeforeUnmount, ref, type Ref } from 'vue'
import { AccountApiError, createAccountApi } from '@sevenboard/api'

export const api = createAccountApi({
  baseUrl: import.meta.env.VITE_API_BASE_URL || `${(window.routerBase || '/').replace(/\/$/, '')}/api/v1`,
  getAuthData: () => sessionStorage.getItem('auth_data'),
})

/** 用户端接口未登录统一返回 401/403（上游信封 403“未登录或登陆已过期”）。 */
export function authExpired(error: unknown): boolean {
  return error instanceof AccountApiError && (error.code === 'AUTH_REQUIRED' || error.status === 401 || error.status === 403)
}

/** 服务端业务失败文案（已由 SDK 脱敏截断）；网络/解析类错误用调用方兜底文案。 */
export function errorText(error: unknown, fallback: string): string {
  return error instanceof AccountApiError && error.code === 'HTTP_ERROR' && !/^Request failed/.test(error.message) ? error.message : fallback
}

export const yuan = (minor: number) => `¥${(minor / 100).toFixed(2)}`
export function traffic(bytes: number): string {
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  let value = bytes
  let unit = 0
  while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit++ }
  return `${value.toFixed(unit === 0 ? 0 : 2)} ${units[unit]}`
}
export const dateTime = (unix: number | null | undefined) => (unix ? new Date(unix * 1000).toLocaleString('zh-CN', { hour12: false }) : '—')
export const date = (unix: number | null | undefined) => (unix ? new Date(unix * 1000).toLocaleDateString('zh-CN') : '—')

export function newIdempotencyKey(): string {
  return typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
    ? crypto.randomUUID()
    : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`
}

export async function copyText(text: string): Promise<boolean> {
  try { await navigator.clipboard.writeText(text); return true } catch { return false }
}

/**
 * 单飞加载器：同一时刻只有一个读取；会话被替换、组件卸载或更晚的读取开始后，旧结果一律丢弃。
 * 鉴权失效时调用 onExpired，由外壳统一退出登录。
 */
export function useLoader<T>(fetcher: () => Promise<T>, onExpired: () => void): {
  data: Ref<T | null>; loading: Ref<boolean>; failed: Ref<boolean>; load: (force?: boolean) => Promise<void>
} {
  const data = ref(null) as Ref<T | null>
  const loading = ref(false)
  const failed = ref(false)
  let generation = 0
  let disposed = false
  async function load(force = false) {
    if (disposed || (loading.value && !force)) return
    const current = ++generation
    const session = sessionStorage.getItem('auth_data')
    if (!session) { onExpired(); return }
    loading.value = true
    failed.value = false
    try {
      const result = await fetcher()
      if (disposed || current !== generation || session !== sessionStorage.getItem('auth_data')) return
      data.value = result
    } catch (error) {
      if (disposed || current !== generation) return
      failed.value = true
      if (authExpired(error)) onExpired()
    } finally {
      if (!disposed && current === generation) loading.value = false
    }
  }
  onBeforeUnmount(() => { disposed = true; generation++ })
  return { data, loading, failed, load }
}
