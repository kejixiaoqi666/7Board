/*!
 * @sevenboard/admin-api — 7Board 原生管理端 /api/v1 客户端（仅源码包）。
 *
 * 端点（对齐 docs/API_V1.md 与 src/native/admin_console.rs）：
 * - POST /api/v1/admin/login          { email, password } -> { token, token_type, expires_in, admin_id }
 * - POST /api/v1/admin/logout         -> { revoked: true }
 * - GET  /api/v1/admin/me             -> { id, email, display_name, roles }
 * - GET  /api/v1/admin/summary        -> 运行摘要
 * - GET  /api/v1/admin/capabilities   -> 功能矩阵
 * - GET  /api/v1/admin/schema         -> public schema 字段快照
 * - GET  /api/v1/admin/audit?limit&cursor -> { items, next_cursor, limit }（cursor 为整数 id，倒序）
 *
 * 成功响应为裸 JSON；错误响应为 {"error":"stable_code"}（可带 field）。
 * 安全约束：
 * - token 仅保存在闭包内存中，不写 localStorage/cookie/任何持久层；
 * - login 绝不附带 Authorization；其余方法每次读取当前 token 并附带；
 * - 错误对象、message 与任何输出都不包含密码、Authorization、token、响应体或 schema 内容。
 */

export const DEFAULT_BASE_URL = "/api/v1";
export const DEFAULT_TIMEOUT_MS = 12_000;
/** 响应体读取上限（schema 快照最多 5000 列，留足余量）。 */
export const MAX_RESPONSE_BYTES = 4 * 1024 * 1024;
export const MAX_AUDIT_PAGE_LIMIT = 200;

export type FetchLike = (
  input: RequestInfo | URL,
  init?: RequestInit,
) => Promise<Response>;

/** 错误分类：按 HTTP 状态区分，或客户端侧原因。 */
export type AdminApiErrorKind =
  | "unauthorized" // 401
  | "forbidden" // 403
  | "conflict" // 409
  | "unprocessable" // 422
  | "rate_limited" // 429
  | "unavailable" // 503
  | "bad_request" // 其他 4xx
  | "server_error" // 其他 5xx
  | "http" // 其他非 2xx
  | "network" // fetch 抛错
  | "timeout"
  | "aborted"
  | "invalid_response" // 2xx 但形状不合法 / 超限
  | "client"; // 发请求前的本地校验失败（缺 token、参数非法等）

export interface AdminApiErrorInit {
  kind: AdminApiErrorKind;
  /** HTTP 状态；客户端侧错误为 0。 */
  status: number;
  /** 稳定错误码（服务端 error 字段，或客户端自定义码）。 */
  code: string;
  /** 服务端校验错误附带的字段名（如 protocol_policy_unknown_field.field）。 */
  field?: string;
}

const KIND_MESSAGE: Record<AdminApiErrorKind, string> = {
  unauthorized: "Admin session is missing, invalid or expired",
  forbidden: "Admin request is forbidden",
  conflict: "Admin request conflicts with current state",
  unprocessable: "Admin request was rejected as unprocessable",
  rate_limited: "Too many admin attempts",
  unavailable: "Admin service is unavailable",
  bad_request: "Admin request was rejected",
  server_error: "Admin service failed",
  http: "Unexpected admin HTTP response",
  network: "Network error while calling admin API",
  timeout: "Admin API request timed out",
  aborted: "Admin API request was aborted",
  invalid_response: "Admin API returned an unexpected response",
  client: "Invalid admin API call",
};

/** 结构化错误。message 固定由 kind+code 组成，不含任何请求/响应内容。 */
export class AdminApiError extends Error {
  readonly kind: AdminApiErrorKind;
  readonly status: number;
  readonly code: string;
  readonly field?: string;

  constructor(init: AdminApiErrorInit) {
    super(`${KIND_MESSAGE[init.kind]} (${init.code})`);
    this.name = "AdminApiError";
    this.kind = init.kind;
    this.status = init.status;
    this.code = init.code;
    if (init.field !== undefined) this.field = init.field;
  }

