// XBoard 插件管理 SDK（V2/Admin/PluginController）。7Board 仅 epay 有原生运行时（runtime=true）；
// 其他插件可安装、保存配置，但后端拒绝启用。外部插件上传与核心插件删除均被后端拒绝，SDK 不提供入口。
import { XboardApiError, type XboardAdminApi } from './xboard.ts'

export type XboardPluginType = 'payment' | 'feature'
export type XboardPluginAction = 'install' | 'uninstall' | 'enable' | 'disable' | 'upgrade'
export interface XboardPluginConfigField {
  type: string; label: string; placeholder: string; description: string
  value: unknown; default?: unknown; options: Array<{ label: string; value: string }>
}
export type XboardPluginConfig = Record<string, XboardPluginConfigField>
export interface XboardPlugin {
  code: string; name: string; type: string; version: string; description: string; author: string
  is_installed: boolean; is_enabled: boolean; runtime: boolean; is_protected: boolean; can_be_deleted: boolean; need_upgrade: boolean
  installed_version: string | null; payment_driver: string | null; config: XboardPluginConfig
}

export const PLUGIN_ACTIONS: readonly XboardPluginAction[] = ['install', 'uninstall', 'enable', 'disable', 'upgrade']
const PLUGIN_CODE = /^[a-z0-9_]{1,64}$/
const PLUGIN_TYPE = /^[a-z_]{1,32}$/

export interface XboardPluginApi {
  list(type?: string, signal?: AbortSignal): Promise<XboardPlugin[]>
  action(action: XboardPluginAction, code: string, signal?: AbortSignal): Promise<true>
  config(code: string, signal?: AbortSignal): Promise<XboardPluginConfig>
  saveConfig(code: string, config: Record<string, unknown>, signal?: AbortSignal): Promise<true>
}

const invalid = (code: string) => new XboardApiError('invalid_response', 200, code)
const bad = (code: string) => new XboardApiError('bad_request', 0, code)
const str = (v: unknown, max = 2000) => (typeof v === 'string' ? v.slice(0, max) : '')
const pluginCode = (code: unknown) => { if (typeof code !== 'string' || !PLUGIN_CODE.test(code)) throw bad('plugin_code_invalid'); return code }

function parseOptions(v: unknown): XboardPluginConfigField['options'] {
  if (Array.isArray(v)) return v.slice(0, 100).flatMap((o) => {
    if (typeof o === 'string') return [{ label: o.slice(0, 100), value: o.slice(0, 200) }]
    if (o && typeof o === 'object') { const r = o as Record<string, unknown>; const value = typeof r.value === 'string' || typeof r.value === 'number' ? String(r.value) : null; return value === null ? [] : [{ label: str(r.label, 100) || value, value }] }
    return []
  })
  if (v && typeof v === 'object') return Object.entries(v as Record<string, unknown>).slice(0, 100).map(([value, label]) => ({ value, label: str(label, 100) || value }))
  return []
}

export function parsePluginConfig(value: unknown): XboardPluginConfig {
  if (Array.isArray(value) && value.length === 0) return {}
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw invalid('invalid_plugin_config')
  const out: XboardPluginConfig = {}
  for (const [key, raw] of Object.entries(value as Record<string, unknown>).slice(0, 100)) {
    if (!/^[A-Za-z0-9_.-]{1,64}$/.test(key) || !raw || typeof raw !== 'object' || Array.isArray(raw)) continue
    const r = raw as Record<string, unknown>
    const field: XboardPluginConfigField = { type: str(r.type, 32) || 'string', label: str(r.label, 100) || key, placeholder: str(r.placeholder, 200), description: str(r.description, 1000), value: 'value' in r ? r.value : r.default, options: parseOptions(r.options) }
    if ('default' in r) field.default = r.default
    out[key] = field
  }
  return out
}

export function parsePluginList(value: unknown): XboardPlugin[] {
  if (!Array.isArray(value)) throw invalid('invalid_plugins')
  return value.slice(0, 500).map((raw) => {
    if (!raw || typeof raw !== 'object') throw invalid('invalid_plugins')
    const r = raw as Record<string, unknown>
    if (typeof r.code !== 'string' || !PLUGIN_CODE.test(r.code)) throw invalid('invalid_plugins')
    let config: XboardPluginConfig = {}
    try { config = r.config == null ? {} : parsePluginConfig(r.config) } catch { config = {} }
    return {
      code: r.code, name: str(r.name, 120) || r.code, type: str(r.type, 32), version: str(r.version, 32), description: str(r.description, 1000), author: str(r.author, 120),
      is_installed: r.is_installed === true, is_enabled: r.is_enabled === true, runtime: r.runtime === true,
      is_protected: r.is_protected === true, can_be_deleted: r.can_be_deleted === true, need_upgrade: r.need_upgrade === true,
      installed_version: typeof r.installed_version === 'string' ? r.installed_version.slice(0, 32) : null,
      payment_driver: typeof r.payment_driver === 'string' ? r.payment_driver.slice(0, 64) : null, config,
    }
  })
}

const isEndpointRejection = (e: unknown) => e instanceof XboardApiError && e.status === 0 && e.code === 'invalid_endpoint_path'

export function createXboardPluginApi(base: Pick<XboardAdminApi, 'requestJson'>): XboardPluginApi {
  return {
    list: async (type, signal) => {
      if (!type) return parsePluginList(await base.requestJson('plugin/getPlugins', { signal }))
      if (!PLUGIN_TYPE.test(type)) throw bad('plugin_type_invalid')
      try {
        return parsePluginList(await base.requestJson(`plugin/getPlugins?type=${type}`, { signal }))
      } catch (cause) {
        // 客户端端点路径校验不接受内联查询串时（发请求前即拒绝），改用 params 发同一 GET。
        if (!isEndpointRejection(cause)) throw cause
        return parsePluginList(await base.requestJson('plugin/getPlugins', { params: { type }, signal }))
      }
    },
    action: async (action, code, signal) => {
      if (!PLUGIN_ACTIONS.includes(action)) throw bad('plugin_action_invalid')
      await base.requestJson(`plugin/${action}`, { method: 'POST', body: { code: pluginCode(code) }, signal })
      return true
    },
    config: async (code, signal) => parsePluginConfig(await base.requestJson('plugin/config', { params: { code: pluginCode(code) }, signal })),
    saveConfig: async (code, config, signal) => {
      const valid = pluginCode(code)
      if (!config || typeof config !== 'object' || Array.isArray(config) || Object.keys(config).length > 100) throw bad('plugin_config_invalid')
      if (JSON.stringify(config).length > 65536) throw bad('plugin_config_too_large')
      await base.requestJson('plugin/config', { method: 'POST', body: { code: valid, config }, signal })
      return true
    },
  }
}
