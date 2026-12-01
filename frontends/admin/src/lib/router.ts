import { useSyncExternalStore } from 'react'

const BASE = '/admin'
export type RoutePath =
  | '/login'
  | '/'
  | '/diagnostics'
  | '/diagnostics/audit'
  | '/diagnostics/capabilities'
  | '/diagnostics/schema'
  | '/business/system'
  | '/business/plugin'
  | '/business/theme'
  | '/business/notice'
  | '/business/payment'
  | '/business/knowledge'
  | '/business/machine'
  | '/business/nodes'
  | '/business/groups'
  | '/business/routes'
  | '/business/plans'
  | '/business/orders'
  | '/business/coupons'
  | '/business/gift-card'
  | '/business/users'
  | '/business/tickets'
  | '/404'
const KNOWN: RoutePath[] = ['/login', '/', '/diagnostics', '/diagnostics/audit', '/diagnostics/capabilities', '/diagnostics/schema', '/business/system', '/business/plugin', '/business/theme', '/business/notice', '/business/payment', '/business/knowledge', '/business/machine', '/business/nodes', '/business/groups', '/business/routes', '/business/plans', '/business/orders', '/business/coupons', '/business/gift-card', '/business/users', '/business/tickets']

function currentPath(): RoutePath {
  let p = window.location.pathname
  if (p.startsWith(BASE)) p = p.slice(BASE.length)
  if (!p.startsWith('/')) p = '/' + p
  if (p.length > 1 && p.endsWith('/')) p = p.slice(0, -1)
  return (KNOWN as string[]).includes(p) ? (p as RoutePath) : '/404'
}

let snapshot: RoutePath = typeof window === 'undefined' ? '/' : currentPath()
const listeners = new Set<() => void>()
function sync() { const next = currentPath(); if (next !== snapshot) { snapshot = next; listeners.forEach((listener) => listener()) } }
if (typeof window !== 'undefined') window.addEventListener('popstate', sync)
export function href(path: RoutePath): string { return path === '/' ? `${BASE}/` : `${BASE}${path}` }
export function navigate(path: RoutePath, replace = false): void { const url = href(path); if (replace) window.history.replaceState(null, '', url); else window.history.pushState(null, '', url); sync() }
export function useRoute(): RoutePath { return useSyncExternalStore((cb) => { listeners.add(cb); return () => listeners.delete(cb) }, () => snapshot, () => '/') }
