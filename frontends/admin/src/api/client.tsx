import { createContext, useContext, useMemo, type ReactNode } from 'react'
import { buildClient, type AdminClient } from './contract'
import { createXboardAdminApi, type XboardAdminApi } from '@sevenboard/admin-api'
import { getSession } from '../lib/session'
import { adminRuntime } from '../app/runtime'

const Ctx = createContext<AdminClient | null>(null)
const XboardCtx = createContext<XboardAdminApi | null>(null)

/** 客户端每次请求读取管理员会话（sevenboard_admin_session）里的裸 token，绝不读取用户端 auth_data。 */
export function AdminApiProvider({ children }: { children: ReactNode }) {
  const token = () => getSession()?.authData ?? null
  const client = useMemo(() => buildClient(token, adminRuntime.apiBase), [])
  const xboard = useMemo(() => createXboardAdminApi({ baseUrl: `${adminRuntime.apiBase}/v2`, adminPath: adminRuntime.adminPath, getToken: token }), [])
  return <Ctx.Provider value={client}><XboardCtx.Provider value={xboard}>{children}</XboardCtx.Provider></Ctx.Provider>
}

export function useAdminApi(): AdminClient {
  const c = useContext(Ctx)
  if (!c) throw new Error('AdminApiProvider 缺失')
  return c
}

export function useXboardAdminApi(): XboardAdminApi {
  const c = useContext(XboardCtx)
  if (!c) throw new Error('AdminApiProvider 缺失')
  return c
}
