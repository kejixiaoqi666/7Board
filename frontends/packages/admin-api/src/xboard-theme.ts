// XBoard 主题管理 SDK（V2/Admin/ThemeController）。上传只做清单校验与存档，不渲染；
// 7Board 只渲染内置 Xboard（renderable=true）。
import { XboardApiError, type XboardAdminApi } from './xboard.ts'

export type XboardThemeFieldType = 'input' | 'textarea' | 'select'
export interface XboardThemeField { label: string; placeholder: string; field_name: string; field_type: XboardThemeFieldType; select_options?: Record<string, string>; default_value?: string }
export interface XboardTheme {
  name: string; description: string; version: string; images: string; configs: XboardThemeField[]
  can_delete: boolean; is_system: boolean; renderable: boolean; package_bytes: number | null; package_sha256: string | null; updated_at: number | null
}
export interface XboardThemeList { themes: XboardTheme[]; active: string }
export type XboardThemeConfig = Record<string, string | null>

export const THEME_PACKAGE_MAX_BYTES = 10 * 1024 * 1024
export const THEME_FILENAME = /^[A-Za-z0-9._-]{1,124}\.zip$/i
const THEME_NAME = /^[A-Za-z0-9_-]{1,64}$/

export interface XboardThemeApi {
  list(signal?: AbortSignal): Promise<XboardThemeList>
  config(name: string, signal?: AbortSignal): Promise<XboardThemeConfig>
  saveConfig(name: string, config: XboardThemeConfig, signal?: AbortSignal): Promise<XboardThemeConfig>
  remove(name: string, signal?: AbortSignal): Promise<true>
  upload(file: Blob, filename: string, signal?: AbortSignal): Promise<true>
}

const invalid = (code: string) => new XboardApiError('invalid_response', 200, code)
const bad = (code: string) => new XboardApiError('bad_request', 0, code)
const str = (v: unknown, max = 2000) => (typeof v === 'string' ? v.slice(0, max) : '')
const themeName = (name: string) => { if (!THEME_NAME.test(name)) throw bad('theme_name_invalid'); return name }

function parseField(v: unknown): XboardThemeField | null {
  if (!v || typeof v !== 'object') return null
  const r = v as Record<string, unknown>
  const type = r.field_type
  if (typeof r.field_name !== 'string' || (type !== 'input' && type !== 'textarea' && type !== 'select')) return null
  const field: XboardThemeField = { label: str(r.label, 100) || r.field_name, placeholder: str(r.placeholder, 200), field_name: r.field_name.slice(0, 64), field_type: type }
  if (type === 'select') {
    if (!r.select_options || typeof r.select_options !== 'object' || Array.isArray(r.select_options)) return null
    field.select_options = Object.fromEntries(Object.entries(r.select_options as Record<string, unknown>).slice(0, 50).map(([k, l]) => [k, str(l, 100) || k]))
  }
  if (typeof r.default_value === 'string') field.default_value = r.default_value
  return field
}

export function parseThemeList(value: unknown): XboardThemeList {
  if (!value || typeof value !== 'object') throw invalid('invalid_themes')
  const r = value as Record<string, unknown>
  if (!r.themes || typeof r.themes !== 'object' || Array.isArray(r.themes)) throw invalid('invalid_themes')
  const themes = Object.entries(r.themes as Record<string, unknown>).slice(0, 200).map(([name, raw]) => {
    const t = (raw && typeof raw === 'object' ? raw : {}) as Record<string, unknown>
    return {
      name, description: str(t.description, 1000), version: str(t.version, 32), images: str(t.images),
      configs: Array.isArray(t.configs) ? t.configs.slice(0, 50).map(parseField).filter((f): f is XboardThemeField => f !== null) : [],
      can_delete: t.can_delete === true, is_system: t.is_system === true, renderable: t.renderable === true,
      package_bytes: typeof t.package_bytes === 'number' ? t.package_bytes : null, package_sha256: typeof t.package_sha256 === 'string' ? t.package_sha256.slice(0, 64) : null,
      updated_at: typeof t.updated_at === 'number' ? t.updated_at : null,
    }
  })
  return { themes, active: str(r.active, 64) }
}

function parseConfig(value: unknown): XboardThemeConfig {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw invalid('invalid_theme_config')
  return Object.fromEntries(Object.entries(value as Record<string, unknown>).slice(0, 50).map(([k, v]) => [k, typeof v === 'string' ? v : null]))
}

export function createXboardThemeApi(base: Pick<XboardAdminApi, 'requestJson'>): XboardThemeApi {
  return {
    list: async (signal) => parseThemeList(await base.requestJson('theme/getThemes', { signal })),
    config: async (name, signal) => parseConfig(await base.requestJson('theme/getThemeConfig', { method: 'POST', body: { name: themeName(name) }, signal })),
    saveConfig: async (name, config, signal) => {
      if (Object.keys(config).length > 50 || Object.values(config).some((v) => v !== null && v.length > 4096)) throw bad('theme_config_invalid')
      return parseConfig(await base.requestJson('theme/saveThemeConfig', { method: 'POST', body: { name: themeName(name), config }, signal }))
    },
    remove: async (name, signal) => { await base.requestJson('theme/delete', { method: 'POST', body: { name: themeName(name) }, signal }); return true },
    upload: async (file, filename, signal) => {
      if (!THEME_FILENAME.test(filename)) throw bad('theme_filename_invalid')
      if (file.size <= 0 || file.size > THEME_PACKAGE_MAX_BYTES) throw bad('theme_package_too_large')
      const form = new FormData()
      form.append('file', file, filename)
      await base.requestJson('theme/upload', { method: 'POST', multipart: form, signal })
      return true
    },
  }
}
