/// <reference types="vite/client" />

interface Window {
  routerBase?: string
  settings?: {
    title?: string
    description?: string
    logo?: string
    background_url?: string
    theme?: { color?: string }
    version?: string
  }
}
