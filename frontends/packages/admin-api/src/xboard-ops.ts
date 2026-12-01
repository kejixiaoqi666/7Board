// Typed adapters for XBoard admin operations (tickets, coupons, gift cards,
// traffic reset, groups, routes, machines). Each helper goes through
// `api.requestJson` (same auth, timeout and envelope handling) and validates
// the response with a bounded parser before it reaches a page.
import { XboardApiError, type XboardAdminApi } from './xboard.ts'

type Rec = Record<string, unknown>
const rec = (v: unknown): Rec => (v && typeof v === 'object' && !Array.isArray(v) ? v as Rec : {})
const num = (v: unknown, fallback = 0): number => (typeof v === 'number' && Number.isFinite(v) ? v : typeof v === 'string' && v.trim() !== '' && Number.isFinite(Number(v)) ? Number(v) : fallback)
const optNum = (v: unknown): number | null => (v === null || v === undefined || v === '' ? null : Number.isFinite(Number(v)) ? Number(v) : null)
const str = (v: unknown, fallback = ''): string => (typeof v === 'string' ? v : fallback)
const optStr = (v: unknown): string | null => (typeof v === 'string' ? v : null)
const bool = (v: unknown): boolean => v === true || v === 1 || v === '1' || v === 'true'
function list(value: unknown, code: string): unknown[] {
  if (!Array.isArray(value)) throw new XboardApiError('invalid_response', 200, code)
  if (value.length > 5000) throw new XboardApiError('invalid_response', 200, code)
  return value
}
function positiveId(value: unknown, code: string): number {
  const n = Number(value)
  if (!Number.isSafeInteger(n) || n <= 0) throw new XboardApiError('bad_request', 0, code)
  return n
}
export interface XboardPage<T> { data: T[]; total: number }
function page<T>(value: unknown, parse: (v: unknown) => T, code: string): XboardPage<T> {
  const r = rec(value)
  if (!Array.isArray(r.data) || typeof r.total !== 'number') throw new XboardApiError('invalid_response', 200, code)
  return { data: list(r.data, code).map(parse), total: r.total }
}

