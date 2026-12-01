/**
 * 管理端与 @sevenboard/admin-api 的唯一耦合点：直接使用 SDK 的真实类型与错误类。
 */
import { AdminApiError, createAdminApi, type AdminApi } from '@sevenboard/admin-api'

export { AdminApiError }
export type {
  AdminApi,
  AdminAuditEvent,
  AdminAuditPage,
  AdminAuditQuery,
  AdminCapabilities,
  AdminFeatureFlags,
  AdminProfile,
  AdminSchemaColumn,
  AdminSchemaSnapshot,
  AdminSession,
  AdminSummary,
} from '@sevenboard/admin-api'

/** 页面使用的客户端：SDK 的 API 子集（不暴露 setToken 等内部方法）。 */
export type AdminClient = Pick<
  AdminApi,
  'login' | 'logout' | 'me' | 'summary' | 'capabilities' | 'schema' | 'audit' | 'clearToken'
>

/** 管理员页面本地会话；authData 是裸 token（不含 "Bearer "）。 */
export interface AdminSessionInfo {
  authData: string
  email?: string
}

/** 页面状态徽标：由真实响应推导，而非后端直接给出。 */
export type HealthState = 'ok' | 'degraded' | 'shadow'
export type CapabilityState = 'enabled' | 'shadow' | 'degraded' | 'disabled'

/** 把任意异常归一为 AdminApiError（SDK 已保证其自身错误不含敏感内容）。 */
export function normalizeError(err: unknown): AdminApiError {
  if (err instanceof AdminApiError) return err
  return new AdminApiError({ kind: 'client', status: 0, code: 'unexpected_error' })
}

/** SDK 以 getToken 每次读取裸 token，SDK 自行加上 "Bearer "。 */
export function buildClient(getToken: () => string | null, apiBase = '/api'): AdminClient {
  return createAdminApi({ baseUrl: `${apiBase.replace(/\/+$/, '')}/v1`, getToken })
}
