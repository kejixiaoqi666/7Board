export interface AdminRuntimeConfig {
  apiBase: string
  adminPath: string
  locale: 'zh-CN' | 'en-US'
  theme: 'light' | 'dark'
  version: string
}

declare global {
  interface Window {
    __SEVENBOARD_ADMIN__?: Partial<AdminRuntimeConfig>
  }
}

const injected = typeof window !== 'undefined' ? window.__SEVENBOARD_ADMIN__ : undefined

export const adminRuntime: AdminRuntimeConfig = {
  apiBase: injected?.apiBase || import.meta.env.VITE_ADMIN_API_BASE || '/api',
  adminPath: injected?.adminPath || import.meta.env.VITE_ADMIN_PATH || 'admin',
  locale: injected?.locale === 'en-US' ? 'en-US' : 'zh-CN',
  theme: injected?.theme === 'dark' ? 'dark' : 'light',
  version: injected?.version || '7Board native',
}