  get isUnauthorized(): boolean {
    return this.status === 401;
  }
  get isForbidden(): boolean {
    return this.status === 403;
  }
  get isConflict(): boolean {
    return this.status === 409;
  }
  get isUnprocessable(): boolean {
    return this.status === 422;
  }
  get isUnavailable(): boolean {
    return this.status === 503;
  }

  /** 避免被 JSON.stringify/日志无意带出多余内容。 */
  toJSON(): { name: string; kind: AdminApiErrorKind; status: number; code: string; field?: string } {
    const out: { name: string; kind: AdminApiErrorKind; status: number; code: string; field?: string } = {
      name: this.name,
      kind: this.kind,
      status: this.status,
      code: this.code,
    };
    if (this.field !== undefined) out.field = this.field;
    return out;
  }
}

/* ------------------------------ 响应类型 ------------------------------ */

export interface AdminLoginRequest {
  email: string;
  password: string;
}

export interface AdminSession {
  token: string;
  token_type: string;
  /** 秒；服务端当前固定 28800。 */
  expires_in: number;
  admin_id: number;
}

export interface AdminLogoutResult {
  revoked: boolean;
}

export interface AdminProfile {
  id: number;
  email: string;
  display_name: string;
  roles: string[];
}

export interface AdminSummary {
  generated_at: string | null;
  users: { total: number; admins: number };
  subscriptions: { active_or_pending: number };
  plans: { active: number };
  orders: { total: number };
  fabric: {
    logical_nodes: number;
    members: number;
    online_members: number;
    online_sessions: number;
    online_users: number;
  };
  traffic: {
    batches: number;
    ledger_entries: number;
    up_bytes: number;
    down_bytes: number;
    last_batch_at: string | null;
  };
  legacy_samples: { traffic: number; machine_load: number };
}

export interface AdminFeatureFlags {
  read: boolean;
  write: boolean;
}

export interface AdminCapabilities {
  runtime: string;
  database: string;
  api_namespace: string;
  legacy_xboard_compatibility: boolean;
  /** 键为功能名（users/plans/subscriptions/orders/nodes/traffic/certificates/audit …）。 */
  features: Record<string, AdminFeatureFlags>;
  bounded_page_limit: number;
  node_report_key_required: boolean;
}

export interface AdminSchemaColumn {
  table: string;
  column: string;
  data_type: string;
  udt: string;
  nullable: boolean;
  position: number;
}

export interface AdminSchemaSnapshot {
  schema: string;
  table_count: number;
  column_count: number;
  /** true 表示字段超过 5000 上限被截断。 */
  truncated: boolean;
  columns: AdminSchemaColumn[];
}

export interface AdminAuditEvent {
  id: number;
  request_id: string | null;
  actor_admin_id: number | null;
  action: string;
  resource_type: string;
  resource_id: string | null;
  outcome: string;
  /** 服务端已递归脱敏的详情。 */
  details: unknown;
  created_at: string;
}

export interface AdminAuditPage {
  items: AdminAuditEvent[];
  /** 下一页游标（上一页最后一条 id）；null 表示没有更多。 */
  next_cursor: number | null;
  limit: number;
}

export interface AdminAuditQuery {
  /** 1–200 的整数，省略则由服务端默认 50。 */
  limit?: number;
  /** 上一页的 next_cursor（整数 id）。 */
  cursor?: number | string | null;
}

/* ------------------------------ 选项与客户端 ------------------------------ */

export interface AdminApiOptions {
  /** 默认 "/api/v1"；相对路径（以 / 开头）或 http(s) 绝对地址。 */
  baseUrl?: string;
  /** 单请求超时（毫秒），默认 12000。 */
  timeoutMs?: number;
  /** 替身 fetch；默认 globalThis.fetch。 */
  fetchImpl?: FetchLike;
  /** 初始 token（仅内存）。 */
  token?: string | null;
  /**
   * 外部 token 来源（例如 React 状态）。每个鉴权请求读取一次；
   * 返回非空时优先于内部 token。SDK 不会对其持久化。
   */
  getToken?: () => string | null | undefined;
}

export interface AdminRequestOptions {
  signal?: AbortSignal;
}

