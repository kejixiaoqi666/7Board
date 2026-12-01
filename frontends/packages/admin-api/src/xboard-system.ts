// XBoard 系统配置与邮件模板管理端 SDK（V2/Admin/ConfigController、MailTemplateController）。
// 配置值是有界的标量/字符串数组；未知类型丢弃。只有 7Board 运行时消费的字段可写（见 EDITABLE_CONFIG_FIELDS）。
import { XboardApiError, type XboardAdminApi } from './xboard.ts'

export type XboardConfigValue = string | number | boolean | null | string[]
export type XboardConfigGroups = Record<string, Record<string, XboardConfigValue>>

/** 服务端 setting_key 白名单的镜像；其余字段 save 时只能原样回传默认值。 */
export const EDITABLE_CONFIG_FIELDS: ReadonlySet<string> = new Set([
  'invite_force', 'invite_commission', 'invite_gen_limit', 'invite_never_expire', 'commission_first_time_enable', 'commission_auto_check_enable',
  'withdraw_close_enable', 'commission_withdraw_limit', 'commission_withdraw_method', 'commission_distribution_enable', 'commission_distribution_l1', 'commission_distribution_l2', 'commission_distribution_l3',
  'logo', 'app_name', 'app_description', 'app_url', 'tos_url', 'ticket_must_wait_reply', 'stop_register', 'email_verify', 'secure_path',
  'frontend_theme_color', 'frontend_background_url',
  'email_host', 'email_port', 'email_username', 'email_password', 'email_encryption', 'email_from_address', 'telegram_bot_token', 'telegram_webhook_url',
])

export interface XboardMailLog { email: string; subject: string; template_name: string; error: string | null }
export interface XboardMailTemplateRow { name: string; label: string; customized: boolean; subject: string | null; updated_at: number | null }
export interface XboardMailTemplate { name: string; label: string; required_vars: string[]; optional_vars: string[]; customized: boolean; subject: string; content: string }
export interface XboardTelegramWebhook { webhook_url: string; webhook_base_url: string }

export interface XboardSystemApi {
  fetchConfig(key?: string, signal?: AbortSignal): Promise<XboardConfigGroups>
  saveConfig(values: Record<string, XboardConfigValue>, signal?: AbortSignal): Promise<true>
  testSendMail(signal?: AbortSignal): Promise<XboardMailLog>
  setTelegramWebhook(signal?: AbortSignal): Promise<XboardTelegramWebhook>
  mailTemplates(signal?: AbortSignal): Promise<XboardMailTemplateRow[]>
  mailTemplate(name: string, signal?: AbortSignal): Promise<XboardMailTemplate>
  saveMailTemplate(input: { name: string; subject: string; content: string }, signal?: AbortSignal): Promise<true>
  resetMailTemplate(name: string, signal?: AbortSignal): Promise<true>
  testMailTemplate(name: string, email?: string, signal?: AbortSignal): Promise<true>
}

const invalid = (code: string) => new XboardApiError('invalid_response', 200, code)
const bad = (code: string) => new XboardApiError('bad_request', 0, code)
const obj = (v: unknown, code: string): Record<string, unknown> => {
  if (!v || typeof v !== 'object' || Array.isArray(v)) throw invalid(code)
  return v as Record<string, unknown>
}
const strs = (v: unknown) => (Array.isArray(v) ? v.filter((s): s is string => typeof s === 'string').slice(0, 100) : [])
const TEMPLATE_NAME = /^[A-Za-z]{1,32}$/

export function parseConfigGroups(value: unknown): XboardConfigGroups {
  const groups: XboardConfigGroups = {}
  for (const [group, raw] of Object.entries(obj(value, 'invalid_config')).slice(0, 32)) {
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) continue
    const fields: Record<string, XboardConfigValue> = {}
    for (const [key, v] of Object.entries(raw as Record<string, unknown>).slice(0, 200)) {
      if (v === null || typeof v === 'string' || typeof v === 'boolean' || (typeof v === 'number' && Number.isFinite(v))) fields[key] = v
      else if (Array.isArray(v)) fields[key] = strs(v)
    }
    groups[group] = fields
  }
  return groups
}

