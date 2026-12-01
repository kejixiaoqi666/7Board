// XBoard 支付配置管理端 SDK（V2/Admin/PaymentController）。
// 响应有界解析；密钥只以 secret_ref 引用形式提交，服务器永不回显，页面只能看到 secret_configured。
import { XboardApiError, type XboardAdminApi } from './xboard.ts'

export interface XboardPayment {
  id: number
  name: string
  payment: string
  icon: string | null
  enable: boolean
  sort: number
  handling_fee_fixed: number
  handling_fee_percent: number
  config: Record<string, string | number | boolean>
  secret_configured: boolean
  created_at: number
  updated_at: number
}
export interface XboardPaymentFormField {
  key: string
  type: 'string' | 'text' | 'number' | 'password' | 'select'
  label: string
  description: string
  placeholder: string
  value: string
  options: Array<{ label: string; value: string }>
  configured: boolean
}
export interface XboardPaymentInput {
  id?: number
  name: string
  payment: string
  icon?: string | null
  handling_fee_fixed?: number
  handling_fee_percent?: string
  enable?: boolean
  config: Record<string, string | number>
}
export interface XboardPaymentApi {
  fetchPayments(signal?: AbortSignal): Promise<XboardPayment[]>
  paymentMethods(signal?: AbortSignal): Promise<string[]>
  paymentForm(payment: string, id?: number, signal?: AbortSignal): Promise<XboardPaymentFormField[]>
  savePayment(input: XboardPaymentInput, signal?: AbortSignal): Promise<true>
  togglePayment(id: number, signal?: AbortSignal): Promise<true>
  dropPayment(id: number, signal?: AbortSignal): Promise<true>
  sortPayments(ids: number[], signal?: AbortSignal): Promise<true>
}

const invalid = (code: string) => new XboardApiError('invalid_response', 200, code)
const bad = (code: string) => new XboardApiError('bad_request', 0, code)
const FIELD_TYPES = new Set(['string', 'text', 'number', 'password', 'select'])
const num = (v: unknown, fallback = 0) => (typeof v === 'number' && Number.isFinite(v) ? v : fallback)

export function parsePayment(value: unknown): XboardPayment {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw invalid('invalid_payment')
  const r = value as Record<string, unknown>
  if (typeof r.id !== 'number' || !Number.isSafeInteger(r.id) || typeof r.name !== 'string' || typeof r.payment !== 'string') throw invalid('invalid_payment')
  const config: Record<string, string | number | boolean> = {}
  let secret = false
  if (r.config && typeof r.config === 'object' && !Array.isArray(r.config)) {
    for (const [k, v] of Object.entries(r.config as Record<string, unknown>).slice(0, 32)) {
      if (k === 'secret_configured') { secret = v === true; continue }
      if (k === 'secret_ref') continue
      if (typeof v === 'string' || typeof v === 'number' || typeof v === 'boolean') config[k] = v
    }
  }
  return {
    id: r.id, name: r.name, payment: r.payment, icon: typeof r.icon === 'string' && r.icon ? r.icon : null,
    enable: r.enable === true, sort: num(r.sort), handling_fee_fixed: num(r.handling_fee_fixed), handling_fee_percent: num(r.handling_fee_percent),
    config, secret_configured: secret, created_at: num(r.created_at), updated_at: num(r.updated_at),
  }
}

export function parsePaymentForm(value: unknown): XboardPaymentFormField[] {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw invalid('invalid_payment_form')
  return Object.entries(value as Record<string, unknown>).slice(0, 32).map(([key, raw]) => {
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) throw invalid('invalid_payment_form')
    const f = raw as Record<string, unknown>
    const type = typeof f.type === 'string' && FIELD_TYPES.has(f.type) ? f.type as XboardPaymentFormField['type'] : 'string'
    const options = Array.isArray(f.options) ? f.options.flatMap((o) => {
      if (typeof o === 'string') return [{ label: o, value: o }]
      if (o && typeof o === 'object' && typeof (o as Record<string, unknown>).value === 'string') {
        const item = o as Record<string, unknown>
        return [{ label: typeof item.label === 'string' ? item.label : String(item.value), value: item.value as string }]
      }
      return []
    }).slice(0, 100) : []
    const str = (v: unknown) => (typeof v === 'string' ? v : typeof v === 'number' ? String(v) : '')
    return { key, type, label: str(f.label) || key, description: str(f.description), placeholder: str(f.placeholder), value: str(f.value), options, configured: f.configured === true }
  })
}