// ---------------------------------------------------------------- tickets
export type XboardTicketStatus = 0 | 1
export interface XboardTicketMessage { id: number; message: string; is_from_user: boolean; is_from_admin: boolean; is_me: boolean; created_at: number }
export interface XboardTicket {
  id: number; user_id: number | null; subject: string; level: number; status: XboardTicketStatus; reply_status: number
  created_at: number; updated_at: number; user: { id: number | null; email: string }; messages: XboardTicketMessage[]
}
export interface XboardTicketQuery { current?: number; pageSize?: number; status?: XboardTicketStatus | ''; reply_status?: 0 | 1 | ''; email?: string; subject?: string; level?: number | '' }
export function parseTicket(value: unknown): XboardTicket {
  const r = rec(value)
  if (typeof r.id !== 'number' || typeof r.subject !== 'string') throw new XboardApiError('invalid_response', 200, 'invalid_ticket')
  const user = rec(r.user)
  const messages = Array.isArray(r.messages) ? list(r.messages, 'invalid_ticket').map((m) => {
    const x = rec(m)
    return { id: num(x.id), message: str(x.message), is_from_user: bool(x.is_from_user), is_from_admin: bool(x.is_from_admin), is_me: bool(x.is_me), created_at: num(x.created_at) }
  }) : []
  return {
    id: r.id, user_id: optNum(r.user_id), subject: r.subject, level: num(r.level), status: num(r.status) === 1 ? 1 : 0, reply_status: num(r.reply_status),
    created_at: num(r.created_at), updated_at: num(r.updated_at), user: { id: optNum(user.id), email: str(user.email) }, messages,
  }
}
export async function fetchTickets(api: XboardAdminApi, query: XboardTicketQuery = {}, signal?: AbortSignal): Promise<XboardPage<XboardTicket>> {
  const body: Rec = { current: Math.max(1, Math.trunc(query.current ?? 1)), pageSize: Math.min(200, Math.max(1, Math.trunc(query.pageSize ?? 20))) }
  if (query.status !== undefined && query.status !== '') body.status = [query.status]
  if (query.reply_status !== undefined && query.reply_status !== '') body.reply_status = [query.reply_status]
  const filter: Rec[] = []
  const email = query.email?.trim(); if (email) filter.push({ id: 'email', value: email.slice(0, 160) })
  const subject = query.subject?.trim(); if (subject) filter.push({ id: 'subject', value: subject.slice(0, 160) })
  if (query.level !== undefined && query.level !== '') filter.push({ id: 'level', value: [query.level] })
  if (filter.length) body.filter = filter
  return page(await api.requestJson('ticket/fetch', { method: 'POST', body, signal }), parseTicket, 'invalid_ticket_page')
}
export async function ticketDetail(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<XboardTicket> {
  return parseTicket(await api.requestJson('ticket/fetch', { method: 'POST', body: { id: positiveId(id, 'ticket_id_invalid') }, signal }))
}
export async function replyTicket(api: XboardAdminApi, id: number, message: string, signal?: AbortSignal): Promise<true> {
  const text = message.trim()
  if (!text || text.length > 10_000) throw new XboardApiError('bad_request', 0, 'ticket_message_invalid')
  await api.requestJson('ticket/reply', { method: 'POST', body: { id: positiveId(id, 'ticket_id_invalid'), message: text }, signal })
  return true
}
export async function closeTicket(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<true> {
  await api.requestJson('ticket/close', { method: 'POST', body: { id: positiveId(id, 'ticket_id_invalid') }, signal })
  return true
}

// ---------------------------------------------------------------- coupons
export type XboardCouponType = 1 | 2
export const COUPON_PERIODS = ['month_price', 'quarter_price', 'half_year_price', 'year_price', 'two_year_price', 'three_year_price', 'onetime_price', 'reset_price'] as const
export interface XboardCoupon {
  id: number; name: string; code: string; type: XboardCouponType; value: number; show: boolean
  limit_use: number | null; limit_use_with_user: number | null; limit_plan_ids: number[] | null; limit_period: string[] | null
  started_at: number | null; ended_at: number | null
}
export interface XboardCouponInput {
  id?: number; name: string; code?: string; type: XboardCouponType; value: number; started_at: number; ended_at: number
  limit_use?: number | null; limit_use_with_user?: number | null; limit_plan_ids?: number[] | null; limit_period?: string[] | null; generate_count?: number | null
}
export function parseCoupon(value: unknown): XboardCoupon {
  const r = rec(value)
  if (typeof r.id !== 'number' || typeof r.code !== 'string') throw new XboardApiError('invalid_response', 200, 'invalid_coupon')
  return {
    id: r.id, name: str(r.name), code: r.code, type: num(r.type) === 2 ? 2 : 1, value: num(r.value), show: bool(r.show),
    limit_use: optNum(r.limit_use), limit_use_with_user: optNum(r.limit_use_with_user),
    limit_plan_ids: Array.isArray(r.limit_plan_ids) ? r.limit_plan_ids.map((x) => num(x)).filter((x) => x > 0) : null,
    limit_period: Array.isArray(r.limit_period) ? r.limit_period.filter((x): x is string => typeof x === 'string') : null,
    started_at: optNum(r.started_at), ended_at: optNum(r.ended_at),
  }
}
export async function fetchCoupons(api: XboardAdminApi, query: { current?: number; pageSize?: number; name?: string; code?: string } = {}, signal?: AbortSignal): Promise<XboardPage<XboardCoupon>> {
  const body: Rec = { current: Math.max(1, Math.trunc(query.current ?? 1)), pageSize: Math.min(500, Math.max(1, Math.trunc(query.pageSize ?? 20))) }
  const filter: Rec[] = []
  for (const key of ['name', 'code'] as const) { const v = query[key]?.trim(); if (v) filter.push({ id: key, value: v.slice(0, 64) }) }
  if (filter.length) body.filter = filter
  const r = rec(await api.requestJson('coupon/fetch', { method: 'POST', body, signal }))
  const pagination = rec(r.pagination)
  return page({ data: r.data, total: typeof pagination.total === 'number' ? pagination.total : r.total }, parseCoupon, 'invalid_coupon_page')
}
export function couponBody(input: XboardCouponInput): Rec {
  const name = input.name.trim()
  if (!name || name.length > 255) throw new XboardApiError('bad_request', 0, 'coupon_name_invalid')
  if (input.type !== 1 && input.type !== 2) throw new XboardApiError('bad_request', 0, 'coupon_type_invalid')
  if (!Number.isSafeInteger(input.value) || input.value < 0 || (input.type === 2 && input.value > 100)) throw new XboardApiError('bad_request', 0, 'coupon_value_invalid')
  if (!Number.isSafeInteger(input.started_at) || !Number.isSafeInteger(input.ended_at) || input.ended_at <= input.started_at) throw new XboardApiError('bad_request', 0, 'coupon_time_invalid')
  const body: Rec = { name, type: input.type, value: input.value, started_at: input.started_at, ended_at: input.ended_at }
  if (input.id !== undefined) body.id = positiveId(input.id, 'coupon_id_invalid')
  const code = input.code?.trim(); if (code) { if (code.length > 64) throw new XboardApiError('bad_request', 0, 'coupon_code_invalid'); body.code = code }
  for (const key of ['limit_use', 'limit_use_with_user'] as const) { const v = input[key]; if (v !== undefined && v !== null) { if (!Number.isSafeInteger(v) || v < 0) throw new XboardApiError('bad_request', 0, 'coupon_limit_invalid'); body[key] = v } }
  if (input.limit_plan_ids?.length) body.limit_plan_ids = input.limit_plan_ids.map((id) => positiveId(id, 'coupon_plan_invalid'))
  if (input.limit_period?.length) { if (input.limit_period.some((p) => !(COUPON_PERIODS as readonly string[]).includes(p))) throw new XboardApiError('bad_request', 0, 'coupon_period_invalid'); body.limit_period = input.limit_period }
  if (input.generate_count !== undefined && input.generate_count !== null) {
    if (input.id !== undefined || !Number.isSafeInteger(input.generate_count) || input.generate_count < 1 || input.generate_count > 500) throw new XboardApiError('bad_request', 0, 'coupon_count_invalid')
    body.generate_count = input.generate_count
    delete body.code
  }
  return body
}
/** Saves one coupon (create or edit with id). */
export async function saveCoupon(api: XboardAdminApi, input: XboardCouponInput, signal?: AbortSignal): Promise<true> {
  const body = couponBody({ ...input, generate_count: null })
  await api.requestJson('coupon/generate', { method: 'POST', body, signal })
  return true
}
/** Batch generation: upstream answers with a CSV of the generated codes. */
export async function generateCouponBatch(api: XboardAdminApi, input: XboardCouponInput, signal?: AbortSignal): Promise<string> {
  if (!input.generate_count) throw new XboardApiError('bad_request', 0, 'coupon_count_invalid')
  const csv = await api.requestCsv('coupon/generate', { method: 'POST', body: couponBody({ ...input, id: undefined }), signal })
  return typeof csv === 'string' ? csv : await csv.text()
}
export async function toggleCoupon(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<true> {
  await api.requestJson('coupon/show', { method: 'POST', body: { id: positiveId(id, 'coupon_id_invalid') }, signal }); return true
}
export async function setCouponShow(api: XboardAdminApi, id: number, show: boolean, signal?: AbortSignal): Promise<true> {
  await api.requestJson('coupon/update', { method: 'POST', body: { id: positiveId(id, 'coupon_id_invalid'), show: show ? 1 : 0 }, signal }); return true
}
export async function dropCoupon(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<true> {
  await api.requestJson('coupon/drop', { method: 'POST', body: { id: positiveId(id, 'coupon_id_invalid') }, signal }); return true
}

// ---------------------------------------------------------------- order assign
export interface XboardAssignOrderInput { email: string; plan_id: number; period: string; total_amount: number }
/** POST order/assign (upstream OrderController::assign); returns the new trade_no. */
export async function assignOrder(api: XboardAdminApi, input: XboardAssignOrderInput, signal?: AbortSignal): Promise<string> {
  const email = input.email.trim()
  if (!email || email.length > 254 || !email.includes('@')) throw new XboardApiError('bad_request', 0, 'assign_email_invalid')
  if (!(COUPON_PERIODS as readonly string[]).includes(input.period)) throw new XboardApiError('bad_request', 0, 'assign_period_invalid')
  if (!Number.isSafeInteger(input.total_amount) || input.total_amount < 0) throw new XboardApiError('bad_request', 0, 'assign_amount_invalid')
  const value = await api.requestJson<unknown>('order/assign', { method: 'POST', body: { email, plan_id: positiveId(input.plan_id, 'assign_plan_invalid'), period: input.period, total_amount: input.total_amount }, signal })
  if (typeof value !== 'string' || !value) throw new XboardApiError('invalid_response', 200, 'invalid_assign_response')
  return value
}

// ---------------------------------------------------------------- traffic reset
export interface XboardTrafficResetLog {
  id: number; user_id: number | null; user_email: string; reset_type: string; reset_type_name: string; reset_time: number
  old_total: number; old_upload: number; old_download: number; trigger_source: string; trigger_source_name: string; reason: string | null
}
export interface XboardTrafficResetStats { total_resets: number; auto_resets: number; manual_resets: number; cron_resets: number; purchase_resets: number }
export interface XboardTrafficResetHistory { user: { id: number | null; email: string; reset_count: number; last_reset_at: number | null; next_reset_at: number | null }; history: XboardTrafficResetLog[] }
export interface XboardTrafficResetQuery { page?: number; per_page?: number; user_email?: string; user_id?: number; reset_type?: string; trigger_source?: string; start_date?: string; end_date?: string }
function parseResetLog(value: unknown): XboardTrafficResetLog {
  const r = rec(value)
  if (typeof r.id !== 'number') throw new XboardApiError('invalid_response', 200, 'invalid_traffic_reset_log')
  const old = rec(r.old_traffic), meta = rec(r.metadata)
  return {
    id: r.id, user_id: optNum(r.user_id), user_email: str(r.user_email), reset_type: str(r.reset_type), reset_type_name: str(r.reset_type_name, str(r.reset_type)),
    reset_time: num(r.reset_time), old_total: num(old.total), old_upload: num(old.upload), old_download: num(old.download),
    trigger_source: str(r.trigger_source), trigger_source_name: str(r.trigger_source_name, str(r.trigger_source)), reason: optStr(meta.reason),
  }
}
const DATE = /^\d{4}-\d{2}-\d{2}$/
export async function fetchTrafficResetLogs(api: XboardAdminApi, query: XboardTrafficResetQuery = {}, signal?: AbortSignal): Promise<XboardPage<XboardTrafficResetLog>> {
  const params: Record<string, string | number | undefined> = { page: Math.max(1, Math.trunc(query.page ?? 1)), per_page: Math.min(200, Math.max(1, Math.trunc(query.per_page ?? 20))) }
  const email = query.user_email?.trim(); if (email) params.user_email = email.slice(0, 160)
  if (query.user_id !== undefined) params.user_id = positiveId(query.user_id, 'traffic_reset_user_invalid')
  if (query.reset_type) params.reset_type = query.reset_type
  if (query.trigger_source) params.trigger_source = query.trigger_source
  for (const key of ['start_date', 'end_date'] as const) { const v = query[key]; if (v) { if (!DATE.test(v)) throw new XboardApiError('bad_request', 0, 'traffic_reset_date_invalid'); params[key] = v } }
  const r = rec(await api.requestJson('traffic-reset/logs', { params, signal }))
  return page({ data: r.data, total: rec(r.pagination).total }, parseResetLog, 'invalid_traffic_reset_page')
}
export async function fetchTrafficResetStats(api: XboardAdminApi, days = 30, signal?: AbortSignal): Promise<XboardTrafficResetStats> {
  const r = rec(await api.requestJson('traffic-reset/stats', { params: { days: Math.min(365, Math.max(1, Math.trunc(days))) }, signal }))
  const d = rec(r.data ?? r)
  return { total_resets: num(d.total_resets), auto_resets: num(d.auto_resets), manual_resets: num(d.manual_resets), cron_resets: num(d.cron_resets), purchase_resets: num(d.purchase_resets) }
}
export async function fetchUserTrafficResetHistory(api: XboardAdminApi, userId: number, limit = 20, signal?: AbortSignal): Promise<XboardTrafficResetHistory> {
  const r = rec(await api.requestJson(`traffic-reset/user/${positiveId(userId, 'traffic_reset_user_invalid')}/history`, { params: { limit: Math.min(50, Math.max(1, Math.trunc(limit))) }, signal }))
  const d = rec(r.data ?? r), u = rec(d.user)
  if (!Array.isArray(d.history)) throw new XboardApiError('invalid_response', 200, 'invalid_traffic_reset_history')
  return { user: { id: optNum(u.id), email: str(u.email), reset_count: num(u.reset_count), last_reset_at: optNum(u.last_reset_at), next_reset_at: optNum(u.next_reset_at) }, history: list(d.history, 'invalid_traffic_reset_history').map(parseResetLog) }
}
export async function resetUserTraffic(api: XboardAdminApi, userId: number, reason?: string, signal?: AbortSignal): Promise<true> {
  const body: Rec = { user_id: positiveId(userId, 'traffic_reset_user_invalid') }
  const text = reason?.trim(); if (text) { if (text.length > 255) throw new XboardApiError('bad_request', 0, 'traffic_reset_reason_invalid'); body.reason = text }
  await api.requestJson('traffic-reset/reset-user', { method: 'POST', body, signal })
  return true
}

// ---------------------------------------------------------------- gift cards
export type XboardGiftType = 1 | 2 | 3
export interface XboardGiftTemplate {
  id: number; name: string; description: string | null; type: XboardGiftType; type_name: string; status: boolean; sort: number
  rewards: Rec; conditions: Rec; limits: Rec; special_config: Rec; theme_color: string; codes_count: number; used_count: number; created_at: number
}
export interface XboardGiftCode {
  id: number; template_id: number; template_name: string; code: string; batch_id: string | null; status: number; status_name: string
  user_email: string | null; used_at: number | null; expires_at: number | null; usage_count: number; max_usage: number; created_at: number
}
export interface XboardGiftUsage { id: number; code: string; template_name: string; user_email: string; rewards_given: Rec; multiplier_applied: number; created_at: number }
export interface XboardGiftStats { total: Record<string, number>; daily: Array<{ date: string; count: number }>; types: Array<{ template_name: string; type_name: string; count: number }> }
export interface XboardGiftTemplateInput { id?: number; name: string; description?: string | null; type: XboardGiftType; status: boolean; sort?: number; rewards: Rec; conditions?: Rec; limits?: Rec; special_config?: Rec; theme_color?: string }
export interface XboardGiftGenerateInput { template_id: number; count: number; prefix?: string; expires_hours?: number | null; max_usage?: number }

function parseGiftTemplate(value: unknown): XboardGiftTemplate {
  const r = rec(value)
  if (typeof r.id !== 'number' || typeof r.name !== 'string') throw new XboardApiError('invalid_response', 200, 'invalid_gift_template')
  const type = num(r.type)
  return { id: r.id, name: r.name, description: optStr(r.description), type: (type === 2 || type === 3 ? type : 1) as XboardGiftType, type_name: str(r.type_name), status: bool(r.status), sort: num(r.sort),
    rewards: rec(r.rewards), conditions: rec(r.conditions), limits: rec(r.limits), special_config: rec(r.special_config), theme_color: str(r.theme_color, '#1890ff'), codes_count: num(r.codes_count), used_count: num(r.used_count), created_at: num(r.created_at) }
}
function parseGiftCode(value: unknown): XboardGiftCode {
  const r = rec(value)
  if (typeof r.id !== 'number' || typeof r.code !== 'string') throw new XboardApiError('invalid_response', 200, 'invalid_gift_code')
  return { id: r.id, template_id: num(r.template_id), template_name: str(r.template_name), code: r.code, batch_id: optStr(r.batch_id), status: num(r.status), status_name: str(r.status_name),
    user_email: optStr(r.user_email), used_at: optNum(r.used_at), expires_at: optNum(r.expires_at), usage_count: num(r.usage_count), max_usage: num(r.max_usage, 1), created_at: num(r.created_at) }
}
function parseGiftUsage(value: unknown): XboardGiftUsage {
  const r = rec(value)
  if (typeof r.id !== 'number') throw new XboardApiError('invalid_response', 200, 'invalid_gift_usage')
  return { id: r.id, code: str(r.code), template_name: str(r.template_name), user_email: str(r.user_email), rewards_given: rec(r.rewards_given), multiplier_applied: num(r.multiplier_applied, 1), created_at: num(r.created_at) }
}
const giftPage = <T>(value: unknown, parse: (v: unknown) => T, code: string) => { const r = rec(value); return page({ data: r.data, total: rec(r.pagination).total }, parse, code) }
const pageBody = (q: { page?: number; per_page?: number }) => ({ page: Math.max(1, Math.trunc(q.page ?? 1)), per_page: Math.min(500, Math.max(1, Math.trunc(q.per_page ?? 20))) })

export async function fetchGiftTemplates(api: XboardAdminApi, q: { page?: number; per_page?: number; type?: XboardGiftType | ''; status?: 0 | 1 | '' } = {}, signal?: AbortSignal) {
  const body: Rec = pageBody(q)
  if (q.type) body.type = q.type
  if (q.status !== undefined && q.status !== '') body.status = q.status
  return giftPage(await api.requestJson('gift-card/templates', { method: 'POST', body, signal }), parseGiftTemplate, 'invalid_gift_template_page')
}
export async function fetchGiftCodes(api: XboardAdminApi, q: { page?: number; per_page?: number; template_id?: number; batch_id?: string; status?: number | '' } = {}, signal?: AbortSignal) {
  const body: Rec = pageBody(q)
  if (q.template_id) body.template_id = positiveId(q.template_id, 'gift_template_invalid')
  const batch = q.batch_id?.trim(); if (batch) body.batch_id = batch.slice(0, 64)
  if (q.status !== undefined && q.status !== '') body.status = q.status
  return giftPage(await api.requestJson('gift-card/codes', { method: 'POST', body, signal }), parseGiftCode, 'invalid_gift_code_page')
}
export async function fetchGiftUsages(api: XboardAdminApi, q: { page?: number; per_page?: number; template_id?: number; user_id?: number } = {}, signal?: AbortSignal) {
  const body: Rec = pageBody(q)
  if (q.template_id) body.template_id = positiveId(q.template_id, 'gift_template_invalid')
  if (q.user_id) body.user_id = positiveId(q.user_id, 'gift_user_invalid')
  return giftPage(await api.requestJson('gift-card/usages', { method: 'POST', body, signal }), parseGiftUsage, 'invalid_gift_usage_page')
}
export async function fetchGiftStatistics(api: XboardAdminApi, q: { start_date?: string; end_date?: string } = {}, signal?: AbortSignal): Promise<XboardGiftStats> {
  const body: Rec = {}
  for (const k of ['start_date', 'end_date'] as const) { const v = q[k]; if (v) { if (!/^\d{4}-\d{2}-\d{2}$/.test(v)) throw new XboardApiError('bad_request', 0, 'gift_date_invalid'); body[k] = v } }
  const r = rec(await api.requestJson('gift-card/statistics', { method: 'POST', body, signal }))
  const total: Record<string, number> = {}
  for (const [k, v] of Object.entries(rec(r.total_stats))) total[k] = num(v)
  return { total, daily: (Array.isArray(r.daily_usages) ? r.daily_usages : []).map((d) => ({ date: str(rec(d).date), count: num(rec(d).count) })), types: (Array.isArray(r.type_stats) ? r.type_stats : []).map((d) => ({ template_name: str(rec(d).template_name), type_name: str(rec(d).type_name), count: num(rec(d).count) })) }
}
export function giftTemplateBody(input: XboardGiftTemplateInput): Rec {
  const name = input.name.trim()
  if (!name || name.length > 255) throw new XboardApiError('bad_request', 0, 'gift_name_invalid')
  if (![1, 2, 3].includes(input.type)) throw new XboardApiError('bad_request', 0, 'gift_type_invalid')
  if (!input.rewards || typeof input.rewards !== 'object' || Array.isArray(input.rewards)) throw new XboardApiError('bad_request', 0, 'gift_rewards_invalid')
  if (input.type === 2 && !(Number(input.rewards.plan_id) > 0)) throw new XboardApiError('bad_request', 0, 'gift_plan_required')
  const body: Rec = { name, type: input.type, status: input.status, rewards: input.rewards, description: input.description?.trim() || null, conditions: input.conditions ?? {}, limits: input.limits ?? {}, special_config: input.special_config ?? {}, sort: Math.max(0, Math.trunc(input.sort ?? 0)) }
  if (input.theme_color) { if (!/^#[0-9a-fA-F]{6}$/.test(input.theme_color)) throw new XboardApiError('bad_request', 0, 'gift_color_invalid'); body.theme_color = input.theme_color }
  if (input.id !== undefined) body.id = positiveId(input.id, 'gift_template_invalid')
  return body
}
export async function saveGiftTemplate(api: XboardAdminApi, input: XboardGiftTemplateInput, signal?: AbortSignal): Promise<XboardGiftTemplate> {
  return parseGiftTemplate(await api.requestJson(input.id ? 'gift-card/update-template' : 'gift-card/create-template', { method: 'POST', body: giftTemplateBody(input), signal }))
}
export async function deleteGiftTemplate(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<true> {
  await api.requestJson('gift-card/delete-template', { method: 'POST', body: { id: positiveId(id, 'gift_template_invalid') }, signal }); return true
}
export function giftGenerateBody(input: XboardGiftGenerateInput): Rec {
  if (!Number.isSafeInteger(input.count) || input.count < 1 || input.count > 10000) throw new XboardApiError('bad_request', 0, 'gift_count_invalid')
  const body: Rec = { template_id: positiveId(input.template_id, 'gift_template_invalid'), count: input.count }
  const prefix = input.prefix?.trim(); if (prefix) { if (!/^[A-Z0-9]{1,10}$/.test(prefix)) throw new XboardApiError('bad_request', 0, 'gift_prefix_invalid'); body.prefix = prefix }
  if (input.expires_hours != null) { if (!Number.isSafeInteger(input.expires_hours) || input.expires_hours < 1) throw new XboardApiError('bad_request', 0, 'gift_expiry_invalid'); body.expires_hours = input.expires_hours }
  if (input.max_usage != null) { if (!Number.isSafeInteger(input.max_usage) || input.max_usage < 1 || input.max_usage > 1000) throw new XboardApiError('bad_request', 0, 'gift_max_usage_invalid'); body.max_usage = input.max_usage }
  return body
}
/** Generates codes and returns the CSV export of the new batch (download_csv=1). */
export async function generateGiftCodesCsv(api: XboardAdminApi, input: XboardGiftGenerateInput, signal?: AbortSignal): Promise<string> {
  const csv = await api.requestCsv('gift-card/generate', { method: 'POST', body: { ...giftGenerateBody(input), download_csv: true }, signal })
  return typeof csv === 'string' ? csv : await csv.text()
}
export async function generateGiftCodes(api: XboardAdminApi, input: XboardGiftGenerateInput, signal?: AbortSignal): Promise<{ batch_id: string; count: number }> {
  const r = rec(await api.requestJson('gift-card/generate', { method: 'POST', body: giftGenerateBody(input), signal }))
  if (typeof r.batch_id !== 'string') throw new XboardApiError('invalid_response', 200, 'invalid_gift_generate')
  return { batch_id: r.batch_id, count: num(r.count) }
}
export async function toggleGiftCode(api: XboardAdminApi, id: number, enable: boolean, signal?: AbortSignal): Promise<true> {
  await api.requestJson('gift-card/toggle-code', { method: 'POST', body: { id: positiveId(id, 'gift_code_invalid'), action: enable ? 'enable' : 'disable' }, signal }); return true
}
export async function updateGiftCode(api: XboardAdminApi, id: number, patch: { max_usage?: number; expires_at?: number | null }, signal?: AbortSignal): Promise<true> {
  const body: Rec = { id: positiveId(id, 'gift_code_invalid') }
  if (patch.max_usage !== undefined) { if (!Number.isSafeInteger(patch.max_usage) || patch.max_usage < 1 || patch.max_usage > 1000) throw new XboardApiError('bad_request', 0, 'gift_max_usage_invalid'); body.max_usage = patch.max_usage }
  if (patch.expires_at !== undefined) body.expires_at = patch.expires_at
  await api.requestJson('gift-card/update-code', { method: 'POST', body, signal }); return true
}
export async function deleteGiftCode(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<true> {
  await api.requestJson('gift-card/delete-code', { method: 'POST', body: { id: positiveId(id, 'gift_code_invalid') }, signal }); return true
}

// ---------------------------------------------------------------- server groups
export interface XboardServerGroup { id: number; name: string; users_count: number; server_count: number; created_at: number; updated_at: number }
function parseGroup(value: unknown): XboardServerGroup {
  const r = rec(value)
  if (typeof r.id !== 'number' || typeof r.name !== 'string') throw new XboardApiError('invalid_response', 200, 'invalid_server_group')
  return { id: r.id, name: r.name, users_count: num(r.users_count), server_count: num(r.server_count), created_at: num(r.created_at), updated_at: num(r.updated_at) }
}
export async function fetchServerGroups(api: XboardAdminApi, signal?: AbortSignal): Promise<XboardServerGroup[]> {
  return list(await api.requestJson('server/group/fetch', { signal }), 'invalid_server_group_list').map(parseGroup)
}
export async function saveServerGroup(api: XboardAdminApi, input: { id?: number; name: string }, signal?: AbortSignal): Promise<true> {
  const name = input.name.trim()
  if (!name || name.length > 100) throw new XboardApiError('bad_request', 0, 'server_group_name_invalid')
  const body: Rec = { name }
  if (input.id !== undefined) body.id = positiveId(input.id, 'server_group_invalid')
  await api.requestJson('server/group/save', { method: 'POST', body, signal }); return true
}
export async function dropServerGroup(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<true> {
  await api.requestJson('server/group/drop', { method: 'POST', body: { id: positiveId(id, 'server_group_invalid') }, signal }); return true
}

// ---------------------------------------------------------------- server routes
export type XboardRouteAction = 'block' | 'direct' | 'dns' | 'proxy'
export interface XboardServerRoute { id: number; remarks: string; match: string[]; action: XboardRouteAction; action_value: string | null; sort: number; updated_at: number }
const ROUTE_ACTIONS: readonly string[] = ['block', 'direct', 'dns', 'proxy']
function parseRoute(value: unknown): XboardServerRoute {
  const r = rec(value)
  if (typeof r.id !== 'number' || !ROUTE_ACTIONS.includes(str(r.action))) throw new XboardApiError('invalid_response', 200, 'invalid_server_route')
  return { id: r.id, remarks: str(r.remarks), match: Array.isArray(r.match) ? r.match.filter((m): m is string => typeof m === 'string') : [], action: r.action as XboardRouteAction, action_value: optStr(r.action_value), sort: num(r.sort), updated_at: num(r.updated_at) }
}
export async function fetchServerRoutes(api: XboardAdminApi, signal?: AbortSignal): Promise<XboardServerRoute[]> {
  const value = await api.requestJson<unknown>('server/route/fetch', { signal })
  // Upstream answers `{data:[...]}` without the status envelope.
  return list(Array.isArray(value) ? value : rec(value).data, 'invalid_server_route_list').map(parseRoute)
}
export function serverRouteBody(input: { id?: number; remarks: string; match: string[]; action: XboardRouteAction; action_value?: string | null }): Rec {
  const remarks = input.remarks.trim()
  if (!remarks || remarks.length > 100) throw new XboardApiError('bad_request', 0, 'server_route_remarks_invalid')
  const match = input.match.map((m) => m.trim()).filter(Boolean)
  if (match.length === 0 || match.length > 1000 || match.some((m) => m.length > 512)) throw new XboardApiError('bad_request', 0, 'server_route_match_invalid')
  if (!ROUTE_ACTIONS.includes(input.action)) throw new XboardApiError('bad_request', 0, 'server_route_action_invalid')
  const value = input.action_value?.trim() || null
  if ((input.action === 'dns' || input.action === 'proxy') && !value) throw new XboardApiError('bad_request', 0, 'server_route_value_required')
  const body: Rec = { remarks, match, action: input.action, action_value: value }
  if (input.id !== undefined) body.id = positiveId(input.id, 'server_route_invalid')
  return body
}
export async function saveServerRoute(api: XboardAdminApi, input: Parameters<typeof serverRouteBody>[0], signal?: AbortSignal): Promise<true> {
  await api.requestJson('server/route/save', { method: 'POST', body: serverRouteBody(input), signal }); return true
}
export async function dropServerRoute(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<true> {
  await api.requestJson('server/route/drop', { method: 'POST', body: { id: positiveId(id, 'server_route_invalid') }, signal }); return true
}
export async function sortServerRoutes(api: XboardAdminApi, ids: number[], signal?: AbortSignal): Promise<true> {
  const clean = ids.map((id) => positiveId(id, 'server_route_invalid'))
  if (new Set(clean).size !== clean.length || clean.length === 0) throw new XboardApiError('bad_request', 0, 'server_route_sort_invalid')
  await api.requestJson('server/route/sort', { method: 'POST', body: { ids: clean }, signal }); return true
}

// ---------------------------------------------------------------- machines
export interface XboardMachine { id: number; name: string; notes: string | null; is_active: boolean; last_seen_at: number | null; load_status: Rec; servers_count: number; has_token: boolean; token_pending: boolean; updated_at: number }
export interface XboardMachineNode { id: number; name: string; type: string; show: boolean; enabled: boolean; sort: number }
export interface XboardMachineLoad { cpu: number; mem_total: number; mem_used: number; disk_total: number; disk_used: number; net_in_speed: number; net_out_speed: number; recorded_at: number }
function parseMachine(value: unknown): XboardMachine {
  const r = rec(value)
  if (typeof r.id !== 'number' || typeof r.name !== 'string') throw new XboardApiError('invalid_response', 200, 'invalid_machine')
  return { id: r.id, name: r.name, notes: optStr(r.notes), is_active: bool(r.is_active), last_seen_at: optNum(r.last_seen_at), load_status: rec(r.load_status), servers_count: num(r.servers_count), has_token: bool(r.has_token), token_pending: bool(r.token_pending), updated_at: num(r.updated_at) }
}
export async function fetchMachines(api: XboardAdminApi, signal?: AbortSignal): Promise<XboardMachine[]> {
  return list(await api.requestJson('server/machine/fetch', { signal }), 'invalid_machine_list').map(parseMachine)
}
export interface XboardMachineSecret { id?: number; token: string; install_command?: string }
const TOKEN = /^[A-Za-z0-9]{32,64}$/
/** Create returns the plaintext token + install command exactly once; update returns null. */
export async function saveMachine(api: XboardAdminApi, input: { id?: number; name: string; notes?: string | null; is_active?: boolean }, signal?: AbortSignal): Promise<XboardMachineSecret | null> {
  const name = input.name.trim()
  if (!name || name.length > 100) throw new XboardApiError('bad_request', 0, 'machine_name_invalid')
  const body: Rec = { name, notes: input.notes?.trim() ? input.notes : null }
  if (input.is_active !== undefined) body.is_active = input.is_active
  if (input.id !== undefined) body.id = positiveId(input.id, 'machine_invalid')
  const r = await api.requestJson<unknown>('server/machine/save', { method: 'POST', body, signal })
  if (input.id !== undefined) return null
  const d = rec(r)
  if (typeof d.token !== 'string' || !TOKEN.test(d.token)) throw new XboardApiError('invalid_response', 200, 'invalid_machine_secret')
  return { id: num(d.id), token: d.token, install_command: str(d.install_command) }
}
export async function dropMachine(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<true> {
  await api.requestJson('server/machine/drop', { method: 'POST', body: { id: positiveId(id, 'machine_invalid') }, signal }); return true
}
export async function resetMachineToken(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<string> {
  const d = rec(await api.requestJson('server/machine/resetToken', { method: 'POST', body: { id: positiveId(id, 'machine_invalid') }, signal }))
  if (typeof d.token !== 'string' || !TOKEN.test(d.token)) throw new XboardApiError('invalid_response', 200, 'invalid_machine_secret')
  return d.token
}
/** Show-once: consumes the pending token on the server. */
export async function machineInstallCommand(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<string> {
  const d = rec(await api.requestJson('server/machine/installCommand', { params: { id: positiveId(id, 'machine_invalid') }, signal }))
  if (typeof d.command !== 'string') throw new XboardApiError('invalid_response', 200, 'invalid_machine_command')
  return d.command
}
export async function machineNodes(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<XboardMachineNode[]> {
  return list(await api.requestJson('server/machine/nodes', { params: { machine_id: positiveId(id, 'machine_invalid') }, signal }), 'invalid_machine_nodes').map((v) => { const r = rec(v); return { id: num(r.id), name: str(r.name), type: str(r.type), show: bool(r.show), enabled: bool(r.enabled), sort: num(r.sort) } })
}
export async function machineHistory(api: XboardAdminApi, id: number, rangeHours = 24, signal?: AbortSignal): Promise<XboardMachineLoad[]> {
  return list(await api.requestJson('server/machine/history', { params: { machine_id: positiveId(id, 'machine_invalid'), limit: 288, range_hours: Math.min(24, Math.max(1, Math.trunc(rangeHours))) }, signal }), 'invalid_machine_history').map((v) => { const r = rec(v); return { cpu: num(r.cpu), mem_total: num(r.mem_total), mem_used: num(r.mem_used), disk_total: num(r.disk_total), disk_used: num(r.disk_used), net_in_speed: num(r.net_in_speed), net_out_speed: num(r.net_out_speed), recorded_at: num(r.recorded_at) } })
}

// ---------------------------------------------------------------- node editor (server/manage)
export const NODE_TYPES = ['vless', 'vmess', 'trojan', 'shadowsocks', 'hysteria', 'tuic', 'anytls', 'socks', 'naive', 'http', 'mieru'] as const
export type XboardNodeType = typeof NODE_TYPES[number]
export interface XboardRateRange { start: string; end: string; rate: number }
export interface XboardServerNode {
  id: number; type: XboardNodeType; name: string; host: string; port: string; server_port: number; rate: number
  show: boolean; enabled: boolean; traffic_mode: 'legacy' | 'batch_v1' | 'mixed'; sort: number; machine_id: number | null; parent_id: number | null; parent: { id: number; name: string } | null
  group_ids: number[]; groups: Array<{ id: number; name: string }>; route_ids: number[]; tags: string[]; excludes: string[]; ips: string[]
  rate_time_enable: boolean; rate_time_ranges: XboardRateRange[]; custom_outbounds: unknown[]; custom_routes: unknown[]; cert_config: Rec | null
  protocol_settings: Rec; is_online: boolean; available_status: number; online: number; last_check_at: number | null; last_push_at: number | null; code: string | null; transfer_enable: number | null
}
const strList = (v: unknown) => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [])
const idList = (v: unknown) => (Array.isArray(v) ? v.map((x) => Number(x)).filter((x) => Number.isSafeInteger(x) && x > 0) : [])
export function parseServerNode(value: unknown): XboardServerNode {
  const r = rec(value)
  const type = str(r.type)
  if (typeof r.id !== 'number' || typeof r.name !== 'string' || !(NODE_TYPES as readonly string[]).includes(type)) throw new XboardApiError('invalid_response', 200, 'invalid_server_node')
  const parent = r.parent && typeof r.parent === 'object' ? rec(r.parent) : null
  return {
    id: r.id, type: type as XboardNodeType, name: r.name, host: str(r.host), port: r.port === undefined || r.port === null ? '' : String(r.port), server_port: num(r.server_port, 443), rate: num(r.rate, 1),
    show: bool(r.show), enabled: r.enabled === undefined ? true : bool(r.enabled), traffic_mode: r.traffic_mode === 'batch_v1' || r.traffic_mode === 'mixed' ? r.traffic_mode : 'legacy', sort: num(r.sort), machine_id: optNum(r.machine_id), parent_id: optNum(r.parent_id),
    parent: parent && typeof parent.id === 'number' ? { id: parent.id, name: str(parent.name) } : null,
    group_ids: idList(r.group_ids), groups: Array.isArray(r.groups) ? r.groups.map((g) => ({ id: num(rec(g).id), name: str(rec(g).name) })) : [], route_ids: idList(r.route_ids),
    tags: strList(r.tags), excludes: strList(r.excludes), ips: strList(r.ips), rate_time_enable: bool(r.rate_time_enable),
    rate_time_ranges: Array.isArray(r.rate_time_ranges) ? r.rate_time_ranges.map((x) => ({ start: str(rec(x).start), end: str(rec(x).end), rate: num(rec(x).rate, 1) })) : [],
    custom_outbounds: Array.isArray(r.custom_outbounds) ? r.custom_outbounds : [], custom_routes: Array.isArray(r.custom_routes) ? r.custom_routes : [], cert_config: r.cert_config && typeof r.cert_config === 'object' ? rec(r.cert_config) : null,
    protocol_settings: rec(r.protocol_settings), is_online: bool(r.is_online), available_status: num(r.available_status), online: num(r.online), last_check_at: optNum(r.last_check_at), last_push_at: optNum(r.last_push_at),
    code: optStr(r.code), transfer_enable: optNum(r.transfer_enable),
  }
}
export async function fetchServerNodes(api: XboardAdminApi, signal?: AbortSignal): Promise<XboardServerNode[]> {
  return list(await api.requestJson('server/manage/getNodes', { signal }), 'invalid_server_node_list').map(parseServerNode)
}
export interface XboardServerNodeInput {
  id?: number; type: XboardNodeType; name: string; host: string; port: string; server_port: number; rate: number; show: boolean; enabled: boolean
  machine_id: number | null; parent_id: number | null; group_ids: number[]; route_ids: number[]; tags: string[]; excludes: string[]; ips: string[]
  rate_time_enable: boolean; rate_time_ranges: XboardRateRange[]; custom_outbounds: unknown[]; custom_routes: unknown[]; cert_config: Rec | null; protocol_settings: Rec; code?: string | null
}
const HM = /^([01]\d|2[0-3]):[0-5]\d$/
export function serverNodeBody(input: XboardServerNodeInput): Rec {
  if (!(NODE_TYPES as readonly string[]).includes(input.type)) throw new XboardApiError('bad_request', 0, 'node_type_invalid')
  const name = input.name.trim(); if (!name || name.length > 160) throw new XboardApiError('bad_request', 0, 'node_name_invalid')
  const host = input.host.trim(); if (!host || host.length > 253) throw new XboardApiError('bad_request', 0, 'node_host_invalid')
  const port = String(input.port).trim()
  if (!/^\d{1,5}([-,]\d{1,5})*$/.test(port) || port.split(/[-,]/).some((p) => Number(p) < 1 || Number(p) > 65535)) throw new XboardApiError('bad_request', 0, 'node_port_invalid')
  if (!Number.isSafeInteger(input.server_port) || input.server_port < 1 || input.server_port > 65535) throw new XboardApiError('bad_request', 0, 'node_server_port_invalid')
  if (!Number.isFinite(input.rate) || input.rate < 0) throw new XboardApiError('bad_request', 0, 'node_rate_invalid')
  for (const r of input.rate_time_ranges) if (!HM.test(r.start) || !HM.test(r.end) || !(r.rate >= 0)) throw new XboardApiError('bad_request', 0, 'node_rate_range_invalid')
  const body: Rec = {
    type: input.type, name, host, port, server_port: input.server_port, rate: input.rate, show: input.show ? 1 : 0, enabled: input.enabled,
    machine_id: input.machine_id, parent_id: input.parent_id, group_ids: input.group_ids, route_ids: input.route_ids,
    tags: input.tags.map((t) => t.trim()).filter(Boolean), excludes: input.excludes.map((t) => t.trim()).filter(Boolean), ips: input.ips.map((t) => t.trim()).filter(Boolean),
    rate_time_enable: input.rate_time_enable, rate_time_ranges: input.rate_time_ranges, custom_outbounds: input.custom_outbounds, custom_routes: input.custom_routes,
    cert_config: input.cert_config, protocol_settings: input.protocol_settings,
  }
  if (input.code?.trim()) body.code = input.code.trim()
  if (input.id !== undefined) body.id = positiveId(input.id, 'node_id_invalid')
  return body
}
export async function saveServerNode(api: XboardAdminApi, input: XboardServerNodeInput, signal?: AbortSignal): Promise<true> {
  await api.requestJson('server/manage/save', { method: 'POST', body: serverNodeBody(input), signal }); return true
}
export async function updateServerNodeTrafficMode(api: XboardAdminApi, id: number, trafficMode: 'legacy' | 'batch_v1', signal?: AbortSignal): Promise<Rec> {
  const nodeId = positiveId(id, 'node_id_invalid')
  if (trafficMode !== 'legacy' && trafficMode !== 'batch_v1') throw new XboardApiError('bad_request', 0, 'traffic_mode_invalid')
  return rec(await api.requestJson('server/manage/trafficMode', { method: 'POST', body: { id: nodeId, traffic_mode: trafficMode }, signal }))
}
export async function updateServerNode(api: XboardAdminApi, id: number, patch: { show?: boolean; enabled?: boolean; machine_id?: number | null }, signal?: AbortSignal): Promise<true> {
  const body: Rec = { id: positiveId(id, 'node_id_invalid') }
  if (patch.show !== undefined) body.show = patch.show ? 1 : 0
  if (patch.enabled !== undefined) body.enabled = patch.enabled
  if (patch.machine_id !== undefined) body.machine_id = patch.machine_id
  await api.requestJson('server/manage/update', { method: 'POST', body, signal }); return true
}
export async function dropServerNode(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<true> {
  await api.requestJson('server/manage/drop', { method: 'POST', body: { id: positiveId(id, 'node_id_invalid') }, signal }); return true
}
export async function copyServerNode(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<true> {
  await api.requestJson('server/manage/copy', { method: 'POST', body: { id: positiveId(id, 'node_id_invalid') }, signal }); return true
}
export async function sortServerNodes(api: XboardAdminApi, ids: number[], signal?: AbortSignal): Promise<true> {
  const clean = ids.map((id) => positiveId(id, 'node_id_invalid'))
  if (new Set(clean).size !== clean.length) throw new XboardApiError('bad_request', 0, 'node_sort_invalid')
  // Upstream body is a bare JSON array of {id, order}.
  await api.requestJson('server/manage/sort', { method: 'POST', body: clean.map((id, order) => ({ id, order })) as unknown as Rec, signal }); return true
}
export async function batchServerNodes(api: XboardAdminApi, action: 'delete' | 'show' | 'hide' | 'enable' | 'disable' | 'resetTraffic', ids: number[], signal?: AbortSignal): Promise<true> {
  const clean = [...new Set(ids.map((id) => positiveId(id, 'node_id_invalid')))]
  if (clean.length === 0 || clean.length > 500) throw new XboardApiError('bad_request', 0, 'node_batch_invalid')
  const path = action === 'delete' ? 'server/manage/batchDelete' : action === 'resetTraffic' ? 'server/manage/batchResetTraffic' : 'server/manage/batchUpdate'
  const body: Rec = { ids: clean }
  if (action === 'show' || action === 'hide') body.show = action === 'show' ? 1 : 0
  if (action === 'enable' || action === 'disable') body.enabled = action === 'enable'
  await api.requestJson(path, { method: 'POST', body, signal }); return true
}
export async function resetServerNodeTraffic(api: XboardAdminApi, id: number, signal?: AbortSignal): Promise<true> {
  await api.requestJson('server/manage/resetTraffic', { method: 'POST', body: { id: positiveId(id, 'node_id_invalid') }, signal }); return true
}
export async function generateEchKey(api: XboardAdminApi, publicName: string, signal?: AbortSignal): Promise<{ key: string; config: string }> {
  const name = publicName.trim(); if (!name || name.length > 253) throw new XboardApiError('bad_request', 0, 'ech_public_name_invalid')
  const d = rec(await api.requestJson('server/manage/generateEchKey', { params: { public_name: name }, signal }))
  if (typeof d.key !== 'string' || typeof d.config !== 'string') throw new XboardApiError('invalid_response', 200, 'invalid_ech_key')
  return { key: d.key, config: d.config }
}

export const __internal = { rec, num, optNum, str, optStr, bool, list, positiveId, page }
