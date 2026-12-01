import { useSyncExternalStore } from 'react'
import type { AdminSessionInfo } from '../api/contract'

/** 管理员会话命名空间；与用户端 auth_data 完全隔离。 */
export const ADMIN_SESSION_KEY = 'sevenboard_admin_session'

let cache: AdminSessionInfo | null | undefined
const listeners = new Set<() => void>()

function read(): AdminSessionInfo | null {
  try {
    const raw = window.sessionStorage.getItem(ADMIN_SESSION_KEY)
    if (!raw) return null
    const v = JSON.parse(raw) as Partial<AdminSessionInfo>
    return typeof v.authData === 'string' && v.authData ? { authData: v.authData, email: v.email } : null
  } catch {
    return null
  }
}

export function getSession(): AdminSessionInfo | null {
  if (cache === undefined) cache = read()
  return cache
}

function emit() {
  listeners.forEach((l) => l())
}

export function setSession(s: AdminSessionInfo): void {
  cache = s
  try {
    window.sessionStorage.setItem(ADMIN_SESSION_KEY, JSON.stringify(s))
  } catch {
    /* 存储不可用时仅保留内存会话 */
  }
  emit()
}

export function clearSession(): void {
  cache = null
  try {
    window.sessionStorage.removeItem(ADMIN_SESSION_KEY)
  } catch {
    /* ignore */
  }
  emit()
}

export function useSession(): AdminSessionInfo | null {
  return useSyncExternalStore(
    (cb) => {
      listeners.add(cb)
      return () => listeners.delete(cb)
    },
    getSession,
    () => null,
  )
}