export interface AdminApi {
  /** 登录。不发送 Authorization；成功后 token 仅存入内存并随后续请求发送。 */
  login(credentials: AdminLoginRequest, options?: AdminRequestOptions): Promise<AdminSession>;
  /** 登出。成功或服务端判定 401（会话已失效）后清除内存 token。 */
  logout(options?: AdminRequestOptions): Promise<AdminLogoutResult>;
  me(options?: AdminRequestOptions): Promise<AdminProfile>;
  summary(options?: AdminRequestOptions): Promise<AdminSummary>;
  capabilities(options?: AdminRequestOptions): Promise<AdminCapabilities>;
  schema(options?: AdminRequestOptions): Promise<AdminSchemaSnapshot>;
  audit(query?: AdminAuditQuery, options?: AdminRequestOptions): Promise<AdminAuditPage>;
  /** 注入 token（仅内存）。非法值抛 AdminApiError(client)。 */
  setToken(token: string): void;
  /** 清除内存 token。 */
  clearToken(): void;
  /** 是否持有 token（不暴露 token 本身）。 */
  hasToken(): boolean;
}

/* ------------------------------ 内部工具 ------------------------------ */

function clientError(code: string): AdminApiError {
  return new AdminApiError({ kind: "client", status: 0, code });
}

function invalidResponse(status: number, code = "invalid_response"): AdminApiError {
  return new AdminApiError({ kind: "invalid_response", status, code });
}

const TOKEN_PATTERN = /^[\x21-\x7e]{1,4096}$/; // 可见 ASCII，无空白/控制字符

function validateToken(token: unknown): string {
  if (typeof token !== "string" || !TOKEN_PATTERN.test(token)) {
    throw clientError("invalid_token");
  }
  return token;
}

function normalizeBaseUrl(raw: string): string {
  const trimmed = raw.replace(/\/+$/, "");
  if (!/^\/(?!\/)/.test(trimmed) && !/^https?:\/\//i.test(trimmed)) {
    throw clientError("invalid_base_url");
  }
  return trimmed;
}

function kindForStatus(status: number): AdminApiErrorKind {
  switch (status) {
    case 401:
      return "unauthorized";
    case 403:
      return "forbidden";
    case 409:
      return "conflict";
    case 422:
      return "unprocessable";
    case 429:
      return "rate_limited";
    case 503:
      return "unavailable";
    default:
      if (status >= 400 && status < 500) return "bad_request";
      if (status >= 500) return "server_error";
      return "http";
  }
}

const CODE_PATTERN = /^[a-z0-9_.:-]{1,96}$/i;
const FIELD_PATTERN = /^[a-z0-9_.\[\]-]{1,96}$/i;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

async function readBodyText(response: Response, maxBytes: number): Promise<string | null> {
  const declared = Number(response.headers.get("content-length"));
  if (Number.isFinite(declared) && declared > maxBytes) {
    void response.body?.cancel().catch(() => undefined);
    return null;
  }
  if (!response.body) {
    const text = await response.text();
    return text.length > maxBytes ? null : text;
  }
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let total = 0;
  let out = "";
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    total += value.byteLength;
    if (total > maxBytes) {
      void reader.cancel().catch(() => undefined);
      return null;
    }
    out += decoder.decode(value, { stream: true });
  }
  return out + decoder.decode();
}

function parseJson(text: string): unknown {
  if (text.length === 0) return undefined;
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

/** 从错误响应体里只提取稳定 code 与 field；其余内容一律丢弃。 */
function errorFromResponse(status: number, body: unknown): AdminApiError {
  let code = `http_${status}`;
  let field: string | undefined;
  if (isRecord(body)) {
    if (typeof body.error === "string" && CODE_PATTERN.test(body.error)) code = body.error;
    if (typeof body.field === "string" && FIELD_PATTERN.test(body.field)) field = body.field;
  }
  const init: AdminApiErrorInit = { kind: kindForStatus(status), status, code };
  if (field !== undefined) init.field = field;
  return new AdminApiError(init);
}

/* ------------------------------ 响应校验 ------------------------------ */

const isNum = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);
const isStr = (v: unknown): v is string => typeof v === "string";
const isStrOrNull = (v: unknown): v is string | null => v === null || typeof v === "string";

function need<T>(value: T | undefined, status: number): T {
  if (value === undefined) throw invalidResponse(status);
  return value;
}