const id = (v: unknown, code = 'payment_id_invalid'): number => {
  if (typeof v !== 'number' || !Number.isSafeInteger(v) || v <= 0) throw bad(code)
  return v
}

export function createXboardPaymentApi(base: Pick<XboardAdminApi, 'requestJson'>): XboardPaymentApi {
  const post = async (path: string, body: Record<string, unknown>, signal?: AbortSignal): Promise<true> => {
    await base.requestJson(path, { method: 'POST', body, signal })
    return true
  }
  return {
    fetchPayments: async (signal) => {
      const value = await base.requestJson('payment/fetch', { signal })
      if (!Array.isArray(value)) throw invalid('invalid_payment_list')
      return value.map(parsePayment)
    },
    paymentMethods: async (signal) => {
      const value = await base.requestJson('payment/getPaymentMethods', { signal })
      if (!Array.isArray(value)) throw invalid('invalid_payment_methods')
      return value.filter((m): m is string => typeof m === 'string' && /^[A-Za-z0-9_]{1,40}$/.test(m))
    },
    paymentForm: async (payment, paymentId, signal) => {
      if (!/^[A-Za-z0-9_]{1,40}$/.test(payment)) throw bad('payment_driver_invalid')
      const params: Record<string, string | number> = { payment }
      if (paymentId !== undefined) params.id = id(paymentId)
      return parsePaymentForm(await base.requestJson('payment/getPaymentForm', { params, signal }))
    },
    savePayment: async (input, signal) => {
      const name = typeof input.name === 'string' ? input.name.trim() : ''
      if (!name || name.length > 100) throw bad('payment_name_invalid')
      if (!/^[A-Za-z0-9_]{1,40}$/.test(input.payment)) throw bad('payment_driver_invalid')
      const fixed = input.handling_fee_fixed ?? 0
      if (!Number.isSafeInteger(fixed) || fixed < 0) throw bad('payment_fee_invalid')
      const percent = (input.handling_fee_percent ?? '').trim()
      if (percent && (!/^\d{1,3}(\.\d{1,3})?$/.test(percent) || Number(percent) > 100)) throw bad('payment_fee_invalid')
      const config: Record<string, string | number> = {}
      for (const [k, v] of Object.entries(input.config)) {
        if (!/^[a-z_]{1,40}$/.test(k)) throw bad('payment_config_invalid')
        if (typeof v === 'string') { if (v.trim()) config[k] = v.trim() } else if (Number.isFinite(v)) config[k] = v
      }
      const body: Record<string, unknown> = { name, payment: input.payment, config, handling_fee_fixed: fixed }
      if (percent) body.handling_fee_percent = percent
      if (input.id !== undefined) body.id = id(input.id)
      if (input.icon !== undefined) body.icon = input.icon?.trim() || null
      if (input.enable !== undefined) body.enable = input.enable
      return post('payment/save', body, signal)
    },
    togglePayment: async (paymentId, signal) => post('payment/show', { id: id(paymentId) }, signal),
    dropPayment: async (paymentId, signal) => post('payment/drop', { id: id(paymentId) }, signal),
    sortPayments: async (ids, signal) => {
      if (!Array.isArray(ids) || ids.length === 0 || ids.length > 1000) throw bad('payment_sort_invalid')
      const clean = ids.map((v) => id(v, 'payment_sort_invalid'))
      if (new Set(clean).size !== clean.length) throw bad('payment_sort_invalid')
      return post('payment/sort', { ids: clean }, signal)
    },
  }
}