export function createXboardSystemApi(base: Pick<XboardAdminApi, 'requestJson'>): XboardSystemApi {
  const post = async (path: string, body: Record<string, unknown>, signal?: AbortSignal): Promise<true> => {
    await base.requestJson(path, { method: 'POST', body, signal })
    return true
  }
  const templateName = (name: string) => { if (!TEMPLATE_NAME.test(name)) throw bad('mail_template_invalid'); return name }
  return {
    fetchConfig: async (key, signal) => {
      if (key !== undefined && !/^[a-z_]{1,32}$/.test(key)) throw bad('config_key_invalid')
      return parseConfigGroups(await base.requestJson('config/fetch', { params: key ? { key } : undefined, signal }))
    },
    saveConfig: async (values, signal) => {
      const keys = Object.keys(values)
      if (keys.length === 0 || keys.length > 200 || keys.some((k) => !/^[a-z0-9_]{1,64}$/.test(k))) throw bad('config_values_invalid')
      return post('config/save', values, signal)
    },
    testSendMail: async (signal) => {
      // 上游返回 { data: MailLog }（没有 status 信封）；requestJson 解包后可能是 MailLog 或 { data }。
      const raw = obj(await base.requestJson('config/testSendMail', { method: 'POST', body: {}, signal }), 'invalid_mail_log')
      const log = raw.data && typeof raw.data === 'object' ? raw.data as Record<string, unknown> : raw
      if (typeof log.email !== 'string') throw invalid('invalid_mail_log')
      return { email: log.email, subject: typeof log.subject === 'string' ? log.subject : '', template_name: typeof log.template_name === 'string' ? log.template_name : '', error: typeof log.error === 'string' ? log.error : null }
    },
    setTelegramWebhook: async (signal) => {
      const r = obj(await base.requestJson('config/setTelegramWebhook', { method: 'POST', body: {}, signal }), 'invalid_webhook')
      if (typeof r.webhook_url !== 'string') throw invalid('invalid_webhook')
      return { webhook_url: r.webhook_url, webhook_base_url: typeof r.webhook_base_url === 'string' ? r.webhook_base_url : '' }
    },
    mailTemplates: async (signal) => {
      const value = await base.requestJson('mail/template/list', { signal })
      if (!Array.isArray(value)) throw invalid('invalid_mail_templates')
      return value.map((v) => {
        const r = obj(v, 'invalid_mail_templates')
        if (typeof r.name !== 'string' || typeof r.label !== 'string') throw invalid('invalid_mail_templates')
        return { name: r.name, label: r.label, customized: r.customized === true, subject: typeof r.subject === 'string' ? r.subject : null, updated_at: typeof r.updated_at === 'number' ? r.updated_at : null }
      })
    },
    mailTemplate: async (name, signal) => {
      const r = obj(await base.requestJson('mail/template/get', { params: { name: templateName(name) }, signal }), 'invalid_mail_template')
      if (typeof r.name !== 'string' || typeof r.subject !== 'string' || typeof r.content !== 'string') throw invalid('invalid_mail_template')
      return { name: r.name, label: typeof r.label === 'string' ? r.label : r.name, required_vars: strs(r.required_vars), optional_vars: strs(r.optional_vars), customized: r.customized === true, subject: r.subject, content: r.content }
    },
    saveMailTemplate: async (input, signal) => {
      if (!input.subject.trim() || input.subject.length > 255) throw bad('mail_subject_invalid')
      if (!input.content || input.content.length > 65536) throw bad('mail_content_invalid')
      return post('mail/template/save', { name: templateName(input.name), subject: input.subject, content: input.content }, signal)
    },
    resetMailTemplate: async (name, signal) => post('mail/template/reset', { name: templateName(name) }, signal),
    testMailTemplate: async (name, email, signal) => {
      const body: Record<string, unknown> = { name: templateName(name) }
      if (email) { if (!/^[^\s@<>]+@[^\s@<>]+$/.test(email) || email.length > 254) throw bad('mail_email_invalid'); body.email = email }
      return post('mail/template/test', body, signal)
    },
  }
}