function asRecord(value: unknown, status: number): Record<string, unknown> {
  if (!isRecord(value)) throw invalidResponse(status);
  return value;
}

function asNum(value: unknown, status: number): number {
  if (!isNum(value)) throw invalidResponse(status);
  return value;
}

function asStr(value: unknown, status: number): string {
  if (!isStr(value)) throw invalidResponse(status);
  return value;
}

function asBool(value: unknown, status: number): boolean {
  if (typeof value !== "boolean") throw invalidResponse(status);
  return value;
}

function asStrOrNull(value: unknown, status: number): string | null {
  if (!isStrOrNull(value)) throw invalidResponse(status);
  return value;
}

function parseSession(value: unknown, status: number): AdminSession {
  const r = asRecord(value, status);
  return {
    token: validateTokenResponse(r.token, status),
    token_type: asStr(r.token_type, status),
    expires_in: asNum(r.expires_in, status),
    admin_id: asNum(r.admin_id, status),
  };
}

function validateTokenResponse(token: unknown, status: number): string {
  if (typeof token !== "string" || !TOKEN_PATTERN.test(token)) throw invalidResponse(status);
  return token;
}

function parseProfile(value: unknown, status: number): AdminProfile {
  const r = asRecord(value, status);
  if (!Array.isArray(r.roles) || !r.roles.every(isStr)) throw invalidResponse(status);
  return {
    id: asNum(r.id, status),
    email: asStr(r.email, status),
    display_name: asStr(r.display_name, status),
    roles: r.roles.slice(),
  };
}

function parseSummary(value: unknown, status: number): AdminSummary {
  const r = asRecord(value, status);
  const users = asRecord(r.users, status);
  const subs = asRecord(r.subscriptions, status);
  const plans = asRecord(r.plans, status);
  const orders = asRecord(r.orders, status);
  const fabric = asRecord(r.fabric, status);
  const traffic = asRecord(r.traffic, status);
  const legacy = asRecord(r.legacy_samples, status);
  return {
    generated_at: asStrOrNull(r.generated_at, status),
    users: { total: asNum(users.total, status), admins: asNum(users.admins, status) },
    subscriptions: { active_or_pending: asNum(subs.active_or_pending, status) },
    plans: { active: asNum(plans.active, status) },
    orders: { total: asNum(orders.total, status) },
    fabric: {
      logical_nodes: asNum(fabric.logical_nodes, status),
      members: asNum(fabric.members, status),
      online_members: asNum(fabric.online_members, status),
      online_sessions: asNum(fabric.online_sessions, status),
      online_users: asNum(fabric.online_users, status),
    },
    traffic: {
      batches: asNum(traffic.batches, status),
      ledger_entries: asNum(traffic.ledger_entries, status),
      up_bytes: asNum(traffic.up_bytes, status),
      down_bytes: asNum(traffic.down_bytes, status),
      last_batch_at: asStrOrNull(traffic.last_batch_at, status),
    },
    legacy_samples: {
      traffic: asNum(legacy.traffic, status),
      machine_load: asNum(legacy.machine_load, status),
    },
  };
}

function parseCapabilities(value: unknown, status: number): AdminCapabilities {
  const r = asRecord(value, status);
  const rawFeatures = asRecord(r.features, status);
  const features: Record<string, AdminFeatureFlags> = {};
  for (const [name, flags] of Object.entries(rawFeatures)) {
    const f = asRecord(flags, status);
    features[name] = { read: asBool(f.read, status), write: asBool(f.write, status) };
  }
  return {
    runtime: asStr(r.runtime, status),
    database: asStr(r.database, status),
    api_namespace: asStr(r.api_namespace, status),
    legacy_xboard_compatibility: asBool(r.legacy_xboard_compatibility, status),
    features,
    bounded_page_limit: asNum(r.bounded_page_limit, status),
    node_report_key_required: asBool(r.node_report_key_required, status),
  };
}

