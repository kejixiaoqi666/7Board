export type XboardFetchLike = (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>

export type XboardErrorKind = 'unauthorized' | 'forbidden' | 'unavailable' | 'bad_request' | 'server_error' | 'network' | 'invalid_response'

export class XboardApiError extends Error {
  readonly kind: XboardErrorKind
  readonly status: number
  readonly code: string
  constructor(kind: XboardErrorKind, status: number, code: string) {
    super(`XBoard admin request failed (${code})`)
    this.name = 'XboardApiError'
    this.kind = kind
    this.status = status
    this.code = code
  }
}

export interface XboardApiOptions {
  baseUrl?: string
  adminPath?: string
  getToken?: () => string | null | undefined
  fetchImpl?: XboardFetchLike
  timeoutMs?: number
}

export interface XboardEnvelope<T = unknown> {
  status: 'success' | 'fail'
  message: string
  data: T | null
  error: unknown
}

export type XboardUserId = number | string
export interface XboardUserRow {
  id: number | null
  native_id?: string
  email: string
  status?: number
  banned?: boolean
  is_admin?: boolean
  is_staff?: boolean
  balance?: number | null
  commission_balance?: number | null
  transfer_enable?: number | null
  total_used?: number | null
  u?: number | null
  d?: number | null
  expired_at?: number | null
  plan_id?: number | null
  plan?: { id?: number | null; name?: string | null } | null
  invite_user?: { id?: number | null; email?: string | null } | null
  device_limit?: number | null
  speed_limit?: number | null
  discount?: number | null
  remarks?: string | null
  created_at?: number | null
  updated_at?: number | null
}
/** 单用户详情：复用列表投影，invite_user 只暴露 id/email。 */
export type XboardUserDetail = XboardUserRow

/** 批量生成用户：真正写入的用户数据只来自服务端响应，绝不在前端拼密码。 */
export interface XboardGenerateInput {
  email_suffix: string
  email_prefix?: string
  generate_count?: number
  plan_id?: number
  expired_at?: number
  password?: string
}

export interface XboardGeneratedUser {
  email: string
  password: string
  expired_at: string
  uuid: string
  created_at: string
  subscribe_url: string
}

/** 群发邮件范围：selected 需 user_ids，filtered 需 filter，all 忽略筛选。 */
export interface XboardMailInput {
  scope: 'selected' | 'filtered' | 'all'
  subject: string
  content: string
  user_ids?: XboardUserId[]
  filter?: Array<{ id: string; value: unknown; logic?: 'and' | 'or' }>
  sort?: string
  sort_type?: 'ASC' | 'DESC'
}

export interface XboardUserPage {
  data: XboardUserRow[]
  total: number
  current: number
  pageSize: number
}

export interface XboardUserHistoryEntry {
  id: number | null
  action: string | null
  actor_admin_id: number | null
  outcome: string | null
  details: Record<string, unknown> | null
  created_at: number | null
}

export interface XboardUserHistoryPage {
  data: XboardUserHistoryEntry[]
  total: number
  current: number
  pageSize: number
}

export interface XboardUserHistoryParams {
  current?: number
  pageSize?: number
}

export type XboardInviteUserTarget =
  | { invite_user_email: string; invite_user_id?: never; clear?: never }
  | { invite_user_id: XboardUserId; invite_user_email?: never; clear?: never }
  | { clear: true; invite_user_email?: never; invite_user_id?: never }
  | null

export interface XboardUserActionResult {
  updated?: number
  scope?: string
  id?: XboardUserId
  native_id?: string
  uuid?: string
}
/**
 * 用户创建/更新补丁。缺席字段保持原值；显式 `null` 清空可空列。
 * 与 XBoard AdminUserPatch 白名单一致：仅这些字段会被接受。
 */
export interface XboardUserPatch {
  email?: string
  password?: string
  plan_id?: number | string | null
  remarks?: string | null
  banned?: boolean
  discount?: number | null
  device_limit?: number | null
  speed_limit?: number | null
  expired_at?: number | null
  transfer_enable?: number | null
}

export type XboardNodeId = number | string

/** XBoard server/manage/fetch 的节点行。敏感配置由服务端脱敏后返回。 */
export interface XboardNode {
  id: XboardNodeId
  compat_node_id?: XboardNodeId
  uuid?: string
  name: string
  type: string
  node_kind?: string
  enabled?: boolean
  show?: boolean
  sort?: number
  machine_id?: XboardNodeId | null
  parent_id?: XboardNodeId | null
  protocol_policy?: Record<string, unknown>
  route_policy?: Record<string, unknown>
  created_at?: string
  updated_at?: string
  updated_unix?: number
  [key: string]: unknown
}

/** server/manage/save|update 接受的字段白名单；id 由 updateNode 单独写入 body。 */
export interface XboardNodePatch {
  name?: string
  type?: string
  enabled?: boolean
  show?: number
  machine_id?: XboardNodeId | null
  protocol_policy?: Record<string, unknown>
  route_policy?: Record<string, unknown>
}

/** XBoard admin plan row. Price fields are integer minor units; admin-only counters are optional. */
export interface XboardPlan {
  id: number
  name: string
  tags: string[]
  content: string
  capacity_limit: number | null
  transfer_enable: number
  speed_limit: number | null
  device_limit: number | null
  show: boolean
  sell: boolean
  renew: boolean
  reset_traffic_method: number | null
  sort: number
  created_at: number
  updated_at: number
  month_price: number | null
  quarter_price: number | null
  half_year_price: number | null
  year_price: number | null
  two_year_price: number | null
  three_year_price: number | null
  onetime_price: number | null
  reset_price: number | null
  users_count?: number
  active_users_count?: number
  pending_orders_count?: number
}

/** Fields accepted by plan/save and plan/update. `id` is only used by plan/save for edits. */
export interface XboardPlanPatch {
  id?: number | string
  name?: string
  content?: string
  transfer_enable?: number
  speed_limit?: number | null
  device_limit?: number | null
  capacity_limit?: number | null
  reset_traffic_method?: number | null
  tags?: string[]
  show?: boolean
  sell?: boolean
  renew?: boolean
  force_update?: boolean
  month_price?: number | null
  quarter_price?: number | null
  half_year_price?: number | null
  year_price?: number | null
  two_year_price?: number | null
  three_year_price?: number | null
  onetime_price?: number | null
  reset_price?: number | null
}


/** 订单状态（XBoard 编码）：0 待支付 · 2 已取消/失败 · 3 已完成 · 4 已退款。 */
export type XboardOrderStatus = 0 | 2 | 3 | 4
export interface XboardOrder {
  id: number
  trade_no: string
  user_id: number
  user: { id: number; email: string }
  plan_id: number | null
  plan: { id: number; name: string } | null
  period: string
  type: number
  status: XboardOrderStatus
  total_amount: number
  discount_amount: number
  balance_amount: number
  surplus_amount: number
  refund_amount: number
  callback_no: string | null
  commission_status: number
  commission_balance: number
  invite_user_id: number | null
  paid_at: number | null
  created_at: number
  updated_at: number
}
export interface XboardOrderPage { data: XboardOrder[]; total: number; current: number; pageSize: number }
export interface XboardOrderQuery {
  current?: number
  pageSize?: number
  trade_no?: string
  email?: string
  status?: XboardOrderStatus | ''
  period?: string
  type?: number | ''
  is_commission?: boolean
}

export interface XboardAdminApi { 
  requestJson<T = unknown>(path: string, options?: { method?: 'GET' | 'POST'; params?: Record<string, string | number | undefined>; body?: Record<string, unknown>; form?: boolean; multipart?: FormData; signal?: AbortSignal }): Promise<T>
  /** text/csv（或兼容二进制）下载；失败只暴露稳定 error code，绝不回显正文。 */
  requestCsv(path: string, options?: { method?: 'GET' | 'POST'; params?: Record<string, string | number | undefined>; body?: Record<string, unknown>; signal?: AbortSignal }): Promise<Blob | string>
  getStats(signal?: AbortSignal): Promise<unknown>
  getOverride(signal?: AbortSignal): Promise<unknown>
  getOrder(params?: Record<string, string | number | undefined>, signal?: AbortSignal): Promise<unknown>
  getRanking(params?: Record<string, string | number | undefined>, signal?: AbortSignal): Promise<unknown>
  getTrafficRank(params?: Record<string, string | number | undefined>, signal?: AbortSignal): Promise<unknown>
  fetchUsers(params?: Record<string, string | number | undefined>, signal?: AbortSignal): Promise<XboardUserPage>
  /** 单用户详情（脱敏投影，invite_user 仅 id/email；不存在返回 404）。 */
  getUserInfoById(id: XboardUserId, signal?: AbortSignal): Promise<XboardUserDetail>
  /** 批量生成用户：后缀必填，数量 1..500；服务端单前缀分支返回 []，不做本地伪造。 */
  generateUsers(input: XboardGenerateInput, signal?: AbortSignal): Promise<XboardGeneratedUser[]>
  /** 群发邮件：仅入队 mail_outbox，不代表已投递；selected 需 user_ids，filtered 需 filter。 */
  sendMailToUsers(input: XboardMailInput, signal?: AbortSignal): Promise<boolean>
  /** 删除用户：存在订单/财务等受保护关联时服务端 422，前端必须原样报错。 */
  destroyUser(id: XboardUserId, signal?: AbortSignal): Promise<boolean>
  /** 只更新订单佣金状态（0/1/3），不改金额、销售状态与权益。 */
  updateOrderCommission(tradeNo: string, commissionStatus: 0 | 1 | 3, signal?: AbortSignal): Promise<boolean>
  setInviteUser(id: XboardUserId, target: XboardInviteUserTarget, signal?: AbortSignal): Promise<XboardUserActionResult>
  fetchUserHistory(id: XboardUserId, params?: XboardUserHistoryParams, signal?: AbortSignal): Promise<XboardUserHistoryPage>
  saveUser(patch: XboardUserPatch, signal?: AbortSignal): Promise<XboardUserActionResult>
  updateUser(id: XboardUserId, patch: XboardUserPatch, signal?: AbortSignal): Promise<XboardUserActionResult>
  banUser(id: XboardUserId, banned: boolean, signal?: AbortSignal): Promise<XboardUserActionResult>
  resetTraffic(id: XboardUserId, signal?: AbortSignal): Promise<XboardUserActionResult>
  resetSecret(id: XboardUserId, signal?: AbortSignal): Promise<XboardUserActionResult>
  /** 按 selected 范围批量更新：body 固定 {scope:'selected',user_ids:[...],...patch}，id 永不进入 patch。 */
  batchUpdateUsers(ids: XboardUserId[], patch: XboardUserPatch, signal?: AbortSignal): Promise<XboardUserActionResult>
  /** 按 selected 范围批量删除：body 仅 {scope:'selected',user_ids:[...]}，不接受任何补丁字段。 */
  batchDeleteUsers(ids: XboardUserId[], signal?: AbortSignal): Promise<XboardUserActionResult>
  /**
   * 按 selected 范围导出用户 CSV：POST user/dumpCSV，body 仅 {scope:'selected',user_ids:[...]}。
   * 成功时 `text/csv` 返回文本，二进制兼容类型返回 Blob；不经过 JSON envelope 解析，
   * 错误对象只携带稳定 code，绝不包含 CSV 正文。
   */
  dumpUsersCsv(ids: XboardUserId[], signal?: AbortSignal): Promise<Blob | string>
  fetchNodes(signal?: AbortSignal): Promise<XboardNode[]>
  saveNode(patch: XboardNodePatch, signal?: AbortSignal): Promise<XboardUserActionResult>
  updateNode(id: XboardNodeId, patch: XboardNodePatch, signal?: AbortSignal): Promise<XboardUserActionResult>
  dropNode(id: XboardNodeId, signal?: AbortSignal): Promise<XboardUserActionResult>
  fetchPlans(signal?: AbortSignal): Promise<XboardPlan[]>
  savePlan(patch: XboardPlanPatch, signal?: AbortSignal): Promise<XboardUserActionResult>
  updatePlan(id: number | string, patch: XboardPlanPatch, signal?: AbortSignal): Promise<XboardUserActionResult>
  copyPlan(id: number | string, signal?: AbortSignal): Promise<boolean>
  dropPlan(id: number | string, signal?: AbortSignal): Promise<boolean>
  sortPlans(ids: number[], signal?: AbortSignal): Promise<boolean>
  fetchOrders(query?: XboardOrderQuery, signal?: AbortSignal): Promise<XboardOrderPage>
  orderDetail(tradeNo: string, signal?: AbortSignal): Promise<XboardOrder>
  markOrderPaid(tradeNo: string, signal?: AbortSignal): Promise<true>
  cancelOrder(tradeNo: string, signal?: AbortSignal): Promise<true>
}

function kindFor(status: number): XboardErrorKind {
  if (status === 401) return 'unauthorized'
  if (status === 403) return 'forbidden'
  if (status === 503) return 'unavailable'
  if (status >= 400 && status < 500) return 'bad_request'
  if (status >= 500) return 'server_error'
  return 'invalid_response'
}

function safeCode(value: unknown, fallback: string): string {
  return typeof value === 'string' && /^[a-z0-9_.:-]{1,96}$/i.test(value) ? value : fallback
}

function cleanBaseUrl(value: string): string {
  const base = value.replace(/\/+$/, '')
  if (!/^\/(?!\/)|^https?:\/\//i.test(base)) throw new XboardApiError('bad_request', 0, 'invalid_base_url')
  return base
}

function cleanPath(value: string): string {
  const path = value.replace(/^\/+|\/+$/g, '')
  if (!/^[a-zA-Z0-9_-]{1,128}$/.test(path)) throw new XboardApiError('bad_request', 0, 'invalid_admin_path')
  return path
}

function cleanEndpointPath(value: string): string {
  const path = value.replace(/^\/+|\/+$/g, '')
  if (!path || !path.split('/').every((segment) => /^[a-zA-Z0-9_-]{1,128}$/.test(segment))) {
    throw new XboardApiError('bad_request', 0, 'invalid_endpoint_path')
  }
  return path
}

function encodeParams(params: Record<string, string | number | undefined> | undefined): string {
  if (!params) return ''
  const query = new URLSearchParams()
  for (const [key, value] of Object.entries(params)) if (value !== undefined) query.set(key, String(value))
  const text = query.toString()
  return text ? `?${text}` : ''
}

function envelopeData<T>(body: unknown): T {
  if (!body || typeof body !== 'object') throw new XboardApiError('invalid_response', 200, 'invalid_response')
  const record = body as Record<string, unknown>
  if (record.status === 'fail') throw new XboardApiError('bad_request', 200, 'xboard_request_failed')
  if (record.status === 'success') return record.data as T
  return body as T
}

/** 与后端 AdminUserPatch 一致的选择器保留键：这些键永远只由适配器写入，绝不来自 patch。 */
const SELECTOR_FIELDS: readonly string[] = ['id', 'user_ids', 'scope', 'filter', 'sort']

/** 从补丁中剔除选择器键，避免调用方把 id/scope/user_ids 混入批量补丁而扩大作用范围。 */
function sanitizeUserPatch(patch: XboardUserPatch | null | undefined): Record<string, unknown> {
  const fields: Record<string, unknown> = {}
  if (!patch || typeof patch !== 'object') return fields
  for (const [key, value] of Object.entries(patch)) {
    if (SELECTOR_FIELDS.includes(key) || value === undefined) continue
    fields[key] = value
  }
  return fields
}

const NODE_PATCH_FIELDS = new Set(['name', 'type', 'enabled', 'show', 'machine_id', 'protocol_policy', 'route_policy'])
const PLAN_PATCH_FIELDS = new Set([
  'id', 'name', 'content', 'transfer_enable', 'speed_limit', 'device_limit', 'capacity_limit',
  'reset_traffic_method', 'tags', 'show', 'sell', 'renew',
  'month_price', 'quarter_price', 'half_year_price', 'year_price', 'two_year_price', 'three_year_price', 'onetime_price', 'reset_price',
])
const PLAN_PRICE_FIELDS = new Set(['month_price', 'quarter_price', 'half_year_price', 'year_price', 'two_year_price', 'three_year_price', 'onetime_price', 'reset_price'])
const NODE_UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i
const PLAN_ID_MAX = Number.MAX_SAFE_INTEGER
const PLAN_PRICE_MAX = 1_000_000_000_000

function normalizeNodeId(value: unknown, code = 'node_id_invalid'): XboardNodeId {
  if (typeof value === 'number') {
    if (!Number.isSafeInteger(value) || value <= 0) throw new XboardApiError('bad_request', 0, code)
    return value
  }
  if (typeof value === 'string') {
    const text = value.trim()
    if (!NODE_UUID.test(text)) throw new XboardApiError('bad_request', 0, code)
    return text
  }
  throw new XboardApiError('bad_request', 0, code)
}

function normalizePlanId(value: unknown, code = 'plan_id_invalid'): number {
  if (typeof value === 'number') {
    if (!Number.isSafeInteger(value) || value < 1 || value > PLAN_ID_MAX) throw new XboardApiError('bad_request', 0, code)
    return value
  }
  if (typeof value === 'string') {
    const text = value.trim()
    if (!/^[1-9]\d*$/.test(text)) throw new XboardApiError('bad_request', 0, code)
    const id = Number(text)
    if (!Number.isSafeInteger(id) || id < 1 || id > PLAN_ID_MAX) throw new XboardApiError('bad_request', 0, code)
    return id
  }
  throw new XboardApiError('bad_request', 0, code)
}

function normalizePlanName(value: unknown, code = 'plan_name_invalid'): string {
  if (typeof value !== 'string') throw new XboardApiError('bad_request', 0, code)
  const text = value.trim()
  if (!text || text.length > 255 || /[\u0000-\u001f\u007f]/.test(text)) throw new XboardApiError('bad_request', 0, code)
  return text
}

function normalizePlanNonNegative(value: unknown, code: string, integer = true): number {
  if (typeof value !== 'number' || !Number.isFinite(value) || value < 0 || (integer && !Number.isSafeInteger(value))) {
    throw new XboardApiError('bad_request', 0, code)
  }
  return value
}

function normalizePlanMinor(value: unknown, code = 'plan_price_invalid'): number | null {
  if (value === null) return null
  const minor = normalizePlanNonNegative(value, code, true)
  if (minor > PLAN_PRICE_MAX) throw new XboardApiError('bad_request', 0, code)
  return minor
}

function normalizePlanPatch(patch: XboardPlanPatch | null | undefined, requireRequired: boolean, allowId = false): Record<string, unknown> {
  if (!patch || typeof patch !== 'object' || Array.isArray(patch)) throw new XboardApiError('bad_request', 0, 'plan_patch_invalid')
  const fields: Record<string, unknown> = {}
  for (const [key, value] of Object.entries(patch as Record<string, unknown>)) {
    if (!PLAN_PATCH_FIELDS.has(key) || value === undefined || (key === 'id' && !allowId)) continue
    if (key === 'id') fields.id = normalizePlanId(value, 'plan_id_invalid')
    else if (key === 'name') fields.name = normalizePlanName(value)
    else if (key === 'content') {
      if (typeof value !== 'string' || value.length > 65536 || /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/.test(value)) throw new XboardApiError('bad_request', 0, 'plan_content_invalid')
      fields.content = value
    } else if (key === 'transfer_enable') fields.transfer_enable = normalizePlanNonNegative(value, 'plan_transfer_enable_invalid')
    else if (key === 'speed_limit') fields.speed_limit = value === null ? null : normalizePlanNonNegative(value, 'plan_speed_limit_invalid')
    else if (key === 'device_limit') fields.device_limit = value === null ? null : normalizePlanNonNegative(value, 'plan_device_limit_invalid')
    else if (key === 'capacity_limit') fields.capacity_limit = value === null ? null : normalizePlanNonNegative(value, 'plan_capacity_limit_invalid')
    else if (key === 'reset_traffic_method') fields.reset_traffic_method = value === null ? null : normalizePlanNonNegative(value, 'plan_reset_traffic_method_invalid')
    else if (key === 'tags') {
      if (!Array.isArray(value) || value.some((tag) => typeof tag !== 'string')) throw new XboardApiError('bad_request', 0, 'plan_tags_invalid')
      fields.tags = value
    } else if (key === 'show' || key === 'sell' || key === 'renew') {
      if (typeof value !== 'boolean') throw new XboardApiError('bad_request', 0, `plan_${key}_invalid`)
      fields[key] = value
    } else if (PLAN_PRICE_FIELDS.has(key)) fields[key] = normalizePlanMinor(value)
  }
  if (patch.force_update !== undefined) {
    if (typeof patch.force_update !== 'boolean') throw new XboardApiError('bad_request', 0, 'plan_force_update_invalid')
    // Propagation belongs to plan/save edits, never creates or plan/update status toggles.
    if (allowId && fields.id !== undefined) fields.force_update = patch.force_update
  }
  if (requireRequired) {
    if (fields.name === undefined) throw new XboardApiError('bad_request', 0, 'plan_name_required')
    if (fields.transfer_enable === undefined) throw new XboardApiError('bad_request', 0, 'plan_transfer_enable_required')
  }
  return fields
}

function validPlanInteger(value: unknown, nullable = false): boolean {
  return (nullable && value === null) || (typeof value === 'number' && Number.isSafeInteger(value))
}

function parsePlanRow(value: unknown): XboardPlan {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new XboardApiError('invalid_response', 200, 'invalid_plan_row')
  const row = value as Record<string, unknown>
  try {
    const id = normalizePlanId(row.id, 'invalid_plan_row')
    const name = normalizePlanName(row.name, 'invalid_plan_row')
    if (!Array.isArray(row.tags) || row.tags.some((tag) => typeof tag !== 'string') || typeof row.content !== 'string') throw new Error()
    if (!validPlanInteger(row.capacity_limit, true) || !validPlanInteger(row.transfer_enable) || (row.transfer_enable as number) < 0 ||
      !((row.speed_limit === null) || validPlanInteger(row.speed_limit) && (row.speed_limit as number) >= 0) ||
      !validPlanInteger(row.device_limit, true) || (row.device_limit !== null && (row.device_limit as number) < 0) ||
      !validPlanInteger(row.capacity_limit, true) || (row.capacity_limit !== null && (row.capacity_limit as number) < 0) ||
      typeof row.show !== 'boolean' || typeof row.sell !== 'boolean' || typeof row.renew !== 'boolean' ||
      !validPlanInteger(row.reset_traffic_method, true) || !validPlanInteger(row.sort) ||
      !validPlanInteger(row.created_at) || !validPlanInteger(row.updated_at)) throw new Error()
    const priceFields = ['month_price', 'quarter_price', 'half_year_price', 'year_price', 'two_year_price', 'three_year_price', 'onetime_price', 'reset_price']
    for (const key of priceFields) {
      if (!validPlanInteger(row[key], true) || (row[key] !== null && ((row[key] as number) < 0 || (row[key] as number) > PLAN_PRICE_MAX))) throw new Error()
    }
    for (const key of ['users_count', 'active_users_count', 'pending_orders_count']) {
      if (row[key] !== undefined && (!validPlanInteger(row[key]) || (row[key] as number) < 0)) throw new Error()
    }
    return { ...row, id, name } as XboardPlan
  } catch (error) {
    if (error instanceof XboardApiError && error.kind === 'invalid_response') throw error
    throw new XboardApiError('invalid_response', 200, 'invalid_plan_row')
  }
}

function parsePlanRows(value: unknown): XboardPlan[] {
  const candidate = Array.isArray(value) ? value : value && typeof value === 'object' && Array.isArray((value as Record<string, unknown>).data)
    ? (value as Record<string, unknown>).data
    : null
  if (!Array.isArray(candidate)) throw new XboardApiError('invalid_response', 200, 'invalid_plan_rows')
  return candidate.map(parsePlanRow)
}

function normalizeNodeText(value: unknown, code: string, max: number): string {
  if (typeof value !== 'string') throw new XboardApiError('bad_request', 0, code)
  const text = value.trim()
  if (!text || text.length > max || /[\u0000-\u001f\u007f]/.test(text)) throw new XboardApiError('bad_request', 0, code)
  return text
}

function normalizeNodePatch(patch: XboardNodePatch | null | undefined, requireName: boolean): Record<string, unknown> {
  if (!patch || typeof patch !== 'object' || Array.isArray(patch)) throw new XboardApiError('bad_request', 0, 'node_patch_invalid')
  const fields: Record<string, unknown> = {}
  for (const [key, value] of Object.entries(patch as Record<string, unknown>)) {
    if (!NODE_PATCH_FIELDS.has(key) || value === undefined) continue
    if (key === 'name') fields.name = normalizeNodeText(value, 'node_name_invalid', 160)
    else if (key === 'type') fields.type = normalizeNodeText(value, 'node_type_invalid', 64).toLowerCase()
    else if (key === 'enabled') {
      if (typeof value !== 'boolean') throw new XboardApiError('bad_request', 0, 'node_enabled_invalid')
      fields.enabled = value
    } else if (key === 'show') {
      if (typeof value !== 'number' || !Number.isSafeInteger(value) || (value !== 0 && value !== 1)) throw new XboardApiError('bad_request', 0, 'node_show_invalid')
      fields.show = value
    } else if (key === 'machine_id') {
      fields.machine_id = value === null ? null : normalizeNodeId(value, 'node_machine_id_invalid')
    } else if (key === 'protocol_policy' || key === 'route_policy') {
      if (!value || typeof value !== 'object' || Array.isArray(value)) throw new XboardApiError('bad_request', 0, `${key}_invalid`)
      fields[key] = value
    }
  }
  if (requireName && fields.name === undefined) throw new XboardApiError('bad_request', 0, 'node_name_required')
  return fields
}

function parseNodeRow(value: unknown): XboardNode {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new XboardApiError('invalid_response', 200, 'invalid_node_row')
  try {
    const row = value as Record<string, unknown>
    const id = normalizeNodeId(row.id, 'invalid_node_row')
    const name = normalizeNodeText(row.name, 'invalid_node_row', 160)
    const type = normalizeNodeText(row.type ?? row.node_kind, 'invalid_node_row', 64)
    const result: XboardNode = { ...row, id, name, type }
    if (row.compat_node_id !== undefined) result.compat_node_id = normalizeNodeId(row.compat_node_id, 'invalid_node_row')
    if (row.machine_id !== undefined && row.machine_id !== null) result.machine_id = normalizeNodeId(row.machine_id, 'invalid_node_row')
    if (row.parent_id !== undefined && row.parent_id !== null) result.parent_id = normalizeNodeId(row.parent_id, 'invalid_node_row')
    if (row.enabled !== undefined && typeof row.enabled !== 'boolean') throw new XboardApiError('invalid_response', 200, 'invalid_node_row')
    if (row.show !== undefined && typeof row.show !== 'boolean') throw new XboardApiError('invalid_response', 200, 'invalid_node_row')
    if (row.sort !== undefined && (typeof row.sort !== 'number' || !Number.isSafeInteger(row.sort))) throw new XboardApiError('invalid_response', 200, 'invalid_node_row')
    return result
  } catch (error) {
    if (error instanceof XboardApiError && error.kind === 'invalid_response') throw error
    throw new XboardApiError('invalid_response', 200, 'invalid_node_row')
  }
}

function parseNodeRows(value: unknown): XboardNode[] {
  const candidate = Array.isArray(value) ? value : value && typeof value === 'object' && Array.isArray((value as Record<string, unknown>).data)
    ? (value as Record<string, unknown>).data
    : null
  if (!Array.isArray(candidate)) throw new XboardApiError('invalid_response', 200, 'invalid_node_rows')
  return candidate.map(parseNodeRow)
}

/** 归一化 selected 范围的混合 id 列表：数字取正整数、字符串去空白，去重后非空且不超过 500。 */
function normalizeUserId(id: XboardUserId): XboardUserId {
  if (typeof id === 'number') {
    if (!Number.isSafeInteger(id) || id <= 0) throw new XboardApiError('bad_request', 0, 'user_id_invalid')
    return id
  }
  if (typeof id === 'string') {
    const text = id.trim()
    if (!text || text.length > 128 || /[\s\u0000-\u001f\u007f]/.test(text)) throw new XboardApiError('bad_request', 0, 'user_id_invalid')
    return text
  }
  throw new XboardApiError('bad_request', 0, 'user_id_invalid')
}

function normalizeSafeString(value: unknown, code: string): string {
  if (typeof value !== 'string') throw new XboardApiError('bad_request', 0, code)
  const text = value.trim()
  if (!text || text.length > 320 || /[\s\u0000-\u001f\u007f]/.test(text)) throw new XboardApiError('bad_request', 0, code)
  return text
}

function normalizeUserIds(ids: XboardUserId[]): XboardUserId[] {
  if (!Array.isArray(ids)) throw new XboardApiError('bad_request', 0, 'user_ids_invalid')
  const seen = new Set<string>()
  const normalized: XboardUserId[] = []
  for (const id of ids) {
    if (typeof id === 'number') {
      if (!Number.isSafeInteger(id) || id <= 0) throw new XboardApiError('bad_request', 0, 'user_ids_invalid')
      const key = `n:${id}`
      if (seen.has(key)) continue
      seen.add(key)
      normalized.push(id)
      continue
    }
    if (typeof id === 'string') {
      const text = id.trim()
      if (!text || text.length > 128 || /[\s\u0000-\u001f\u007f]/.test(text)) throw new XboardApiError('bad_request', 0, 'user_ids_invalid')
      const key = `s:${text}`
      if (seen.has(key)) continue
      seen.add(key)
      normalized.push(text)
      continue
    }
    throw new XboardApiError('bad_request', 0, 'user_ids_invalid')
  }
  if (normalized.length === 0) throw new XboardApiError('bad_request', 0, 'user_ids_required')
  if (normalized.length > 500) throw new XboardApiError('bad_request', 0, 'user_ids_invalid')
  return normalized
}


const TRADE_NO = /^[A-Za-z0-9_-]{1,160}$/
function cleanTradeNo(value: string): string {
  const text = String(value ?? '').trim()
  if (!TRADE_NO.test(text)) throw new XboardApiError('bad_request', 0, 'trade_no_invalid')
  return text
}
export function parseOrderRow(value: unknown): XboardOrder {
  if (!value || typeof value !== 'object') throw new XboardApiError('invalid_response', 200, 'invalid_order')
  const r = value as Record<string, unknown>
  const num = (v: unknown, fallback = 0) => (typeof v === 'number' && Number.isFinite(v) ? v : fallback)
  const opt = (v: unknown) => (typeof v === 'number' && Number.isFinite(v) ? v : null)
  if (typeof r.trade_no !== 'string' || typeof r.status !== 'number') throw new XboardApiError('invalid_response', 200, 'invalid_order')
  const user = r.user && typeof r.user === 'object' ? r.user as Record<string, unknown> : {}
  const plan = r.plan && typeof r.plan === 'object' ? r.plan as Record<string, unknown> : null
  const status = [0, 2, 3, 4].includes(r.status) ? r.status as XboardOrderStatus : 2
  return {
    id: num(r.id), trade_no: r.trade_no, user_id: num(r.user_id),
    user: { id: num(user.id), email: typeof user.email === 'string' ? user.email : '' },
    plan_id: opt(r.plan_id), plan: plan ? { id: num(plan.id), name: typeof plan.name === 'string' ? plan.name : '' } : null,
    period: typeof r.period === 'string' ? r.period : '', type: num(r.type, 1), status,
    total_amount: num(r.total_amount), discount_amount: num(r.discount_amount), balance_amount: num(r.balance_amount),
    surplus_amount: num(r.surplus_amount), refund_amount: num(r.refund_amount),
    callback_no: typeof r.callback_no === 'string' ? r.callback_no : null,
    commission_status: num(r.commission_status), commission_balance: num(r.commission_balance),
    invite_user_id: opt(r.invite_user_id), paid_at: opt(r.paid_at), created_at: num(r.created_at), updated_at: num(r.updated_at),
  }
}
export function parseOrderPage(value: unknown): XboardOrderPage {
  if (!value || typeof value !== 'object' || !Array.isArray((value as Record<string, unknown>).data) || typeof (value as Record<string, unknown>).total !== 'number') {
    throw new XboardApiError('invalid_response', 200, 'invalid_order_page')
  }
  const r = value as Record<string, unknown>
  return { data: (r.data as unknown[]).map(parseOrderRow), total: r.total as number, current: typeof r.current === 'number' ? r.current : 1, pageSize: typeof r.pageSize === 'number' ? r.pageSize : 10 }
}
function orderQueryBody(query: XboardOrderQuery = {}): Record<string, unknown> {
  const body: Record<string, unknown> = { current: Math.max(1, Math.trunc(query.current ?? 1)), pageSize: Math.min(200, Math.max(1, Math.trunc(query.pageSize ?? 20))) }
  for (const key of ['trade_no', 'email', 'period'] as const) { const v = query[key]?.trim(); if (v) body[key] = v.slice(0, 160) }
  if (query.status !== undefined && query.status !== '') body.status = String(query.status)
  if (query.type !== undefined && query.type !== '') body.type = String(query.type)
  if (query.is_commission) body.is_commission = true
  return body
}

export function createXboardAdminApi(options: XboardApiOptions = {}): XboardAdminApi {
  const baseUrl = cleanBaseUrl(options.baseUrl ?? '/api/v2')
  const adminPath = cleanPath(options.adminPath ?? 'admin')
  const timeoutMs = options.timeoutMs ?? 12_000
  const fetchImpl = options.fetchImpl ?? globalThis.fetch?.bind(globalThis)
  if (!fetchImpl) throw new XboardApiError('network', 0, 'fetch_unavailable')

  async function requestJson<T = unknown>(path: string, requestOptions: { method?: 'GET' | 'POST'; params?: Record<string, string | number | undefined>; body?: Record<string, unknown>; form?: boolean; multipart?: FormData; signal?: AbortSignal } = {}): Promise<T> {
    const method = requestOptions.method ?? 'GET'
    const token = options.getToken?.() ?? null
    if (!token) throw new XboardApiError('unauthorized', 401, 'admin_auth_required')
    const query = encodeParams(requestOptions.params)
    const url = `${baseUrl}/${adminPath}/${cleanEndpointPath(path)}${query}`
    const headers: Record<string, string> = { Accept: 'application/json', Authorization: `Bearer ${token}` }
    const init: RequestInit = { method, headers, credentials: 'omit', cache: 'no-store', redirect: 'error' }
    if (requestOptions.multipart) {
      // 浏览器自动设置 multipart boundary；不手写 Content-Type。
      init.body = requestOptions.multipart
    } else if (requestOptions.body) {
      if (requestOptions.form) {
        headers['Content-Type'] = 'application/x-www-form-urlencoded;charset=UTF-8'
        init.body = new URLSearchParams(Object.entries(requestOptions.body).map(([key, value]) => [key, String(value)]))
      } else {
        headers['Content-Type'] = 'application/json'
        init.body = JSON.stringify(requestOptions.body)
      }
    }
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), requestOptions.multipart ? Math.max(timeoutMs, 120_000) : timeoutMs)
    const external = requestOptions.signal
    const abort = () => controller.abort()
    external?.addEventListener('abort', abort, { once: true })
    init.signal = controller.signal
    try {
      let response: Response
      try { response = await fetchImpl(url, init) } catch { throw new XboardApiError('network', 0, 'network_error') }
      let body: unknown
      try { body = await response.json() } catch { throw new XboardApiError('invalid_response', response.status, 'invalid_response') }
      if (!response.ok) {
        const code = body && typeof body === 'object' && 'error' in body ? safeCode((body as Record<string, unknown>).error, `http_${response.status}`) : `http_${response.status}`
        throw new XboardApiError(kindFor(response.status), response.status, code)
      }
      return envelopeData<T>(body)
    } finally {
      clearTimeout(timer)
      external?.removeEventListener('abort', abort)
    }
  }

  const statData = async (path: string, signal?: AbortSignal): Promise<unknown> => {
    const value = await requestJson<Record<string, unknown>>(path, { signal })
    if (value && typeof value === 'object' && 'data' in value) return value.data
    return value
  }

  const userPage = async (params?: Record<string, string | number | undefined>, signal?: AbortSignal): Promise<XboardUserPage> => {
    const value = await requestJson<XboardUserPage | { data?: XboardUserPage }>('user/fetch', { method: 'GET', params, signal })
    const page = value && typeof value === 'object' && 'data' in value && value.data && typeof value.data === 'object' && Array.isArray((value.data as XboardUserPage).data)
      ? value.data as XboardUserPage
      : value as XboardUserPage
    if (!page || !Array.isArray(page.data) || typeof page.total !== 'number') throw new XboardApiError('invalid_response', 200, 'invalid_user_page')
    return page
  }

  const normalizePageNumber = (value: unknown, max: number, code: string): number => {
    if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 1 || value > max) {
      throw new XboardApiError('bad_request', 0, code)
    }
    return value
  }

  const normalizeHistoryParams = (params?: XboardUserHistoryParams): { current: number; pageSize: number } => {
    if (params !== undefined && (!params || typeof params !== 'object' || Array.isArray(params))) {
      throw new XboardApiError('bad_request', 0, 'pagination_invalid')
    }
    const current = normalizePageNumber(params?.current ?? 1, 1_000_000, 'pagination_invalid')
    const pageSize = normalizePageNumber(params?.pageSize ?? 20, 200, 'pagination_invalid')
    return { current, pageSize }
  }

  const validNullableInteger = (value: unknown): value is number | null =>
    value === null || (typeof value === 'number' && Number.isSafeInteger(value))
  const validNullableString = (value: unknown): value is string | null =>
    value === null || typeof value === 'string'

  const parseHistoryEntry = (value: unknown): XboardUserHistoryEntry => {
    if (!value || typeof value !== 'object' || Array.isArray(value)) throw new XboardApiError('invalid_response', 200, 'invalid_user_history')
    const row = value as Record<string, unknown>
    if (!validNullableInteger(row.id) || !validNullableString(row.action) || !validNullableInteger(row.actor_admin_id) ||
      !validNullableString(row.outcome) || !(row.details === null || (typeof row.details === 'object' && !Array.isArray(row.details))) ||
      !validNullableInteger(row.created_at)) {
      throw new XboardApiError('invalid_response', 200, 'invalid_user_history')
    }
    return {
      id: row.id,
      action: row.action,
      actor_admin_id: row.actor_admin_id,
      outcome: row.outcome,
      details: row.details as Record<string, unknown> | null,
      created_at: row.created_at,
    }
  }

  const parseHistoryPage = (value: unknown): XboardUserHistoryPage => {
    if (!value || typeof value !== 'object' || Array.isArray(value)) throw new XboardApiError('invalid_response', 200, 'invalid_user_history')
    const page = value as Record<string, unknown>
    const total = page.total
    const current = page.current
    const pageSize = page.pageSize
    if (!Array.isArray(page.data) || typeof total !== 'number' || !Number.isSafeInteger(total) || total < 0 ||
      typeof current !== 'number' || !Number.isSafeInteger(current) || current < 1 || current > 1_000_000 ||
      typeof pageSize !== 'number' || !Number.isSafeInteger(pageSize) || pageSize < 1 || pageSize > 200) {
      throw new XboardApiError('invalid_response', 200, 'invalid_user_history')
    }
    return {
      data: page.data.map(parseHistoryEntry),
      total: total as number,
      current: current as number,
      pageSize: pageSize as number,
    }
  }

  const normalizeInviteTarget = (target: XboardInviteUserTarget): Record<string, unknown> => {
    if (target === null) return { invite_user_email: null }
    if (!target || typeof target !== 'object' || Array.isArray(target)) {
      throw new XboardApiError('bad_request', 0, 'invite_target_invalid')
    }
    const record = target as Record<string, unknown>
    const hasEmail = Object.prototype.hasOwnProperty.call(record, 'invite_user_email')
    const hasId = Object.prototype.hasOwnProperty.call(record, 'invite_user_id')
    const hasClear = Object.prototype.hasOwnProperty.call(record, 'clear')
    if ((hasEmail && hasId) || (hasClear && (hasEmail || hasId)) || (!hasEmail && !hasId && !hasClear) || (hasClear && record.clear !== true)) {
      throw new XboardApiError('bad_request', 0, 'invite_target_invalid')
    }
    if (hasClear) {
      if (Object.keys(record).length !== 1) throw new XboardApiError('bad_request', 0, 'invite_target_invalid')
      return { invite_user_email: null }
    }
    if (hasEmail) {
      if (Object.keys(record).length !== 1) throw new XboardApiError('bad_request', 0, 'invite_target_invalid')
      return { invite_user_email: normalizeSafeString(record.invite_user_email, 'invite_target_invalid') }
    }
    if (Object.keys(record).length !== 1) throw new XboardApiError('bad_request', 0, 'invite_target_invalid')
    try {
      return { invite_user_id: normalizeUserId(record.invite_user_id as XboardUserId) }
    } catch {
      throw new XboardApiError('bad_request', 0, 'invite_target_invalid')
    }
  }

  const setInviteUser = async (id: XboardUserId, target: XboardInviteUserTarget, signal?: AbortSignal): Promise<XboardUserActionResult> =>
    userWrite('user/setInviteUser', { id: normalizeUserId(id), ...normalizeInviteTarget(target) }, signal)

  const fetchUserHistory = async (id: XboardUserId, params?: XboardUserHistoryParams, signal?: AbortSignal): Promise<XboardUserHistoryPage> => {
    const userId = normalizeUserId(id)
    const pagination = normalizeHistoryParams(params)
    const value = await requestJson<XboardUserHistoryPage>('user/history', {
      method: 'GET',
      params: { user_id: userId, current: pagination.current, pageSize: pagination.pageSize },
      signal,
    })
    return parseHistoryPage(value)
  }
  /** 单用户详情：GET user/getUserInfoById?id=，返回脱敏投影（无密码散列）。 */
  const getUserInfoById = async (id: XboardUserId, signal?: AbortSignal): Promise<XboardUserDetail> => {
    const userId = normalizeUserId(id)
    const value = await requestJson<XboardUserDetail | { data?: XboardUserDetail }>('user/getUserInfoById', { method: 'GET', params: { id: userId }, signal })
    const detail = value && typeof value === 'object' && 'data' in value && value.data && typeof value.data === 'object'
      ? value.data as XboardUserDetail
      : value as XboardUserDetail
    if (!detail || typeof detail !== 'object' || typeof detail.email !== 'string') {
      throw new XboardApiError('invalid_response', 200, 'invalid_user_detail')
    }
    return detail
  }

  /** 批量生成用户：后缀必填，数量 1..500 与服务端一致，密码只由服务端响应返回。 */
  const generateUsers = async (input: XboardGenerateInput, signal?: AbortSignal): Promise<XboardGeneratedUser[]> => {
    const suffix = typeof input?.email_suffix === 'string' ? input.email_suffix.trim() : ''
    if (!suffix || suffix.includes('@') || /\s/.test(suffix)) throw new XboardApiError('bad_request', 0, 'email_suffix_invalid')
    const body: Record<string, unknown> = { email_suffix: suffix }
    if (input.email_prefix !== undefined) {
      const prefix = String(input.email_prefix).trim()
      if (prefix) body.email_prefix = prefix
    }
    if (input.generate_count !== undefined) {
      const count = input.generate_count
      if (typeof count !== 'number' || !Number.isSafeInteger(count) || count < 1 || count > 500) {
        throw new XboardApiError('bad_request', 0, 'generate_count_invalid')
      }
      body.generate_count = count
    }
    if (!body.email_prefix && body.generate_count === undefined) throw new XboardApiError('bad_request', 0, 'generate_target_required')
    if (input.plan_id !== undefined) body.plan_id = input.plan_id
    if (input.expired_at !== undefined) body.expired_at = input.expired_at
    if (typeof input.password === 'string' && input.password) body.password = input.password
    const value = await requestJson<unknown>('user/generate', { method: 'POST', body, signal })
    // 单前缀分支上游只回 true，不返回账号明细。
    if (value === true) return []
    if (!Array.isArray(value)) throw new XboardApiError('invalid_response', 200, 'invalid_generated_users')
    return value as XboardGeneratedUser[]
  }

  /** 群发邮件：只入队，不等同已投递；selected 必须带 user_ids，filtered 必须带 filter。 */
  const sendMailToUsers = async (input: XboardMailInput, signal?: AbortSignal): Promise<boolean> => {
    const scope = input?.scope
    if (scope !== 'selected' && scope !== 'filtered' && scope !== 'all') throw new XboardApiError('bad_request', 0, 'scope_invalid')
    const subject = typeof input.subject === 'string' ? input.subject.trim() : ''
    const content = typeof input.content === 'string' ? input.content.trim() : ''
    if (!subject || !content) throw new XboardApiError('bad_request', 0, 'mail_content_required')
    const body: Record<string, unknown> = { scope, subject, content }
    if (scope === 'selected') {
      const ids = normalizeUserIds(input.user_ids ?? [])
      if (!ids.length) throw new XboardApiError('bad_request', 0, 'user_ids_required')
      body.user_ids = ids
    } else if (scope === 'filtered') {
      if (!Array.isArray(input.filter) || !input.filter.length) throw new XboardApiError('bad_request', 0, 'filter_required')
      body.filter = input.filter
      if (input.sort) body.sort = input.sort
      if (input.sort_type) body.sort_type = input.sort_type
    }
    const value = await requestJson<unknown>('user/sendMail', { method: 'POST', body, signal })
    return unwrapUserResult(value).updated === 1
  }

  /** 删除用户：有关联订单/财务记录时服务端返回 422，前端必须原样报错，不得静默重试。 */
  const destroyUser = async (id: XboardUserId, signal?: AbortSignal): Promise<boolean> =>
    unwrapUserResult(await userWrite('user/destroy', { id: normalizeUserId(id) }, signal)).updated === 1

  /** 订单佣金状态：上游只允许 0/1/3，且只写 commission_status，不改订单金额或销售状态。 */
  const updateOrderCommission = async (tradeNo: string, commissionStatus: 0 | 1 | 3, signal?: AbortSignal): Promise<boolean> => {
    if (commissionStatus !== 0 && commissionStatus !== 1 && commissionStatus !== 3) {
      throw new XboardApiError('bad_request', 0, 'commission_status_invalid')
    }
    const value = await requestJson<unknown>('order/update', {
      method: 'POST',
      body: { trade_no: cleanTradeNo(tradeNo), commission_status: commissionStatus },
      signal,
    })
    return unwrapUserResult(value).updated === 1
  }
  const unwrapUserResult = (value: unknown): XboardUserActionResult => {
    if (typeof value === 'boolean') return { updated: value ? 1 : 0 }
    if (value && typeof value === 'object') {
      const record = value as Record<string, unknown>
      if (typeof record.data === 'boolean') return { updated: record.data ? 1 : 0 }
      if (record.data && typeof record.data === 'object') return record.data as XboardUserActionResult
      return value as XboardUserActionResult
    }
    return {}
  }
  const userAction = (path: string, id: XboardUserId, extra: Record<string, unknown> = {}, signal?: AbortSignal) => requestJson<XboardUserActionResult | boolean | { data?: XboardUserActionResult }>(path, { method: 'POST', body: { id, ...extra }, signal }).then(unwrapUserResult)
  const userWrite = (path: string, body: Record<string, unknown>, signal?: AbortSignal) => requestJson<XboardUserActionResult | boolean | { data?: XboardUserActionResult }>(path, { method: 'POST', body, signal }).then(unwrapUserResult)
  // async 包装让本地校验失败也以 rejected promise 形式出现，与其它请求方法一致。
  const selectedBatch = async (path: string, ids: XboardUserId[], patch: XboardUserPatch | null, signal?: AbortSignal) => userWrite(path, {
    scope: 'selected',
    user_ids: normalizeUserIds(ids),
    ...sanitizeUserPatch(patch),
  }, signal)
  /**
   * CSV 下载不走 requestJson：响应体是 text/csv 而非 JSON envelope，且失败时正文绝不能进入错误信息。
   * 仅接受 text/csv（返回文本）或兼容的二进制类型（返回 Blob），其余 2xx 视为 invalid_response。
   */
  const csvDownload = async (path: string, ids: XboardUserId[], signal?: AbortSignal): Promise<Blob | string> =>
    requestCsv(path, { method: 'POST', body: { scope: 'selected', user_ids: normalizeUserIds(ids) }, signal })
  async function requestCsv(path: string, requestOptions: { method?: 'GET' | 'POST'; params?: Record<string, string | number | undefined>; body?: Record<string, unknown>; signal?: AbortSignal } = {}): Promise<Blob | string> {
    const signal = requestOptions.signal
    const token = options.getToken?.() ?? null
    if (!token) throw new XboardApiError('unauthorized', 401, 'admin_auth_required')
    const url = `${baseUrl}/${adminPath}/${cleanEndpointPath(path)}${encodeParams(requestOptions.params)}`
    const headers: Record<string, string> = { Accept: 'text/csv, application/json', Authorization: `Bearer ${token}` }
    const init: RequestInit = { method: requestOptions.method ?? 'POST', headers, credentials: 'omit', cache: 'no-store', redirect: 'error' }
    if (requestOptions.body) { headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(requestOptions.body) }
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), timeoutMs)
    const external = signal
    const abort = () => controller.abort()
    external?.addEventListener('abort', abort, { once: true })
    init.signal = controller.signal
    try {
      let response: Response
      try { response = await fetchImpl(url, init) } catch { throw new XboardApiError('network', 0, 'network_error') }
      if (!response.ok) {
        // 失败体是 JSON envelope：只提取稳定 error code；正文一律丢弃，避免 CSV/敏感内容外泄。
        let code = `http_${response.status}`
        try {
          const text = await response.text()
          const parsed = text ? JSON.parse(text) : null
          if (parsed && typeof parsed === 'object' && 'error' in parsed) code = safeCode((parsed as Record<string, unknown>).error, code)
        } catch { /* 保持 http_<status> 兜底码 */ }
        throw new XboardApiError(kindFor(response.status), response.status, code)
      }
      const contentType = (response.headers.get('content-type') ?? '').toLowerCase()
      // response.text() 会按 UTF-8 解码并静默剥掉前导 BOM；后端刻意带 BOM 以兼容 Excel，
      // 这里按字节解码保留它，使调用方重新编码保存时不会丢失。
      if (/^text\/csv\b/.test(contentType)) return new TextDecoder('utf-8', { ignoreBOM: true }).decode(await response.arrayBuffer())
      if (/^(?:application|binary)\/(?:octet-stream|vnd\.ms-excel)\b/.test(contentType) || /^text\/plain\b/.test(contentType)) return await response.blob()
      throw new XboardApiError('invalid_response', response.status, 'invalid_response')
    } finally {
      clearTimeout(timer)
      external?.removeEventListener('abort', abort)
    }
  }
  const nodeWrite = async (path: string, body: Record<string, unknown>, signal?: AbortSignal): Promise<XboardUserActionResult> => {
    const value = await requestJson<XboardUserActionResult | boolean | { data?: XboardUserActionResult | boolean }>(path, {
      method: 'POST',
      body,
      signal,
    })
    return unwrapUserResult(value)
  }

  const saveNode = async (patch: XboardNodePatch, signal?: AbortSignal): Promise<XboardUserActionResult> =>
    nodeWrite('server/manage/save', normalizeNodePatch(patch, true), signal)

  const updateNode = async (id: XboardNodeId, patch: XboardNodePatch, signal?: AbortSignal): Promise<XboardUserActionResult> =>
    nodeWrite('server/manage/update', { id: normalizeNodeId(id), ...normalizeNodePatch(patch, false) }, signal)

  const dropNode = async (id: XboardNodeId, signal?: AbortSignal): Promise<XboardUserActionResult> =>
    nodeWrite('server/manage/drop', { id: normalizeNodeId(id) }, signal)

  const planWrite = async (path: string, body: Record<string, unknown>, signal?: AbortSignal): Promise<XboardUserActionResult> => {
    const value = await requestJson<XboardUserActionResult | boolean | { data?: XboardUserActionResult | boolean }>(path, {
      method: 'POST',
      body,
      signal,
    })
    return unwrapUserResult(value)
  }

  const savePlan = async (patch: XboardPlanPatch, signal?: AbortSignal): Promise<XboardUserActionResult> =>
    planWrite('plan/save', normalizePlanPatch(patch, true, true), signal)

  const updatePlan = async (id: number | string, patch: XboardPlanPatch, signal?: AbortSignal): Promise<XboardUserActionResult> =>
    planWrite('plan/update', { id: normalizePlanId(id), ...normalizePlanPatch(patch, false) }, signal)

  const copyPlan = async (id: number | string, signal?: AbortSignal): Promise<boolean> => {
    const value = await requestJson<unknown>('plan/copy', { method: 'POST', body: { id: normalizePlanId(id) }, signal })
    if (value !== true) throw new XboardApiError('invalid_response', 200, 'plan_copy_not_confirmed')
    return true
  }

  const dropPlan = async (id: number | string, signal?: AbortSignal): Promise<boolean> => {
    const value = await requestJson<unknown>('plan/drop', { method: 'POST', body: { id: normalizePlanId(id) }, signal })
    if (value !== true) throw new XboardApiError('invalid_response', 200, 'plan_drop_not_confirmed')
    return true
  }

  const sortPlans = async (ids: number[], signal?: AbortSignal): Promise<boolean> => {
    if (!Array.isArray(ids) || ids.length === 0 || ids.length > 500) throw new XboardApiError('bad_request', 0, 'plan_sort_ids_invalid')
    const ordered = ids.map(id => normalizePlanId(id))
    if (new Set(ordered).size !== ordered.length) throw new XboardApiError('bad_request', 0, 'plan_sort_ids_invalid')
    const value = await requestJson<unknown>('plan/sort', { method: 'POST', body: { ids: ordered }, signal })
    if (value !== true) throw new XboardApiError('invalid_response', 200, 'plan_sort_not_confirmed')
    return true
  }

  return {
    requestJson,
    requestCsv,
    getStats: (signal) => statData('stat/getStats', signal),
    getOverride: (signal) => statData('stat/getOverride', signal),
    getOrder: (params, signal) => requestJson('stat/getOrder', { params, signal }),
    getRanking: (params, signal) => requestJson('stat/getRanking', { params, signal }),
    getTrafficRank: (params, signal) => requestJson('stat/getTrafficRank', { params, signal }),
    fetchUsers: userPage,
    getUserInfoById,
    generateUsers,
    sendMailToUsers,
    destroyUser,
    updateOrderCommission,
    setInviteUser,
    fetchUserHistory,
    saveUser: (patch, signal) => userWrite('user/save', { ...patch }, signal),
    updateUser: (id, patch, signal) => userWrite('user/update', { id, ...patch }, signal),
    // user/ban 与 user/resetTraffic 按 scope/user_ids/filter 选人，缺省为全租户；单个用户必须显式 selected，解封走 update。
    banUser: (id, banned, signal) => banned
      ? selectedBatch('user/ban', [id], null, signal)
      : userWrite('user/update', { id: normalizeUserId(id), banned: false }, signal),
    resetTraffic: (id, signal) => selectedBatch('user/resetTraffic', [id], null, signal),
    resetSecret: (id, signal) => userAction('user/resetSecret', id, {}, signal),
    batchUpdateUsers: (ids, patch, signal) => selectedBatch('user/batchUpdate', ids, patch, signal),
    batchDeleteUsers: (ids, signal) => selectedBatch('user/batchDelete', ids, null, signal),
    dumpUsersCsv: (ids, signal) => csvDownload('user/dumpCSV', ids, signal),
    fetchNodes: async (signal) => parseNodeRows(await requestJson<unknown>('server/manage/fetch', { signal })),
    saveNode,
    updateNode,
    dropNode,
    fetchPlans: async (signal) => parsePlanRows(await requestJson<unknown>('plan/fetch', { signal })),
    savePlan,
    updatePlan,
    copyPlan,
    dropPlan,
    sortPlans,
    fetchOrders: async (query, signal) => parseOrderPage(await requestJson<unknown>('order/fetch', { method: 'POST', body: orderQueryBody(query), signal })),
    orderDetail: async (tradeNo, signal) => parseOrderRow(await requestJson<unknown>('order/detail', { method: 'POST', body: { trade_no: cleanTradeNo(tradeNo) }, signal })),
    markOrderPaid: async (tradeNo, signal) => { await requestJson('order/paid', { method: 'POST', body: { trade_no: cleanTradeNo(tradeNo) }, signal }); return true },
    cancelOrder: async (tradeNo, signal) => { await requestJson('order/cancel', { method: 'POST', body: { trade_no: cleanTradeNo(tradeNo) }, signal }); return true },
  }
}