function parseSchema(value: unknown, status: number): AdminSchemaSnapshot {
  const r = asRecord(value, status);
  if (!Array.isArray(r.columns)) throw invalidResponse(status);
  const columns = r.columns.map((raw): AdminSchemaColumn => {
    const c = asRecord(raw, status);
    return {
      table: asStr(c.table, status),
      column: asStr(c.column, status),
      data_type: asStr(c.data_type, status),
      udt: asStr(c.udt, status),
      nullable: asBool(c.nullable, status),
      position: asNum(c.position, status),
    };
  });
  return {
    schema: asStr(r.schema, status),
    table_count: asNum(r.table_count, status),
    column_count: asNum(r.column_count, status),
    truncated: asBool(r.truncated, status),
    columns,
  };
}

function parseAuditPage(value: unknown, status: number): AdminAuditPage {
  const r = asRecord(value, status);
  if (!Array.isArray(r.items)) throw invalidResponse(status);
  const items = r.items.map((raw): AdminAuditEvent => {
    const e = asRecord(raw, status);
    const actor = e.actor_admin_id;
    if (actor !== null && !isNum(actor)) throw invalidResponse(status);
    return {
      id: asNum(e.id, status),
      request_id: asStrOrNull(e.request_id, status),
      actor_admin_id: actor as number | null,
      action: asStr(e.action, status),
      resource_type: asStr(e.resource_type, status),
      resource_id: asStrOrNull(e.resource_id, status),
      outcome: asStr(e.outcome, status),
      details: need(e.details === undefined ? null : e.details, status),
      created_at: asStr(e.created_at, status),
    };
  });
  const next = r.next_cursor;
  if (next !== null && !isNum(next)) throw invalidResponse(status);
  return { items, next_cursor: next as number | null, limit: asNum(r.limit, status) };
}

function parseLogout(value: unknown, status: number): AdminLogoutResult {
  const r = asRecord(value, status);
  return { revoked: asBool(r.revoked, status) };
}

function buildAuditQueryString(query: AdminAuditQuery | undefined): string {
  if (!query) return "";
  const params: string[] = [];
  if (query.limit !== undefined) {
    if (
      !Number.isInteger(query.limit) ||
      query.limit < 1 ||
      query.limit > MAX_AUDIT_PAGE_LIMIT
    ) {
      throw clientError("invalid_limit");
    }
    params.push(`limit=${query.limit}`);
  }
  const cursor = query.cursor;
  if (cursor !== undefined && cursor !== null) {
    const text = typeof cursor === "number" ? String(cursor) : cursor;
    const ok =
      typeof cursor === "number"
        ? Number.isSafeInteger(cursor) && cursor > 0
        : typeof cursor === "string" && /^[1-9][0-9]{0,18}$/.test(cursor);
    if (!ok) throw clientError("invalid_cursor");
    params.push(`cursor=${encodeURIComponent(text)}`);
  }
  return params.length ? `?${params.join("&")}` : "";
}

/* ------------------------------ 工厂 ------------------------------ */

export * from './xboard.ts';
export * from './xboard-ops.ts';

export function createAdminApi(options: AdminApiOptions = {}): AdminApi {
  const baseUrl = normalizeBaseUrl(options.baseUrl ?? DEFAULT_BASE_URL);
  const timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  if (!Number.isFinite(timeoutMs) || timeoutMs <= 0) throw clientError("invalid_timeout");
  const getToken = options.getToken;
  let memoryToken: string | null =
    options.token === undefined || options.token === null ? null : validateToken(options.token);

  function currentToken(): string | null {
    if (getToken) {
      const external = getToken();
      // An injected token source is authoritative: an empty source must not
      // resurrect a stale token retained by the SDK's private login state.
      return external === null || external === undefined ? null : validateToken(external);
    }
    return memoryToken;
  }

  async function request(
    method: "GET" | "POST",
    path: string,
    opts: { auth: boolean; body?: unknown; signal?: AbortSignal },
  ): Promise<{ status: number; data: unknown }> {
    const headers: Record<string, string> = { Accept: "application/json" };
    if (opts.auth) {
      const token = currentToken();
      if (token === null) throw clientError("admin_auth_required");
      headers.Authorization = `Bearer ${token}`;
    }
    const init: RequestInit = {
      method,
      headers,
      credentials: "omit",
      cache: "no-store",
      redirect: "error",
    };
    if (opts.body !== undefined) {
      headers["Content-Type"] = "application/json";
      init.body = JSON.stringify(opts.body);
    }

    const fetchImpl: FetchLike | undefined = options.fetchImpl ?? globalThis.fetch?.bind(globalThis);
    if (!fetchImpl) throw clientError("fetch_unavailable");

    const controller = new AbortController();
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      controller.abort();
    }, timeoutMs);
    const external = opts.signal;
    const onExternalAbort = () => controller.abort();
    if (external) {
      if (external.aborted) controller.abort();
      else external.addEventListener("abort", onExternalAbort, { once: true });
    }
    init.signal = controller.signal;

    try {
      let response: Response;
      try {
        response = await fetchImpl(`${baseUrl}${path}`, init);
      } catch {
        throw abortOrNetwork();
      }
      let text: string | null;
      try {
        text = await readBodyText(response, MAX_RESPONSE_BYTES);
      } catch {
        throw abortOrNetwork();
      }
      const status = response.status;
      if (text === null) {
        throw invalidResponse(status, "response_too_large");
      }
      const parsed = parseJson(text);
      if (status < 200 || status >= 300) throw errorFromResponse(status, parsed);
      if (parsed === undefined) throw invalidResponse(status);
      return { status, data: parsed };
    } finally {
      clearTimeout(timer);
      external?.removeEventListener("abort", onExternalAbort);
    }

    function abortOrNetwork(): AdminApiError {
      if (timedOut) return new AdminApiError({ kind: "timeout", status: 0, code: "timeout" });
      if (external?.aborted) return new AdminApiError({ kind: "aborted", status: 0, code: "aborted" });
      return new AdminApiError({ kind: "network", status: 0, code: "network_error" });
    }
  }

  async function getJson<T>(
    path: string,
    parse: (value: unknown, status: number) => T,
    opts?: AdminRequestOptions,
  ): Promise<T> {
    const signal = opts?.signal;
    const { status, data } = await request("GET", path, signal ? { auth: true, signal } : { auth: true });
    return parse(data, status);
  }

  return {
    async login(credentials, opts) {
      if (
        !credentials ||
        typeof credentials.email !== "string" ||
        credentials.email.trim() === "" ||
        typeof credentials.password !== "string" ||
        credentials.password === ""
      ) {
        throw clientError("invalid_credentials_input");
      }
      const reqOpts: { auth: false; body: AdminLoginRequest; signal?: AbortSignal } = {
        auth: false,
        body: { email: credentials.email, password: credentials.password },
      };
      if (opts?.signal) reqOpts.signal = opts.signal;
      const { status, data } = await request("POST", "/admin/login", reqOpts);
      const session = parseSession(data, status);
      memoryToken = session.token;
      return session;
    },

    async logout(opts) {
      const signal = opts?.signal;
      try {
        const { status, data } = await request(
          "POST",
          "/admin/logout",
          signal ? { auth: true, signal } : { auth: true },
        );
        const result = parseLogout(data, status);
        memoryToken = null;
        return result;
      } catch (error) {
        // 会话已失效：本地 token 也应清除，避免反复使用死 token。
        if (error instanceof AdminApiError && error.status === 401) memoryToken = null;
        throw error;
      }
    },

    me: (opts) => getJson("/admin/me", parseProfile, opts),
    summary: (opts) => getJson("/admin/summary", parseSummary, opts),
    capabilities: (opts) => getJson("/admin/capabilities", parseCapabilities, opts),
    schema: (opts) => getJson("/admin/schema", parseSchema, opts),
    audit(query, opts) {
      let qs: string;
      try {
        qs = buildAuditQueryString(query);
      } catch (error) {
        return Promise.reject(error);
      }
      return getJson(`/admin/audit${qs}`, parseAuditPage, opts);
    },

    setToken(token) {
      memoryToken = validateToken(token);
    },
    clearToken() {
      memoryToken = null;
    },
    hasToken() {
      try {
        return currentToken() !== null;
      } catch {
        return false;
      }
    },
  };
}
export * from './xboard-content.ts';
export * from './xboard-payment.ts';
export * from './xboard-system.ts';
export * from './xboard-queue.ts';
export * from './xboard-theme.ts';
export * from './xboard-plugin.ts';
