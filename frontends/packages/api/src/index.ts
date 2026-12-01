/*!
 * @sevenboard/api — 7Board 公开账户 API 客户端（仅源码包，供 Vite/TS workspace 直接导入）。
 *
 * 端点约定（与后端 src/native_app.rs / src/native/passport.rs 对齐）：
 * - POST /api/v1/passport/auth/login
 * - POST /api/v1/passport/auth/register
 * - POST /api/v1/passport/auth/forget
 * - POST /api/v1/passport/comm/sendEmailVerify
 * - GET  /api/v1/guest/comm/config
 * - GET  /api/v1/user/info
 * - GET  /api/v1/auth/me
 * - GET  /api/v1/user/subscription/link
 * - GET  /api/v1/user/stat/getTrafficLog
 * - GET  /api/v1/user/getSubscribe
 * - GET  /api/v1/user/getStat
 * - GET  /api/v1/user/notice/fetch
 * - GET  /api/v1/user/server/fetch
 * - GET  /api/v1/user/plan/fetch
 * - POST /api/v1/user/order/save
 * - GET  /api/v1/user/order/fetch
 * - GET  /api/v1/user/order/detail
 * - POST /api/v1/user/order/cancel
 * - GET  /api/v1/user/order/check
 * - GET  /api/v1/user/order/getPaymentMethod
 * - POST /api/v1/user/order/checkout
 * - POST /api/v1/user/coupon/check
 * - POST /api/v1/auth/logout
 * 成功信封：{ status: "success", message, data, error: null }
 * 信封形态：/user/info、/user/stat/getTrafficLog、/user/getSubscribe、/user/getStat、
 * /user/server/fetch 与交易端点（/user/plan/fetch、/user/order/save|fetch|detail|cancel|
 * check|getPaymentMethod）走成功信封；/auth/me、/user/subscription/link、/auth/logout、
 * /user/notice/fetch 返回裸 JSON（notice/fetch 为 { data, total }，无信封）；
 * /user/order/checkout 返回裸 { type, data }（无信封）。
 * 鉴权方法经 getAuthData 每次读取一次完整 Authorization 值；公开方法绝不附加该头。
 *
 * 只使用 JS 标准 API（fetch / AbortController / TextDecoder），
 * 支持注入 fetchImpl 便于 mock 测试；不打印秘密、不使用 localStorage、不改变页面导航。
 */

export const DEFAULT_BASE_URL = "/api/v1";
export const DEFAULT_TIMEOUT_MS = 12_000;
/** 所有响应的读取上限（含流式读取上限）。 */
export const MAX_RESPONSE_BYTES = 1024 * 1024; // 1 MiB
/** 回显给调用者的服务端 message 最短截断长度。 */
export const MAX_MESSAGE_CHARS = 512;

export type FetchLike = (
  input: RequestInfo | URL,
  init?: RequestInit,
) => Promise<Response>;

export interface AccountApiOptions {
  /** 后端根路径，默认 "/api/v1"；可为相对路径（以 / 开头）或 http(s) 绝对地址。 */
  baseUrl?: string;
  /** 单请求超时（毫秒），默认 12000。 */
  timeoutMs?: number;
  /** 替身 fetch，便于 mock/测试；默认 globalThis.fetch。 */
  fetchImpl?: FetchLike;
  /**
   * 鉴权方法专用：每个鉴权请求读取一次当前完整 Authorization 值（形如 "Bearer <token>"，
   * 即登录返回的 auth_data，不得重复前缀）。返回 null/undefined 视为未登录，在发请求前以
   * AUTH_REQUIRED 失败；值不含法（空/换行/多余空格/重复 Bearer 等）以 INVALID_AUTH_DATA 失败。
   * 公开方法不使用此回调，也不附带 Authorization 头。
   */
  getAuthData?: () => string | null | undefined;
}

export interface AuthSession {
  token: string;
  /** 形如 "Bearer <token>"。 */
  auth_data: string;
  is_admin: boolean;
}

/**
 * 客端配置包。后端 v1 实际只返回其中一部分字段
 * （tos_url / is_email_verify / is_invite_force / email_whitelist_suffix /
 *  is_recaptcha / recaptcha_site_key / app_description / app_url / logo），
 * 其余 XBoard 兼容字段缺省时属正常情况。
 */
export interface GuestConfig {
  tos_url: string | null;
  is_email_verify: number;
  is_invite_force: number;
  is_recaptcha: number;
  /** 0 表示未启用；否则为可注册邮箱后缀列表。 */
  email_whitelist_suffix: string[] | 0;
  recaptcha_site_key: string | null;
  app_description: string | null;
  app_url: string | null;
  logo: string | null;
  /** 以下为可选/兼容字段，后端可能缺省： */
  is_captcha?: number;
  captcha_type?: string;
  turnstile_site_key?: string | null;
  hcaptcha_site_key?: string | null;
  telegram_login_enable?: number;
  telegram_bot_username?: string | null;
}

/** GET /user/info 显式挑选的账户字段（对应后端 xboard_user.rs 22-71，成功信封 data）。 */
export interface UserInfo {
  email: string;
  transfer_enable: number;
  last_login_at: number | null;
  created_at: number;
  banned: 0 | 1;
  remind_expire: number;
  remind_traffic: number;
  expired_at: number | null;
  balance: number;
  commission_balance: number;
  plan_id: number | null;
  discount: number | null;
  commission_rate: number | null;
  telegram_id: number | null;
  uuid: string | null;
  avatar_url: string | null;
}

/** GET /auth/me 显式挑选的账户概要（对应后端 user_account.rs 210-240，裸 JSON；不透传 metadata）。 */
export interface AccountSummary {
  id: string;
  email: string;
  /** 服务端状态整数，允许负值。 */
  status: number;
  is_admin: boolean;
  balance_minor: number;
  traffic_limit_bytes: number;
  /** 累计已用流量，取服务端权威字段而非按日日志求和。 */
  traffic_used_bytes: number;
  expires_at: string | null;
}

/** GET /user/subscription/link 裸 JSON { token, subscription_url }。 */
export interface SubscriptionLink {
  token: string;
  subscription_url: string;
}

/** GET /user/stat/getTrafficLog 成功信封 data 中的按日明细。 */
export interface TrafficLogEntry {
  u: number;
  d: number;
  record_at: number;
  server_rate: string;
}

/** GET /user/getSubscribe 成功信封 data 内嵌套餐的显式挑选字段（对应后端 xboard_plan_resource 的 name；其余字段不透传）。 */
export interface DashboardSubscriptionPlan {
  name: string;
}

/**
 * GET /user/getSubscribe 成功信封 data（对应后端 xboard_dashboard.rs 264-281）。
 * nullable 与后端实际一致：plan_id/expired_at/uuid/device_limit/speed_limit/next_reset_at/
 * plan/reset_day 可为 null；u/d/transfer_enable/email/token/subscribe_url 恒为实际值，缺失即拒绝。
 */
export interface DashboardSubscription {
  plan_id: number | null;
  token: string;
  expired_at: number | null;
  u: number;
  d: number;
  transfer_enable: number;
  email: string;
  uuid: string | null;
  device_limit: number | null;
  /** Mbps 数值（可为小数）；<=0 表示不限速，后端报 null。 */
  speed_limit: number | null;
  next_reset_at: number | null;
  plan: DashboardSubscriptionPlan | null;
  subscribe_url: string;
  reset_day: number | null;
}

/** GET /user/getStat 成功信封 data：`[待支付订单, 未关闭工单, 邀请人数]`，三个非负安全整数。 */
export type DashboardStat = [number, number, number];

/** GET /user/server/fetch 成功信封 data 中单个节点：仅九项可见字段，不透传协议策略/host/口令。 */
export interface DashboardServer {
  id: number;
  type: string;
  /** 服务端保留数值，数值字符串转换为整数；无版本时为 null。 */
  version: number | null;
  name: string;
  /** 服务端真实形态为有限正数（整数或小数），非字符串。 */
  rate: number;
  tags: string[];
  /** 2=在线、1=近期可见、0=离线。 */
  is_online: 0 | 1 | 2;
  last_check_at: number | null;
  cache_key: string;
}

/** GET /user/notice/fetch 裸 JSON 中单条公告；content 为纯数据字符串，前端不得 v-html 渲染。 */
export interface Notice {
  id: number;
  title: string;
  content: string;
  show: boolean;
  img_url: string | null;
  tags: string[];
  sort: number;
  created_at: number;
  updated_at: number;
}

/** GET /user/notice/fetch 裸 JSON（无成功信封）：{ data, total }。 */
export interface NoticeList {
  data: Notice[];
  total: number;
}

/**
 * GET /user/plan/fetch 成功信封 data 中单个套餐：显式挑选字段（对应后端 xboard_plan_resource；
 * group_id 恒为 null 的占位一律不透传）。金额均为整数分（minor）。
 */
export interface Plan {
  id: number;
  name: string;
  tags: string[];
  content: string;
  capacity_limit: number | null;
  /** GiB，非负整数。 */
  transfer_enable: number;
  /** Mbps（可为小数）；<=0 不限速时后端报 null。 */
  speed_limit: number | null;
  device_limit: number | null;
  show: boolean;
  sell: boolean;
  renew: boolean;
  reset_traffic_method: number | null;
  sort: number;
  created_at: number;
  updated_at: number;
  /** 各周期价格，整数分；无此周期为 null。 */
  month_price: number | null;
  quarter_price: number | null;
  half_year_price: number | null;
  year_price: number | null;
  two_year_price: number | null;
  three_year_price: number | null;
  onetime_price: number | null;
  reset_price: number | null;
}

/**
 * GET /user/order/fetch|detail 成功信封 data 中单个订单：显式挑选字段（对应后端 order_resource；
 * payment_id/handling_amount/surplus_order_ids 恒为 null 的占位一律不透传）。
 * 金额均为整数分（minor）。
 */
export interface Order {
  id: number;
  plan_id: number | null;
  coupon_id: number | null;
  /** 订单类型（order_type），整数。 */
  type: number;
  /** 周期名（legacy 形态，如 month_price）。 */
  period: string;
  trade_no: string;
  callback_no: string | null;
  total_amount: number;
  discount_amount: number;
  surplus_amount: number;
  refund_amount: number;
  balance_amount: number;
  /** 0=待支付、2=取消/失败、3=已支付、4=已退款。 */
  status: number;
  paid_at: number | null;
  created_at: number;
  updated_at: number;
  plan: Plan | null;
  invite_user_id: number | null;
  /** 佣金状态（整数；3 表示退款作废未发放）。 */
  commission_status: number;
  commission_balance: number;
  actual_commission_balance: number;
}

/** GET /user/order/getPaymentMethod 成功信封 data 中单个支付方式（对应 list_payment_methods）。 */
export interface PaymentMethod {
  id: number;
  name: string;
  /** 驱动标识（如 EPay/Stripe/Manual）。 */
  payment: string;
  icon: string | null;
  /** 固定手续费，整数分。 */
  handling_fee_fixed: number;
  /** 费率为百分点数值（如 1.25 表示 1.25%；后端返回 handling_fee_percent_milli / 1000）。 */
  handling_fee_percent: number;
}

/**
 * POST /user/coupon/check 成功信封 data 中单个优惠券：显式挑选字段
 * （对应 xboard_coupon.rs xboard_coupon_check；后端不回传 id/created_at/updated_at/metadata）。
 * value 为整数分（type=1 固定金额）或百分比值（type=2）。
 */
export interface Coupon {
  name: string;
  code: string;
  /** 1=固定金额、2=百分比（后端按 kind 映射）。 */
  type: 1 | 2;
  value: number;
  /** 后端恒为 true。 */
  show: boolean;
  /** 剩余可优惠次数；不限为 null，可为 0。 */
  limit_use: number | null;
  /** 每人使用上限；不限为 null。 */
  limit_use_with_user: number | null;
  /** 限制套餐 id 列表（字符串形态，后端按 compat_plan_id 转字符串）；不限为 null。 */
  limit_plan_ids: string[] | null;
  /** 限制周期列表（legacy 周期名）；不限为 null。 */
  limit_period: string[] | null;
  started_at: number | null;
  ended_at: number | null;
}

/**
 * POST /user/order/checkout 裸 JSON（无信封）：{ type, data }。
 * data 为支付指令的纯数据（字符串）或余额直付的 true；SDK 只透出校验后的原始数据，
 * 绝不外联/跳转，调用方也不得以 HTML 渲染或自动导航。
 */
export interface CheckoutResult {
  type: number;
  data: string | true;
}

export interface CreateOrderParams {
  /** 套餐 id（后端 compat_plan_id），正整数。 */
  plan_id: number;
  /** 周期（legacy 如 month_price 或 canonical 如 monthly），非空字符串，按后端照发。 */
  period: string;
  coupon_code?: string;
  /** 客户端幂等键：以 idempotency-key 请求头发送（不写入 body）；缺省由后端生成。 */
  idempotencyKey?: string;
}

export interface CheckoutParams {
  trade_no: string;
  /** 支付方式 id（getPaymentMethods 所得），可选；缺省由后端判定。 */
  method?: number;
}

export interface CheckCouponParams {
  /** 优惠券码，必填非空字符串。 */
  code: string;
  /** 套餐 id（后端 compat_plan_id），可选，正整数（用于校验该套餐是否可用）。 */
  plan_id?: number;
  /** 周期（legacy 如 month_price 或 canonical 如 monthly），可选非空字符串。 */
  period?: string;
}

export interface LoginParams {
  email: string;
  password: string;
  /** captcha provider 可选负载；如实转发，绝不自行绕过。 */
  captcha_token?: string;
  turnstile_token?: string;
  [extra: string]: unknown;
}

export interface RegisterParams {
  email: string;
  password: string;
  invite_code?: string;
  email_code?: string;
  /** captcha provider 可选负载；如实转发，绝不自行绕过。 */
  captcha_token?: string;
  turnstile_token?: string;
  [extra: string]: unknown;
}

export interface ResetPasswordParams {
  email: string;
  password: string;
  email_code: string;
}

export interface SendEmailVerifyParams {
  email: string;
}

/** GET /user/knowledge/fetch?id= 成功信封：单篇文章（body 为服务端已处理的 Markdown/HTML 文本，渲染前须净化）。 */
export interface KnowledgeArticle {
  id: number;
  category: string;
  title: string;
  updated_at: number;
  body?: string;
}

/** GET /user/knowledge/fetch 成功信封：按分类分组的文章列表（不含正文）。 */
export type KnowledgeGroups = Record<string, KnowledgeArticle[]>;

export interface TicketMessage {
  id: number;
  ticket_id: number;
  is_me: boolean;
  message: string;
  created_at: number;
  updated_at: number;
}

/** 工单：level 0/1/2=低/中/高；status 0=开启 1=关闭；reply_status 0=待回复 1=已回复。 */
export interface Ticket {
  id: number;
  level: number;
  reply_status: number;
  status: number;
  subject: string;
  created_at: number;
  updated_at: number;
  /** 详情接口才有消息数组；列表为 null。 */
  message: TicketMessage[] | null;
}

export interface CreateTicketParams {
  subject: string;
  level: 0 | 1 | 2;
  message: string;
}

export interface WithdrawParams {
  withdraw_method: string;
  withdraw_account: string;
}

export interface InviteCode {
  code: string;
  pv: number;
  status: number;
  created_at: number;
}

/** GET /user/invite/fetch：stat = [已邀请人数, 累计佣金(分), 待确认佣金(分), 佣金比例(%), 可用佣金(分)]。 */
export interface InviteOverview {
  codes: InviteCode[];
  stat: [number, number, number, number, number];
}

export interface CommissionLog {
  id: number;
  order_amount: number;
  trade_no: string;
  get_amount: number;
  created_at: number;
}

export interface Paged<T> {
  data: T[];
  total: number;
}

/** GET /user/comm/config（用户端）。 */
export interface UserCommConfig {
  is_telegram: number;
  telegram_discuss_link: string | null;
  stripe_pk: string | null;
  withdraw_methods: string[];
  withdraw_close: number;
  currency: string;
  currency_symbol: string;
  commission_distribution_enable: number;
  /** 主货币单位的提现门槛（7Board 额外字段，缺省时按上游默认 100）。 */
  commission_withdraw_limit: number;
}

export interface GiftCardCheck {
  can_redeem: boolean;
  reason: string | null;
  template_name: string;
  type_name: string;
  reward_preview: Record<string, unknown>;
}

export interface GiftCardRedeemResult {
  message: string;
  template_name: string;
  rewards: Record<string, unknown>;
}

export interface GiftCardUsage {
  id: number;
  code: string;
  template_name: string;
  template_type_name: string;
  rewards_given: Record<string, unknown>;
  created_at: number;
}

export interface ActiveSession {
  id: string;
  ip: string | null;
  user_agent: string;
  current: boolean;
  created_at: number;
  expires_at: number;
}

export interface ChangePasswordParams {
  old_password: string;
  new_password: string;
}

export interface RemindParams {
  remind_expire?: 0 | 1;
  remind_traffic?: 0 | 1;
}

export interface MailLinkParams {
  email: string;
  redirect?: string;
}

export interface AccountApi {
  getGuestConfig(): Promise<GuestConfig>;
  login(params: LoginParams): Promise<AuthSession>;
  register(params: RegisterParams): Promise<AuthSession>;
  resetPassword(params: ResetPasswordParams): Promise<true>;
  sendEmailVerify(params: SendEmailVerifyParams): Promise<true>;
  /** 鉴权读取：以下方法每次请求经 getAuthData 读取一次完整 Authorization 值。 */
  getUserInfo(): Promise<UserInfo>;
  getAccountSummary(): Promise<AccountSummary>;
  getSubscriptionLink(): Promise<SubscriptionLink>;
  getTrafficLog(): Promise<TrafficLogEntry[]>;
  /** GET /user/getSubscribe 成功信封；plan 仅挑选 name。 */
  getDashboardSubscription(): Promise<DashboardSubscription>;
  /** GET /user/getStat 成功信封；`[pending_orders, open_tickets, invitees]`。 */
  getDashboardStat(): Promise<DashboardStat>;
  /** GET /user/notice/fetch 裸 JSON { data, total }，content 为纯数据字符串。 */
  getNotices(): Promise<NoticeList>;
  /** GET /user/server/fetch 成功信封；九个可见节点字段。 */
  getServers(): Promise<DashboardServer[]>;
  /** GET /user/plan/fetch 成功信封：不传 id 返回可购套餐数组；传 id 返回单个套餐对象（均按后端实际形态）。 */
  getPlans(id?: number): Promise<Plan | Plan[]>;
  /** POST /user/order/save 成功信封：data 为 trade_no 字符串；idempotencyKey 以 idempotency-key 请求头发送。 */
  createOrder(params: CreateOrderParams): Promise<string>;
  /** GET /user/order/fetch 成功信封：订单数组；status 为 0..3 的固定查询参数（缺省不带查询）。 */
  getOrders(status?: number): Promise<Order[]>;
  /** GET /user/order/detail 成功信封：单个订单（trade_no 为固定查询参数）。 */
  getOrderDetail(tradeNo: string): Promise<Order>;
  /** POST /user/order/cancel 成功信封：data 为 true。 */
  cancelOrder(tradeNo: string): Promise<true>;
  /** GET /user/order/check 成功信封：data 为 0..4 的状态整数。 */
  checkOrder(tradeNo: string): Promise<number>;
  /** GET /user/order/getPaymentMethod 成功信封：支付方式数组。 */
  getPaymentMethods(): Promise<PaymentMethod[]>;
  /** POST /user/coupon/check 成功信封：data 为单个优惠券对象；body 必含 code，plan_id/period 可选。 */
  checkCoupon(params: CheckCouponParams): Promise<Coupon>;
  /** POST /user/order/checkout 裸 JSON { type, data }；data 为纯数据字符串或 true，SDK 不外联、不跳转。 */
  checkout(params: CheckoutParams): Promise<CheckoutResult>;
  /** GET /user/knowledge/fetch：分类分组列表，可按 keyword/language 过滤。 */
  getKnowledge(params?: { keyword?: string; language?: string }): Promise<KnowledgeGroups>;
  /** GET /user/knowledge/fetch?id=：单篇文章含正文。 */
  getKnowledgeArticle(id: number): Promise<KnowledgeArticle>;
  /** GET /user/knowledge/getCategory：分类名数组。 */
  getKnowledgeCategories(): Promise<string[]>;
  getTickets(): Promise<Ticket[]>;
  getTicket(id: number): Promise<Ticket>;
  createTicket(params: CreateTicketParams): Promise<true>;
  replyTicket(id: number, message: string): Promise<true>;
  closeTicket(id: number): Promise<true>;
  /** POST /user/ticket/withdraw：以系统工单提交佣金提现申请。 */
  withdrawCommission(params: WithdrawParams): Promise<true>;
  getInvite(): Promise<InviteOverview>;
  generateInviteCode(): Promise<true>;
  getInviteDetails(current: number, pageSize: number): Promise<Paged<CommissionLog>>;
  /** POST /user/transfer：佣金划转到余额，金额为整数分。 */
  transferCommission(amountMinor: number, idempotencyKey?: string): Promise<true>;
  getUserCommConfig(): Promise<UserCommConfig>;
  checkGiftCard(code: string): Promise<GiftCardCheck>;
  redeemGiftCard(code: string): Promise<GiftCardRedeemResult>;
  getGiftCardHistory(page: number, perPage: number): Promise<Paged<GiftCardUsage>>;
  changePassword(params: ChangePasswordParams): Promise<true>;
  updateRemind(params: RemindParams): Promise<true>;
  /** GET /user/resetSecurity：吊销旧订阅链接并返回新链接。 */
  resetSecurity(): Promise<string>;
  getActiveSessions(): Promise<ActiveSession[]>;
  removeActiveSession(sessionId: string): Promise<true>;
  /** POST /user/getQuickLoginUrl：60 秒有效的一次性免密登录链接。 */
  getQuickLoginUrl(redirect?: string): Promise<string>;
  /** GET /user/telegram/getBotInfo：未配置时以 HTTP_ERROR 拒绝。 */
  getTelegramBotInfo(): Promise<{ username: string }>;
  /** GET /passport/auth/token2Login?verify=：一次性令牌换会话（公开）。 */
  token2Login(verify: string): Promise<AuthSession>;
  /** POST /passport/auth/loginWithMailLink（公开）。 */
  loginWithMailLink(params: MailLinkParams): Promise<true>;
  logout(): Promise<true>;
}

export type AccountApiErrorCode =
  | "INVALID_BASE_URL"
  | "NO_FETCH"
  | "TIMEOUT"
  | "NETWORK_ERROR"
  | "HTTP_ERROR"
  | "INVALID_RESPONSE"
  | "RESPONSE_TOO_LARGE"
  | "AUTH_REQUIRED"
  | "INVALID_AUTH_DATA"
  | "INVALID_PARAMS";

/**
 * 业务层错误：仅携带 code / status，
 * 不携带响应体、不携带请求对象、不含任何秘密。
 */
export class AccountApiError extends Error {
  readonly code?: AccountApiErrorCode;
  readonly status?: number;

  constructor(
    message: string,
    init?: { code?: AccountApiErrorCode; status?: number },
  ) {
    super(message);
    this.name = "AccountApiError";
    this.code = init?.code;
    this.status = init?.status;
  }
}

const HTML_TAG_RE = /<\/?[a-zA-Z][^>]*>/;
const STACK_TRACE_RE =
  /(?:\bat\s+\S+\s+\(\S+:\d+:\d+\)|\n\s*at\s+|Traceback\s*\(|File\s+"[^"]*",\s+line\s+\d+)/;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function invalidResponse(detail: string): AccountApiError {
  return new AccountApiError(`Invalid response: ${detail}`, {
    code: "INVALID_RESPONSE",
  });
}

/** 反斜杠与 C0/DEL 控制字符在 WHATWG URL 解析中会产生歧义，一律拒绝。 */
const INVALID_BASE_URL_CHARS_RE = /[\\\u0000-\u001f\u007f]/;

/**
 * 规范化 baseUrl：只允许 http(s) 绝对地址或 / 开头的相对路径。
 * 返回去掉尾部 / 的规范化结果（相对路径返回 pathname），
 * 并拒绝经反斜杠/控制字符/dot segments 解析成跨域或网络路径引用的输入。
 */
export function normalizeBaseUrl(baseUrl?: string): string {
  const input = baseUrl ?? DEFAULT_BASE_URL;
  if (typeof input !== "string" || input.trim() === "") {
    throw new AccountApiError("Invalid baseUrl", { code: "INVALID_BASE_URL" });
  }
  const trimmed = input.trim();
  if (trimmed.startsWith("//")) {
    throw new AccountApiError("baseUrl must not be protocol-relative", {
      code: "INVALID_BASE_URL",
    });
  }
  if (INVALID_BASE_URL_CHARS_RE.test(trimmed)) {
    throw new AccountApiError(
      "baseUrl must not contain backslash or control characters",
      { code: "INVALID_BASE_URL" },
    );
  }
  const isAbsolute = /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed);
  let url: URL;
  try {
    if (isAbsolute) {
      url = new URL(trimmed);
      if (url.protocol !== "http:" && url.protocol !== "https:") {
        throw new AccountApiError("baseUrl must be http(s)", {
          code: "INVALID_BASE_URL",
        });
      }
      if (url.username !== "" || url.password !== "") {
        throw new AccountApiError("baseUrl must not contain userinfo", {
          code: "INVALID_BASE_URL",
        });
      }
    } else {
      if (!trimmed.startsWith("/")) {
        throw new AccountApiError("relative baseUrl must start with /", {
          code: "INVALID_BASE_URL",
        });
      }
      url = new URL(trimmed, "http://sevenboard.invalid");
      // 强制相对解析仍落在固定站内 origin，堵住 /\\host 这类经反斜杠解析成跨域的手法。
      if (url.protocol !== "http:" || url.origin !== "http://sevenboard.invalid") {
        throw new AccountApiError("relative baseUrl must stay same-origin", {
          code: "INVALID_BASE_URL",
        });
      }
      // dot segments 可把 pathname 规范成 "//host" 形式的网络路径引用，
      // 一旦作为相对字符串拼入 fetch 会被解析成跨域，必须拒绝。
      if (url.pathname.startsWith("//")) {
        throw new AccountApiError(
          "relative baseUrl must not become a network path",
          { code: "INVALID_BASE_URL" },
        );
      }
    }
  } catch (err) {
    if (err instanceof AccountApiError) {
      throw err;
    }
    throw new AccountApiError("Invalid baseUrl", { code: "INVALID_BASE_URL" });
  }
  if (url.search !== "" || url.hash !== "") {
    throw new AccountApiError("baseUrl must not contain query or hash", {
      code: "INVALID_BASE_URL",
    });
  }
  // 绝对地址返回 origin+pathname，相对路径返回 pathname；均去尾 /。
  return isAbsolute
    ? `${url.origin}${url.pathname}`.replace(/\/+$/, "")
    : url.pathname.replace(/\/+$/, "");
}

/** 收集请求中应回避回显的敏感值（password/验证码/token 等），所有非空值均收集。 */
function collectSecrets(params: Record<string, unknown>): readonly string[] {
  const secrets: string[] = [];
  for (const [key, value] of Object.entries(params)) {
    if (
      /(?:password|passwd|token|secret|code)/i.test(key) &&
      typeof value === "string" &&
      value.length > 0
    ) {
      secrets.push(value);
    }
  }
  return secrets;
}

/** 脱敏阈值：短值（不足 4 字符）过于常见，不局部替换，命中即整条丢弃，见 safeServerMessage。 */
const SHORT_SECRET_THRESHOLD = 4;

function redactMessage(message: string, secrets: readonly string[]): string {
  // 长值按长度降序替换，避免短值先替换后破坏长值内部的命中。
  const longSecrets = secrets
    .filter((s) => s.length >= SHORT_SECRET_THRESHOLD)
    .sort((a, b) => b.length - a.length);
  let out = message;
  for (const secret of longSecrets) {
    out = out.split(secret).join("[redacted]");
  }
  return out;
}

function looksUnsafeForUser(message: string): boolean {
  return HTML_TAG_RE.test(message) || STACK_TRACE_RE.test(message);
}

/**
 * 从任意错误负载中提取安全可展示的服务端 message：
 * 仅接受 string，短截断，脱敏；HTML/堆栈等技术内容一律丢弃返回 null。
 */
function safeServerMessage(
  payload: unknown,
  secrets: readonly string[],
): string | null {
  const raw = isRecord(payload) ? payload.message : undefined;
  if (typeof raw !== "string") {
    return null;
  }
  // 短敏感值（如 3 位验证码/口令）无法与常见文本区分：一旦命中，丢弃整条消息走
  // fallback，避免把常见字符误替换成 [redacted]。
  for (const secret of secrets) {
    if (secret.length < SHORT_SECRET_THRESHOLD && raw.includes(secret)) {
      return null;
    }
  }
  const redacted = redactMessage(raw, secrets);
  if (looksUnsafeForUser(redacted)) {
    return null;
  }
  return redacted.slice(0, MAX_MESSAGE_CHARS);
}

/**
 * 按大小上限读取完整响应体（流式读取上限），兼容 mock Response。
 * 超过上限抛 RESPONSE_TOO_LARGE，不把超限数据当作成功。
 */
async function readBoundedBody(res: Response, maxBytes: number): Promise<string> {
  const decoder = new TextDecoder("utf-8");
  const reader = res.body?.getReader();
  if (!reader) {
    const buffer = await res.arrayBuffer();
    if (buffer.byteLength > maxBytes) {
      throw new AccountApiError("Response body exceeds size limit", {
        code: "RESPONSE_TOO_LARGE",
        status: res.status,
      });
    }
    return decoder.decode(buffer);
  }
  const chunks: Uint8Array[] = [];
  let total = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) {
        break;
      }
      if (value) {
        total += value.byteLength;
        if (total > maxBytes) {
          throw new AccountApiError("Response body exceeds size limit", {
            code: "RESPONSE_TOO_LARGE",
            status: res.status,
          });
        }
        chunks.push(value);
      }
    }
  } catch (err) {
    // 提前结束（超限或读取异常）：发起取消但不等它完成，吞掉取消失败，不覆盖原错误。
    try {
      void reader.cancel().catch(() => undefined);
    } catch {
      // cancel 同步抛错也一律吞掉。
    }
    throw err;
  } finally {
    // 无论正常读完还是提前结束，都释放流锁，避免 reader 泄漏。
    reader.releaseLock();
  }
  const joined = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    joined.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return decoder.decode(joined);
}

interface RequestResult {
  status: number;
  payload: unknown;
}

async function request(
  fetchImpl: FetchLike,
  baseUrl: string,
  method: "GET" | "POST",
  path: string,
  bodyJson: unknown,
  timeoutMs: number,
  authValue?: string,
  extraHeaders?: Record<string, string>,
): Promise<RequestResult> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  let res: Response;
  let text: string;
  try {
    const headers: Record<string, string> = {
      "Content-Type": "application/json",
      Accept: "application/json",
    };
    if (authValue !== undefined) {
      headers.Authorization = authValue;
    }
    if (extraHeaders !== undefined) {
      for (const [key, value] of Object.entries(extraHeaders)) {
        headers[key] = value;
      }
    }
    const init: RequestInit = {
      method,
      headers,
      credentials: "same-origin",
      cache: "no-store",
      redirect: "error",
      signal: controller.signal,
    };
    if (method !== "GET") {
      init.body = JSON.stringify(bodyJson ?? {});
    }
    res = await fetchImpl(baseUrl + path, init);
    text = await readBoundedBody(res, MAX_RESPONSE_BYTES);
  } catch (err) {
    if (controller.signal.aborted) {
      throw new AccountApiError("Request timed out", { code: "TIMEOUT" });
    }
    if (err instanceof AccountApiError) {
      throw err;
    }
    throw new AccountApiError("Network request failed", {
      code: "NETWORK_ERROR",
    });
  } finally {
    clearTimeout(timer);
  }

  const status = res.status;
  let payload: unknown;
  try {
    payload = JSON.parse(text) as unknown;
  } catch {
    if (status >= 200 && status < 300) {
      throw new AccountApiError("Response is not valid JSON", {
        code: "INVALID_RESPONSE",
        status,
      });
    }
    throw new AccountApiError(`Request failed with HTTP ${status}`, {
      code: "HTTP_ERROR",
      status,
    });
  }
  return { status, payload };
}

function throwForHttpError(
  status: number,
  payload: unknown,
  secrets: readonly string[],
): never {
  const message =
    safeServerMessage(payload, secrets) ?? `Request failed with HTTP ${status}`;
  throw new AccountApiError(message, { code: "HTTP_ERROR", status });
}

/** 成功信封校验：status==='success'、error 为空、data 非空。 */
function requireSuccessData(payload: unknown): unknown {
  if (!isRecord(payload)) {
    throw invalidResponse("envelope is not an object");
  }
  if (payload.status !== "success") {
    throw invalidResponse("envelope status is not success");
  }
  if (payload.error !== null && payload.error !== undefined) {
    throw invalidResponse("envelope reports an error");
  }
  if (!("data" in payload)) {
    throw invalidResponse("envelope is missing data");
  }
  const data = payload.data;
  if (data === null || data === undefined) {
    throw invalidResponse("data is empty");
  }
  if (data === false) {
    throw invalidResponse("data is false");
  }
  return data;
}

function requireSessionData(data: unknown): AuthSession {
  if (!isRecord(data)) {
    throw invalidResponse("session is not an object");
  }
  const { token, auth_data, is_admin } = data;
  if (typeof token !== "string" || !AUTH_TOKEN_RE.test(token)) {
    throw invalidResponse("session has an invalid token");
  }
  if (typeof auth_data !== "string" || !AUTH_HEADER_RE.test(auth_data)) {
    throw invalidResponse("session has invalid auth_data");
  }
  if (typeof is_admin !== "boolean") {
    throw invalidResponse("session is missing is_admin");
  }
  return { token, auth_data, is_admin };
}

function requireTrueData(data: unknown): true {
  if (data !== true) {
    throw invalidResponse("expected data true");
  }
  return true;
}

function requireGuestConfigData(data: unknown): GuestConfig {
  if (!isRecord(data)) {
    throw invalidResponse("config is not an object");
  }
  const nullOrString = (v: unknown): boolean => typeof v === "string" || v === null;
  const numberFlag = (v: unknown): boolean => typeof v === "number";
  const requiredChecks: ReadonlyArray<readonly [string, (v: unknown) => boolean]> = [
    ["tos_url", nullOrString],
    ["is_email_verify", numberFlag],
    ["is_invite_force", numberFlag],
    ["is_recaptcha", numberFlag],
    ["recaptcha_site_key", nullOrString],
    ["app_description", nullOrString],
    ["app_url", nullOrString],
    ["logo", nullOrString],
  ];
  for (const [key, check] of requiredChecks) {
    if (!check(data[key])) {
      throw invalidResponse(`config is missing ${key}`);
    }
  }
  const whitelist = data.email_whitelist_suffix;
  if (
    whitelist !== 0 &&
    !(
      Array.isArray(whitelist) &&
      whitelist.every((item) => typeof item === "string" && item.length > 0)
    )
  ) {
    throw invalidResponse("config is missing email_whitelist_suffix");
  }
  // 可选/兼容字段：出现则校验类型，缺省视为正常。
  if (data.is_captcha !== undefined && typeof data.is_captcha !== "number") {
    throw invalidResponse("config.is_captcha has wrong type");
  }
  if (data.captcha_type !== undefined && typeof data.captcha_type !== "string") {
    throw invalidResponse("config.captcha_type has wrong type");
  }
  if (
    data.turnstile_site_key !== undefined &&
    !nullOrString(data.turnstile_site_key)
  ) {
    throw invalidResponse("config.turnstile_site_key has wrong type");
  }
  if (
    data.hcaptcha_site_key !== undefined &&
    !nullOrString(data.hcaptcha_site_key)
  ) {
    throw invalidResponse("config.hcaptcha_site_key has wrong type");
  }
  if (
    data.telegram_login_enable !== undefined &&
    typeof data.telegram_login_enable !== "number"
  ) {
    throw invalidResponse("config.telegram_login_enable has wrong type");
  }
  if (
    data.telegram_bot_username !== undefined &&
    !nullOrString(data.telegram_bot_username)
  ) {
    throw invalidResponse("config.telegram_bot_username has wrong type");
  }
  return data as unknown as GuestConfig;
}

/** 完整 Authorization 值（auth_data）严格语法：Bearer + 单个空格 + 安全 token 字符（含 base64 填充 =）。 */
const AUTH_TOKEN_RE = /^[A-Za-z0-9._~+\/-]+=*(?![\s\S])/;
const AUTH_HEADER_RE = /^Bearer [A-Za-z0-9._~+\/-]+=*(?![\s\S])/;

/**
 * 每个鉴权请求读取一次当前完整 Authorization 值：
 * 未提供 getAuthData 或返回 null/undefined → AUTH_REQUIRED；
 * 值不含法（空/换行/多余空格/重复 Bearer 等）→ INVALID_AUTH_DATA。
 * 一律不把值写入错误信息。
 */
function readAuthHeader(
  getAuthData?: () => string | null | undefined,
): string {
  if (typeof getAuthData !== "function") {
    throw new AccountApiError("Authentication required", {
      code: "AUTH_REQUIRED",
    });
  }
  let raw: unknown;
  try {
    raw = getAuthData();
  } catch {
    throw new AccountApiError("Invalid auth data", {
      code: "INVALID_AUTH_DATA",
    });
  }
  if (raw === null || raw === undefined) {
    throw new AccountApiError("Authentication required", {
      code: "AUTH_REQUIRED",
    });
  }
  if (typeof raw !== "string" || !AUTH_HEADER_RE.test(raw)) {
    throw new AccountApiError("Invalid auth data", {
      code: "INVALID_AUTH_DATA",
    });
  }
  return raw;
}

/** 脱敏集合：完整鉴权头与其 token 都作为秘密，供 throwForHttpError 使用。 */
function authSecrets(authValue: string): string[] {
  return [authValue, authValue.slice("Bearer ".length)];
}

/** 本地参数校验错误：非法入参在发出请求前直接拒绝，绝不外联后端。 */
function invalidParams(detail: string): AccountApiError {
  return new AccountApiError(`Invalid parameters: ${detail}`, {
    code: "INVALID_PARAMS",
  });
}

/** 头部值不得含 CR/LF 与控制字符，防止请求头注入。 */
const INVALID_HEADER_CHARS_RE = /[\r\n\u0000-\u001f\u007f]/;

/**
 * 校验交易号入参：非空字符串；去首尾空白后返回
 * （后端 detail/check 亦对 trade_no 做 trim，归一以避免三条路径不一致）。
 */
function requireTradeNoParam(value: unknown, label: string): string {
  if (typeof value !== "string" || value.trim() === "") {
    throw invalidParams(`${label} must be a non-empty string`);
  }
  return value.trim();
}

const isSafeInt = (v: unknown): v is number =>
  typeof v === "number" && Number.isSafeInteger(v);
const isNonNegSafeInt = (v: unknown): boolean => isSafeInt(v) && v >= 0;
/** Mbps 这类可含小数、但必须有限的值（speed_limit）。 */
const isFiniteNumber = (v: unknown): v is number =>
  typeof v === "number" && Number.isFinite(v);

/**
 * 校验订阅 URL：只接受 / 开头的站内单斜杠路径或 http(s) 绝对地址；
 * 拒绝 userinfo、协议相对、反斜杠/控制字符、非 http(s) 协议（含 javascript:）。
 * 仅校验字符串，绝不执行/跳转。
 */
function safeSubscriptionUrl(value: string): string {
  if (INVALID_BASE_URL_CHARS_RE.test(value)) {
    throw invalidResponse(
      "subscription_url contains backslash or control characters",
    );
  }
  if (value.startsWith("//")) {
    throw invalidResponse("subscription_url must not be protocol-relative");
  }
  if (value.startsWith("/")) {
    const url = new URL(value, "http://sevenboard.invalid");
    if (url.protocol !== "http:" || url.origin !== "http://sevenboard.invalid") {
      throw invalidResponse("subscription_url must stay same-origin");
    }
    if (url.pathname.startsWith("//")) {
      throw invalidResponse("subscription_url must not become a network path");
    }
    return value;
  }
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    throw invalidResponse("subscription_url is not a valid URL");
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") {
    throw invalidResponse("subscription_url must be http(s)");
  }
  if (url.username !== "" || url.password !== "") {
    throw invalidResponse("subscription_url must not contain userinfo");
  }
  return value;
}

function requireUserInfoData(data: unknown): UserInfo {
  if (!isRecord(data)) {
    throw invalidResponse("user info is not an object");
  }
  const {
    email,
    transfer_enable,
    last_login_at,
    created_at,
    banned,
    remind_expire,
    remind_traffic,
    expired_at,
    balance,
    commission_balance,
    plan_id,
    discount,
    commission_rate,
    telegram_id,
    uuid,
    avatar_url,
  } = data;
  if (typeof email !== "string") {
    throw invalidResponse("user info is missing email");
  }
  if (!isNonNegSafeInt(transfer_enable)) {
    throw invalidResponse("user info is missing transfer_enable");
  }
  if (last_login_at !== null && !isNonNegSafeInt(last_login_at)) {
    throw invalidResponse("user info is missing last_login_at");
  }
  if (!isNonNegSafeInt(created_at)) {
    throw invalidResponse("user info is missing created_at");
  }
  if (banned !== 0 && banned !== 1) {
    throw invalidResponse("user info has an invalid banned flag");
  }
  if (!isNonNegSafeInt(remind_expire)) {
    throw invalidResponse("user info is missing remind_expire");
  }
  if (!isNonNegSafeInt(remind_traffic)) {
    throw invalidResponse("user info is missing remind_traffic");
  }
  if (expired_at !== null && !isNonNegSafeInt(expired_at)) {
    throw invalidResponse("user info is missing expired_at");
  }
  if (!isNonNegSafeInt(balance)) {
    throw invalidResponse("user info is missing balance");
  }
  if (!isNonNegSafeInt(commission_balance)) {
    throw invalidResponse("user info is missing commission_balance");
  }
  if (plan_id !== null && !isNonNegSafeInt(plan_id)) {
    throw invalidResponse("user info is missing plan_id");
  }
  if (discount !== null && !isNonNegSafeInt(discount)) {
    throw invalidResponse("user info is missing discount");
  }
  if (commission_rate !== null && !isNonNegSafeInt(commission_rate)) {
    throw invalidResponse("user info is missing commission_rate");
  }
  if (telegram_id !== null && !isNonNegSafeInt(telegram_id)) {
    throw invalidResponse("user info is missing telegram_id");
  }
  if (uuid !== null && typeof uuid !== "string") {
    throw invalidResponse("user info is missing uuid");
  }
  if (avatar_url !== null && typeof avatar_url !== "string") {
    throw invalidResponse("user info is missing avatar_url");
  }
  return {
    email,
    transfer_enable,
    last_login_at,
    created_at,
    banned,
    remind_expire,
    remind_traffic,
    expired_at,
    balance,
    commission_balance,
    plan_id,
    discount,
    commission_rate,
    telegram_id,
    uuid,
    avatar_url,
  } as unknown as UserInfo;
}

function requireAccountSummaryData(data: unknown): AccountSummary {
  if (!isRecord(data)) {
    throw invalidResponse("account summary is not an object");
  }
  const {
    id,
    email,
    status,
    is_admin,
    balance_minor,
    traffic_limit_bytes,
    traffic_used_bytes,
    expires_at,
  } = data;
  if (typeof id !== "string" || id.length === 0) {
    throw invalidResponse("account summary is missing id");
  }
  if (typeof email !== "string") {
    throw invalidResponse("account summary is missing email");
  }
  if (!isSafeInt(status)) {
    throw invalidResponse("account summary is missing status");
  }
  if (typeof is_admin !== "boolean") {
    throw invalidResponse("account summary is missing is_admin");
  }
  if (!isNonNegSafeInt(balance_minor)) {
    throw invalidResponse("account summary is missing balance_minor");
  }
  if (!isNonNegSafeInt(traffic_limit_bytes)) {
    throw invalidResponse("account summary is missing traffic_limit_bytes");
  }
  if (!isNonNegSafeInt(traffic_used_bytes)) {
    throw invalidResponse("account summary is missing traffic_used_bytes");
  }
  if (expires_at !== null && typeof expires_at !== "string") {
    throw invalidResponse("account summary is missing expires_at");
  }
  return {
    id,
    email,
    status,
    is_admin,
    balance_minor,
    traffic_limit_bytes,
    traffic_used_bytes,
    expires_at,
  } as unknown as AccountSummary;
}

function requireSubscriptionLinkData(data: unknown): SubscriptionLink {
  if (!isRecord(data)) {
    throw invalidResponse("subscription link is not an object");
  }
  const { token, subscription_url } = data;
  if (typeof token !== "string" || token.length === 0) {
    throw invalidResponse("subscription link is missing token");
  }
  if (typeof subscription_url !== "string" || subscription_url.length === 0) {
    throw invalidResponse("subscription link is missing subscription_url");
  }
  safeSubscriptionUrl(subscription_url);
  return { token, subscription_url };
}

function requireTrafficLogData(data: unknown): TrafficLogEntry[] {
  if (!Array.isArray(data)) {
    throw invalidResponse("traffic log is not an array");
  }
  return data.map((item) => {
    if (!isRecord(item)) {
      throw invalidResponse("traffic log entry is not an object");
    }
    const { u, d, record_at, server_rate } = item;
    if (
      !isNonNegSafeInt(u) ||
      !isNonNegSafeInt(d) ||
      !isNonNegSafeInt(record_at)
    ) {
      throw invalidResponse("traffic log entry has an invalid number");
    }
    if (typeof server_rate !== "string") {
      throw invalidResponse("traffic log entry is missing server_rate");
    }
    return { u, d, record_at, server_rate } as unknown as TrafficLogEntry;
  });
}

/** GET /user/getSubscribe 成功信封 data；字段显式挑选，缺失即拒绝（不填默认值冒充成功）。 */
function requireDashboardSubscriptionData(data: unknown): DashboardSubscription {
  if (!isRecord(data)) {
    throw invalidResponse("subscription is not an object");
  }
  const {
    plan_id,
    token,
    expired_at,
    u,
    d,
    transfer_enable,
    email,
    uuid,
    device_limit,
    speed_limit,
    next_reset_at,
    plan,
    subscribe_url,
    reset_day,
  } = data;
  if (plan_id !== null && !isNonNegSafeInt(plan_id)) {
    throw invalidResponse("subscription is missing plan_id");
  }
  if (typeof token !== "string" || token.length === 0) {
    throw invalidResponse("subscription is missing token");
  }
  if (expired_at !== null && !isNonNegSafeInt(expired_at)) {
    throw invalidResponse("subscription is missing expired_at");
  }
  if (!isNonNegSafeInt(u) || !isNonNegSafeInt(d) || !isNonNegSafeInt(transfer_enable)) {
    throw invalidResponse("subscription has an invalid traffic number");
  }
  if (typeof email !== "string") {
    throw invalidResponse("subscription is missing email");
  }
  if (uuid !== null && typeof uuid !== "string") {
    throw invalidResponse("subscription is missing uuid");
  }
  if (device_limit !== null && !isNonNegSafeInt(device_limit)) {
    throw invalidResponse("subscription is missing device_limit");
  }
  // 非 null 时后端保证是正的有限 Mbps（<=0 后端报 null），故正数且有限才算合法。
  if (speed_limit !== null && !(isFiniteNumber(speed_limit) && speed_limit > 0)) {
    throw invalidResponse("subscription is missing speed_limit");
  }
  if (next_reset_at !== null && !isNonNegSafeInt(next_reset_at)) {
    throw invalidResponse("subscription is missing next_reset_at");
  }
  let pickedPlan: DashboardSubscriptionPlan | null = null;
  if (plan === null) {
    pickedPlan = null;
  } else if (!isRecord(plan) || typeof plan.name !== "string") {
    throw invalidResponse("subscription plan is missing name");
  } else {
    // 显式挑选：plan 其余字段（group_id/tags/content/价格等）一律不透传。
    pickedPlan = { name: plan.name };
  }
  if (typeof subscribe_url !== "string" || subscribe_url.length === 0) {
    throw invalidResponse("subscription is missing subscribe_url");
  }
  safeSubscriptionUrl(subscribe_url);
  if (reset_day !== null && !isNonNegSafeInt(reset_day)) {
    throw invalidResponse("subscription is missing reset_day");
  }
  return {
    plan_id,
    token,
    expired_at,
    u,
    d,
    transfer_enable,
    email,
    uuid,
    device_limit,
    speed_limit,
    next_reset_at,
    plan: pickedPlan,
    subscribe_url,
    reset_day,
  } as unknown as DashboardSubscription;
}

/** GET /user/getStat 成功信封 data：三元素非负安全整数 tuple。 */
function requireDashboardStatData(data: unknown): DashboardStat {
  if (
    !Array.isArray(data) ||
    data.length !== 3 ||
    !data.every(isNonNegSafeInt)
  ) {
    throw invalidResponse("dashboard stat is not a tuple of three counts");
  }
  return data as unknown as DashboardStat;
}

/** GET /user/server/fetch 成功信封 data：仅九项可见字段的节点数组。 */
function requireServersData(data: unknown): DashboardServer[] {
  if (!Array.isArray(data)) {
    throw invalidResponse("servers is not an array");
  }
  return data.map((item) => {
    if (!isRecord(item)) {
      throw invalidResponse("server item is not an object");
    }
    const { id, type, version, name, rate, tags, is_online, last_check_at, cache_key } = item;
    if (!isNonNegSafeInt(id)) {
      throw invalidResponse("server item is missing id");
    }
    if (typeof type !== "string" || type.length === 0) {
      throw invalidResponse("server item is missing type");
    }
    if (version !== null && !isFiniteNumber(version)) {
      throw invalidResponse("server item is missing version");
    }
    if (typeof name !== "string") {
      throw invalidResponse("server item is missing name");
    }
    // rate 按后端真实形态验证：有限正数（整数或小数），字符串形态一律拒绝。
    if (typeof rate !== "number" || !Number.isFinite(rate) || rate <= 0) {
      throw invalidResponse("server item has an invalid rate");
    }
    if (!Array.isArray(tags) || !tags.every((tag) => typeof tag === "string")) {
      throw invalidResponse("server item has invalid tags");
    }
    if (is_online !== 0 && is_online !== 1 && is_online !== 2) {
      throw invalidResponse("server item has an invalid is_online");
    }
    if (last_check_at !== null && !isNonNegSafeInt(last_check_at)) {
      throw invalidResponse("server item is missing last_check_at");
    }
    if (typeof cache_key !== "string" || cache_key.length === 0) {
      throw invalidResponse("server item is missing cache_key");
    }
    return {
      id,
      type,
      version,
      name,
      rate,
      tags,
      is_online,
      last_check_at,
      cache_key,
    } as unknown as DashboardServer;
  });
}

/** 套餐价格字段（legacy 周期名 → 整数分），与后端 xboard_plan_resource 逐一对应。 */
const PLAN_PRICE_KEYS = [
  "month_price",
  "quarter_price",
  "half_year_price",
  "year_price",
  "two_year_price",
  "three_year_price",
  "onetime_price",
  "reset_price",
] as const;

/** GET /user/plan/fetch 成功信封 data 中单个套餐：显式挑选字段，缺失/类型错即拒绝。 */
function requirePlanData(data: unknown): Plan {
  if (!isRecord(data)) {
    throw invalidResponse("plan is not an object");
  }
  const {
    id,
    name,
    tags,
    content,
    capacity_limit,
    transfer_enable,
    speed_limit,
    device_limit,
    reset_traffic_method,
    sort,
    created_at,
    updated_at,
  } = data;
  if (!isSafeInt(id) || id < 1) {
    throw invalidResponse("plan is missing id");
  }
  if (typeof name !== "string") {
    throw invalidResponse("plan is missing name");
  }
  if (!Array.isArray(tags) || !tags.every((tag) => typeof tag === "string")) {
    throw invalidResponse("plan has invalid tags");
  }
  if (typeof content !== "string") {
    throw invalidResponse("plan is missing content");
  }
  if (capacity_limit !== null && !isNonNegSafeInt(capacity_limit)) {
    throw invalidResponse("plan has an invalid capacity_limit");
  }
  if (!isNonNegSafeInt(transfer_enable)) {
    throw invalidResponse("plan is missing transfer_enable");
  }
  if (speed_limit !== null && !(isFiniteNumber(speed_limit) && speed_limit > 0)) {
    throw invalidResponse("plan has an invalid speed_limit");
  }
  if (device_limit !== null && !isNonNegSafeInt(device_limit)) {
    throw invalidResponse("plan has an invalid device_limit");
  }
  if (
    typeof data.show !== "boolean" ||
    typeof data.sell !== "boolean" ||
    typeof data.renew !== "boolean"
  ) {
    throw invalidResponse("plan is missing a sell flag");
  }
  if (reset_traffic_method !== null && !isNonNegSafeInt(reset_traffic_method)) {
    throw invalidResponse("plan has an invalid reset_traffic_method");
  }
  if (!isSafeInt(sort)) {
    throw invalidResponse("plan is missing sort");
  }
  if (!isNonNegSafeInt(created_at) || !isNonNegSafeInt(updated_at)) {
    throw invalidResponse("plan has an invalid timestamp");
  }
  const picked: Record<string, unknown> = {
    id,
    name,
    tags,
    content,
    capacity_limit,
    transfer_enable,
    speed_limit,
    device_limit,
    show: data.show,
    sell: data.sell,
    renew: data.renew,
    reset_traffic_method,
    sort,
    created_at,
    updated_at,
  };
  // 八个周期价格逐一显式挑选：后端总是补齐键（无价格时为 null），缺失/类型错即拒绝。
  for (const key of PLAN_PRICE_KEYS) {
    const value = data[key];
    if (value !== null && !isNonNegSafeInt(value)) {
      throw invalidResponse(`plan has an invalid ${key}`);
    }
    picked[key] = value;
  }
  return picked as unknown as Plan;
}

/** GET /user/plan/fetch 成功信封 data：套餐数组。 */
function requirePlanListData(data: unknown): Plan[] {
  if (!Array.isArray(data)) {
    throw invalidResponse("plans is not an array");
  }
  return data.map(requirePlanData);
}

/** 订单金额字段（整数分）。 */
const ORDER_MINOR_KEYS = [
  "total_amount",
  "discount_amount",
  "surplus_amount",
  "refund_amount",
  "balance_amount",
] as const;

/** GET /user/order/fetch|detail 成功信封 data 中单个订单：显式挑选字段，缺失/类型错即拒绝。 */
function requireOrderData(data: unknown): Order {
  if (!isRecord(data)) {
    throw invalidResponse("order is not an object");
  }
  const {
    id,
    plan_id,
    coupon_id,
    type,
    period,
    trade_no,
    callback_no,
    status,
    paid_at,
    created_at,
    updated_at,
    plan,
    invite_user_id,
    commission_status,
    commission_balance,
    actual_commission_balance,
  } = data;
  if (!isNonNegSafeInt(id)) {
    throw invalidResponse("order is missing id");
  }
  if (plan_id !== null && !isNonNegSafeInt(plan_id)) {
    throw invalidResponse("order has an invalid plan_id");
  }
  if (coupon_id !== null && !isNonNegSafeInt(coupon_id)) {
    throw invalidResponse("order has an invalid coupon_id");
  }
  if (!isSafeInt(type)) {
    throw invalidResponse("order is missing type");
  }
  if (typeof period !== "string" || period.length === 0) {
    throw invalidResponse("order is missing period");
  }
  if (typeof trade_no !== "string" || trade_no.length === 0) {
    throw invalidResponse("order is missing trade_no");
  }
  if (callback_no !== null && typeof callback_no !== "string") {
    throw invalidResponse("order has an invalid callback_no");
  }
  for (const key of ORDER_MINOR_KEYS) {
    if (!isNonNegSafeInt(data[key])) {
      throw invalidResponse(`order has an invalid ${key}`);
    }
  }
  if (!isSafeInt(status) || status < 0 || status > 4) {
    throw invalidResponse("order has an invalid status");
  }
  if (paid_at !== null && !isNonNegSafeInt(paid_at)) {
    throw invalidResponse("order has an invalid paid_at");
  }
  if (!isNonNegSafeInt(created_at) || !isNonNegSafeInt(updated_at)) {
    throw invalidResponse("order has an invalid timestamp");
  }
  if (invite_user_id !== null && !isNonNegSafeInt(invite_user_id)) {
    throw invalidResponse("order has an invalid invite_user_id");
  }
  if (!isSafeInt(commission_status)) {
    throw invalidResponse("order has an invalid commission_status");
  }
  if (!isNonNegSafeInt(commission_balance) || !isNonNegSafeInt(actual_commission_balance)) {
    throw invalidResponse("order has an invalid commission balance");
  }
  return {
    id,
    plan_id,
    coupon_id,
    type,
    period,
    trade_no,
    callback_no,
    total_amount: data.total_amount,
    discount_amount: data.discount_amount,
    surplus_amount: data.surplus_amount,
    refund_amount: data.refund_amount,
    balance_amount: data.balance_amount,
    status,
    paid_at,
    created_at,
    updated_at,
    plan: plan === null ? null : requirePlanData(plan),
    invite_user_id,
    commission_status,
    commission_balance,
    actual_commission_balance,
  } as unknown as Order;
}

/** GET /user/order/fetch 成功信封 data：订单数组。 */
function requireOrdersData(data: unknown): Order[] {
  if (!Array.isArray(data)) {
    throw invalidResponse("orders is not an array");
  }
  return data.map(requireOrderData);
}

/** POST /user/order/save 成功信封 data：trade_no 字符串。 */
function requireTradeNoData(data: unknown): string {
  if (typeof data !== "string" || data.length === 0) {
    throw invalidResponse("expected a trade_no string");
  }
  return data;
}

/** GET /user/order/check 成功信封 data：状态整数 0..4。 */
function requireCheckStatusData(data: unknown): number {
  if (!isSafeInt(data) || data < 0 || data > 4) {
    throw invalidResponse("check status must be an integer in 0..4");
  }
  return data;
}

/** GET /user/order/getPaymentMethod 成功信封 data：支付方式数组。 */
function requirePaymentMethodsData(data: unknown): PaymentMethod[] {
  if (!Array.isArray(data)) {
    throw invalidResponse("payment methods is not an array");
  }
  return data.map((item) => {
    if (!isRecord(item)) {
      throw invalidResponse("payment method is not an object");
    }
    const { id, name, payment, icon, handling_fee_fixed, handling_fee_percent } = item;
    if (!isNonNegSafeInt(id)) {
      throw invalidResponse("payment method is missing id");
    }
    if (typeof name !== "string" || name.length === 0) {
      throw invalidResponse("payment method is missing name");
    }
    if (typeof payment !== "string" || payment.length === 0) {
      throw invalidResponse("payment method is missing payment");
    }
    if (icon !== null && typeof icon !== "string") {
      throw invalidResponse("payment method has an invalid icon");
    }
    if (!isNonNegSafeInt(handling_fee_fixed)) {
      throw invalidResponse("payment method has an invalid handling_fee_fixed");
    }
    if (
      typeof handling_fee_percent !== "number" ||
      !Number.isFinite(handling_fee_percent) ||
      handling_fee_percent < 0
    ) {
      throw invalidResponse("payment method has an invalid handling_fee_percent");
    }
    return { id, name, payment, icon, handling_fee_fixed, handling_fee_percent } as unknown as PaymentMethod;
  });
}

/**
 * POST /user/order/checkout 裸 JSON（无成功信封）校验：{ type, data }。
 * data 为纯数据字符串或 true，仅透出校验后的原始值，不外联/不跳转。
 */
function requireCheckoutData(payload: unknown): CheckoutResult {
  if (!isRecord(payload)) {
    throw invalidResponse("checkout is not an object");
  }
  const { type, data } = payload;
  if (!isSafeInt(type)) {
    throw invalidResponse("checkout is missing type");
  }
  if (typeof data !== "string" && data !== true) {
    throw invalidResponse("checkout data must be a string or true");
  }
  return { type, data };
}

/** POST /user/coupon/check 成功信封 data 中单个优惠券：显式挑选字段，缺失/类型错即拒绝。 */
function requireCouponData(data: unknown): Coupon {
  if (!isRecord(data)) {
    throw invalidResponse("coupon is not an object");
  }
  const {
    name,
    code,
    type,
    value,
    show,
    limit_use,
    limit_use_with_user,
    limit_plan_ids,
    limit_period,
    started_at,
    ended_at,
  } = data;
  if (typeof name !== "string") {
    throw invalidResponse("coupon is missing name");
  }
  if (typeof code !== "string" || code.length === 0) {
    throw invalidResponse("coupon is missing code");
  }
  if (type !== 1 && type !== 2) {
    throw invalidResponse("coupon has an invalid type");
  }
  if (!isNonNegSafeInt(value)) {
    throw invalidResponse("coupon has an invalid value");
  }
  if (typeof show !== "boolean") {
    throw invalidResponse("coupon is missing show");
  }
  if (limit_use !== null && !isNonNegSafeInt(limit_use)) {
    throw invalidResponse("coupon has an invalid limit_use");
  }
  if (limit_use_with_user !== null && !isNonNegSafeInt(limit_use_with_user)) {
    throw invalidResponse("coupon has an invalid limit_use_with_user");
  }
  const stringListOrNull = (value: unknown): boolean =>
    value === null ||
    (Array.isArray(value) && value.every((item) => typeof item === "string" && item.length > 0));
  if (!stringListOrNull(limit_plan_ids)) {
    throw invalidResponse("coupon has invalid limit_plan_ids");
  }
  if (!stringListOrNull(limit_period)) {
    throw invalidResponse("coupon has invalid limit_period");
  }
  if (started_at !== null && !isNonNegSafeInt(started_at)) {
    throw invalidResponse("coupon has an invalid started_at");
  }
  if (ended_at !== null && !isNonNegSafeInt(ended_at)) {
    throw invalidResponse("coupon has an invalid ended_at");
  }
  return { name, code, type, value, show, limit_use, limit_use_with_user, limit_plan_ids, limit_period, started_at, ended_at } as unknown as Coupon;
}

/** checkCoupon 参数校验：code 必填、plan_id/period 可选；非法入参在请求前以 INVALID_PARAMS 拒绝。 */
function requireCheckCouponParams(params: CheckCouponParams): Record<string, unknown> {
  if (!isRecord(params)) {
    throw invalidParams("checkCoupon params must be an object");
  }
  const { code, plan_id, period } = params;
  if (typeof code !== "string" || code.trim() === "") {
    throw invalidParams("code must be a non-empty string");
  }
  const body: Record<string, unknown> = { code };
  if (plan_id !== undefined) {
    if (!isSafeInt(plan_id) || plan_id < 1) {
      throw invalidParams("plan_id must be a positive integer");
    }
    body.plan_id = plan_id;
  }
  if (period !== undefined) {
    if (typeof period !== "string" || period.trim() === "") {
      throw invalidParams("period must be a non-empty string");
    }
    body.period = period;
  }
  return body;
}

/** createOrder 参数校验：返回安全构造的 body 与额外请求头；非法入参在请求前以 INVALID_PARAMS 拒绝。 */
function requireCreateOrderParams(params: CreateOrderParams): {
  body: Record<string, unknown>;
  headers: Record<string, string>;
} {
  if (!isRecord(params)) {
    throw invalidParams("createOrder params must be an object");
  }
  const { plan_id, period, coupon_code, idempotencyKey } = params;
  if (!isSafeInt(plan_id) || plan_id < 1) {
    throw invalidParams("plan_id must be a positive integer");
  }
  if (typeof period !== "string" || period.trim() === "") {
    throw invalidParams("period must be a non-empty string");
  }
  const body: Record<string, unknown> = { plan_id, period };
  if (coupon_code !== undefined) {
    if (typeof coupon_code !== "string" || coupon_code.trim() === "") {
      throw invalidParams("coupon_code must be a non-empty string");
    }
    body.coupon_code = coupon_code;
  }
  const headers: Record<string, string> = {};
  if (idempotencyKey !== undefined) {
    if (typeof idempotencyKey !== "string" || idempotencyKey.trim() === "") {
      throw invalidParams("idempotencyKey must be a non-empty string");
    }
    if (INVALID_HEADER_CHARS_RE.test(idempotencyKey)) {
      throw invalidParams("idempotencyKey must not contain control characters");
    }
    headers["idempotency-key"] = idempotencyKey;
  }
  return { body, headers };
}

/** checkout 参数校验：trade_no 必填、method 可选正整数；非法入参在请求前以 INVALID_PARAMS 拒绝。 */
function requireCheckoutParams(params: CheckoutParams): Record<string, unknown> {
  if (!isRecord(params)) {
    throw invalidParams("checkout params must be an object");
  }
  const { trade_no, method } = params;
  const body: Record<string, unknown> = {
    trade_no: requireTradeNoParam(trade_no, "trade_no"),
  };
  if (method !== undefined) {
    if (!isSafeInt(method) || method < 1) {
      throw invalidParams("method must be a positive integer");
    }
    body.method = method;
  }
  return body;
}

/** GET /user/notice/fetch 裸 JSON 中的单条公告；content 为纯数据字符串，不做 HTML 解析/转义。 */
function requireNoticeData(item: unknown): Notice {
  if (!isRecord(item)) {
    throw invalidResponse("notice is not an object");
  }
  const { id, title, content, show, img_url, tags, sort, created_at, updated_at } = item;
  if (!isNonNegSafeInt(id)) {
    throw invalidResponse("notice is missing id");
  }
  if (typeof title !== "string") {
    throw invalidResponse("notice is missing title");
  }
  if (typeof content !== "string") {
    throw invalidResponse("notice is missing content");
  }
  if (typeof show !== "boolean") {
    throw invalidResponse("notice is missing show");
  }
  if (img_url !== null && typeof img_url !== "string") {
    throw invalidResponse("notice is missing img_url");
  }
  if (!Array.isArray(tags) || !tags.every((tag) => typeof tag === "string")) {
    throw invalidResponse("notice has invalid tags");
  }
  if (!isSafeInt(sort)) {
    throw invalidResponse("notice is missing sort");
  }
  if (!isNonNegSafeInt(created_at) || !isNonNegSafeInt(updated_at)) {
    throw invalidResponse("notice has an invalid timestamp");
  }
  return {
    id,
    title,
    content,
    show,
    img_url,
    tags,
    sort,
    created_at,
    updated_at,
  } as unknown as Notice;
}

/** GET /user/notice/fetch 裸 JSON（无成功信封）校验：{ data, total }。 */
function requireNoticeListData(payload: unknown): NoticeList {
  if (!isRecord(payload)) {
    throw invalidResponse("notice list is not an object");
  }
  const { data, total } = payload;
  if (!Array.isArray(data)) {
    throw invalidResponse("notice list is missing data");
  }
  if (!isNonNegSafeInt(total)) {
    throw invalidResponse("notice list is missing total");
  }
  return { data: data.map(requireNoticeData), total } as unknown as NoticeList;
}

function requireLogoutData(data: unknown): true {
  if (!isRecord(data) || data.revoked !== true) {
    throw invalidResponse("logout data is not revoked");
  }
  return true;
}


// ---- 用户端扩展页（知识库/工单/邀请/礼品卡/个人中心）的有界解析器 ----
const MAX_TEXT = 200_000;
function str(value: unknown, label: string, max = MAX_TEXT): string {
  if (typeof value !== "string" || value.length > max) {
    throw invalidResponse(`${label} must be a string`);
  }
  return value;
}
function strOrNull(value: unknown, label: string): string | null {
  return value === null || value === undefined ? null : str(value, label);
}
function nonNeg(value: unknown, label: string): number {
  if (!isNonNegSafeInt(value)) {
    throw invalidResponse(`${label} must be a non-negative integer`);
  }
  return value as number;
}
function int(value: unknown, label: string): number {
  if (!isSafeInt(value)) {
    throw invalidResponse(`${label} must be an integer`);
  }
  return value;
}
function arr(value: unknown, label: string, max = 1000): unknown[] {
  if (!Array.isArray(value) || value.length > max) {
    throw invalidResponse(`${label} must be a bounded array`);
  }
  return value;
}
function rec(value: unknown, label: string): Record<string, unknown> {
  if (!isRecord(value)) {
    throw invalidResponse(`${label} must be an object`);
  }
  return value;
}
function positiveId(value: unknown, label: string): number {
  if (!isSafeInt(value) || value < 1) {
    throw invalidParams(`${label} must be a positive integer`);
  }
  return value;
}
function nonEmptyParam(value: unknown, label: string, max: number): string {
  if (typeof value !== "string" || value.trim() === "" || value.length > max) {
    throw invalidParams(`${label} must be a non-empty string up to ${max} chars`);
  }
  return value.trim();
}

function requireKnowledgeArticle(value: unknown): KnowledgeArticle {
  const item = rec(value, "article");
  const article: KnowledgeArticle = {
    id: nonNeg(item.id, "article.id"),
    category: str(item.category, "article.category", 1000),
    title: str(item.title, "article.title", 1000),
    updated_at: nonNeg(item.updated_at, "article.updated_at"),
  };
  if (item.body !== undefined) article.body = str(item.body, "article.body");
  return article;
}
function requireKnowledgeGroups(data: unknown): KnowledgeGroups {
  const groups = rec(data, "knowledge");
  const out: KnowledgeGroups = {};
  for (const [category, items] of Object.entries(groups)) {
    out[category] = arr(items, "knowledge group").map(requireKnowledgeArticle);
  }
  return out;
}
function requireStringList(data: unknown): string[] {
  return arr(data, "list").map((item) => str(item, "list item", 1000));
}
function requireTicketMessage(value: unknown): TicketMessage {
  const item = rec(value, "ticket message");
  if (typeof item.is_me !== "boolean") throw invalidResponse("ticket message is missing is_me");
  return {
    id: nonNeg(item.id, "message.id"),
    ticket_id: nonNeg(item.ticket_id, "message.ticket_id"),
    is_me: item.is_me,
    message: str(item.message, "message.message"),
    created_at: nonNeg(item.created_at, "message.created_at"),
    updated_at: nonNeg(item.updated_at, "message.updated_at"),
  };
}
function requireTicket(value: unknown): Ticket {
  const item = rec(value, "ticket");
  return {
    id: nonNeg(item.id, "ticket.id"),
    level: nonNeg(item.level, "ticket.level"),
    reply_status: nonNeg(item.reply_status, "ticket.reply_status"),
    status: nonNeg(item.status, "ticket.status"),
    subject: str(item.subject, "ticket.subject", 1000),
    created_at: nonNeg(item.created_at, "ticket.created_at"),
    updated_at: nonNeg(item.updated_at, "ticket.updated_at"),
    message: item.message === null || item.message === undefined ? null : arr(item.message, "ticket.message").map(requireTicketMessage),
  };
}
function requireInviteOverview(data: unknown): InviteOverview {
  const item = rec(data, "invite");
  const stat = arr(item.stat, "invite.stat", 5);
  if (stat.length !== 5) throw invalidResponse("invite.stat must have five numbers");
  return {
    codes: arr(item.codes, "invite.codes").map((value) => {
      const code = rec(value, "invite code");
      return {
        code: str(code.code, "invite.code", 64),
        pv: nonNeg(code.pv, "invite.pv"),
        status: nonNeg(code.status, "invite.status"),
        created_at: nonNeg(code.created_at, "invite.created_at"),
      };
    }),
    stat: stat.map((value, index) => int(value, `invite.stat[${index}]`)) as InviteOverview["stat"],
  };
}
function requireCommissionLogs(payload: unknown): Paged<CommissionLog> {
  const item = rec(payload, "invite details");
  return {
    total: nonNeg(item.total, "invite details total"),
    data: arr(item.data, "invite details data").map((value) => {
      const log = rec(value, "commission log");
      return {
        id: nonNeg(log.id, "log.id"),
        order_amount: int(log.order_amount, "log.order_amount"),
        trade_no: str(log.trade_no, "log.trade_no", 128),
        get_amount: int(log.get_amount, "log.get_amount"),
        created_at: nonNeg(log.created_at, "log.created_at"),
      };
    }),
  };
}
function requireUserCommConfig(data: unknown): UserCommConfig {
  const item = rec(data, "comm config");
  return {
    is_telegram: nonNeg(item.is_telegram, "is_telegram"),
    telegram_discuss_link: strOrNull(item.telegram_discuss_link, "telegram_discuss_link"),
    stripe_pk: strOrNull(item.stripe_pk, "stripe_pk"),
    withdraw_methods: arr(item.withdraw_methods, "withdraw_methods", 50).map((m) => str(m, "withdraw method", 64)),
    withdraw_close: nonNeg(item.withdraw_close, "withdraw_close"),
    currency: str(item.currency, "currency", 16),
    currency_symbol: str(item.currency_symbol, "currency_symbol", 16),
    commission_distribution_enable: nonNeg(item.commission_distribution_enable, "commission_distribution_enable"),
    commission_withdraw_limit: item.commission_withdraw_limit === undefined ? 100 : nonNeg(item.commission_withdraw_limit, "commission_withdraw_limit"),
  };
}
function requireGiftCardCheck(data: unknown): GiftCardCheck {
  const item = rec(data, "gift card check");
  const info = rec(item.code_info, "code_info");
  const template = rec(info.template, "code_info.template");
  if (typeof item.can_redeem !== "boolean") throw invalidResponse("gift card check is missing can_redeem");
  return {
    can_redeem: item.can_redeem,
    reason: strOrNull(item.reason, "reason"),
    template_name: str(template.name, "template.name", 1000),
    type_name: str(template.type_name, "template.type_name", 100),
    reward_preview: isRecord(item.reward_preview) ? item.reward_preview : {},
  };
}
function requireGiftCardRedeem(data: unknown): GiftCardRedeemResult {
  const item = rec(data, "gift card redeem");
  return {
    message: str(item.message, "redeem.message", 1000),
    template_name: str(item.template_name, "redeem.template_name", 1000),
    rewards: rec(item.rewards, "redeem.rewards"),
  };
}
function requireGiftCardHistory(payload: unknown): Paged<GiftCardUsage> {
  const item = rec(payload, "gift card history");
  const pagination = rec(item.pagination, "pagination");
  return {
    total: nonNeg(pagination.total, "pagination.total"),
    data: arr(item.data, "history").map((value) => {
      const usage = rec(value, "usage");
      return {
        id: nonNeg(usage.id, "usage.id"),
        code: str(usage.code, "usage.code", 128),
        template_name: str(usage.template_name, "usage.template_name", 1000),
        template_type_name: str(usage.template_type_name, "usage.template_type_name", 100),
        rewards_given: isRecord(usage.rewards_given) ? usage.rewards_given : {},
        created_at: nonNeg(usage.created_at, "usage.created_at"),
      };
    }),
  };
}
function requireActiveSessions(data: unknown): ActiveSession[] {
  return arr(data, "sessions").map((value) => {
    const item = rec(value, "session");
    if (typeof item.current !== "boolean") throw invalidResponse("session is missing current");
    return {
      id: str(item.id, "session.id", 64),
      ip: strOrNull(item.ip, "session.ip"),
      user_agent: str(item.user_agent, "session.user_agent", 2048),
      current: item.current,
      created_at: nonNeg(item.created_at, "session.created_at"),
      expires_at: nonNeg(item.expires_at, "session.expires_at"),
    };
  });
}
function requireChangedData(payload: unknown): true {
  if (!isRecord(payload) || payload.changed !== true) {
    throw invalidResponse("password change was not confirmed");
  }
  return true;
}
function requireUrlData(data: unknown): string {
  return safeSubscriptionUrl(str(data, "url", 4096));
}
function requireBotInfo(data: unknown): { username: string } {
  const item = rec(data, "bot info");
  return { username: str(item.username, "bot username", 64) };
}

/**
 * 创建账户 API 客户端。
 * 默认 baseUrl "/api/v1"、默认超时 12 秒，全部请求走 fetch，无自动重试。
 */
export function createAccountApi(options: AccountApiOptions = {}): AccountApi {
  const baseUrl = normalizeBaseUrl(options.baseUrl);
  const timeoutMs =
    typeof options.timeoutMs === "number" && options.timeoutMs > 0
      ? options.timeoutMs
      : DEFAULT_TIMEOUT_MS;
  const fetchImpl = options.fetchImpl ?? globalThis.fetch;
  if (typeof fetchImpl !== "function") {
    throw new AccountApiError("No fetch implementation available", {
      code: "NO_FETCH",
    });
  }
  const getAuthData = options.getAuthData;

  const post = async <T>(
    path: string,
    params: Record<string, unknown>,
    validate: (data: unknown) => T,
  ): Promise<T> => {
    const secrets = collectSecrets(params);
    const { status, payload } = await request(
      fetchImpl,
      baseUrl,
      "POST",
      path,
      params,
      timeoutMs,
    );
    if (status < 200 || status >= 300) {
      throwForHttpError(status, payload, secrets);
    }
    return validate(requireSuccessData(payload));
  };

  /**
   * 鉴权请求：每次读取一次 Authorization 值，只打固定端点；请求不带任意 URL 参数。
   * 错误保持 status，脱敏含完整鉴权头及其 token，不暴露错误体/error 字段。
   */
  const auth = async <T>(
    method: "GET" | "POST",
    path: string,
    envelope: boolean,
    validate: (data: unknown) => T,
  ): Promise<T> => {
    const authValue = readAuthHeader(getAuthData);
    const { status, payload } = await request(
      fetchImpl,
      baseUrl,
      method,
      path,
      undefined,
      timeoutMs,
      authValue,
    );
    if (status < 200 || status >= 300) {
      throwForHttpError(status, payload, authSecrets(authValue));
    }
    return validate(envelope ? requireSuccessData(payload) : payload);
  };

  /**
   * 鉴权请求（交易端点扩展）：与 auth 同规则每次读取一次 Authorization 值，
   * 另支持已编码的固定 query 路径、JSON body 与额外请求头（如 idempotency-key）。
   * 路径由本包固定构造（值经 encodeURIComponent），调用方无法传入任意 URL。
   */
  const authed = async <T>(
    method: "GET" | "POST",
    path: string,
    options: {
      body?: Record<string, unknown>;
      headers?: Record<string, string>;
      envelope: boolean;
    },
    validate: (data: unknown) => T,
  ): Promise<T> => {
    const authValue = readAuthHeader(getAuthData);
    const { status, payload } = await request(
      fetchImpl,
      baseUrl,
      method,
      path,
      options.body,
      timeoutMs,
      authValue,
      options.headers,
    );
    if (status < 200 || status >= 300) {
      throwForHttpError(status, payload, authSecrets(authValue));
    }
    return validate(options.envelope ? requireSuccessData(payload) : payload);
  };

  return {
    async getGuestConfig(): Promise<GuestConfig> {
      const { status, payload } = await request(
        fetchImpl,
        baseUrl,
        "GET",
        "/guest/comm/config",
        undefined,
        timeoutMs,
      );
      if (status < 200 || status >= 300) {
        throwForHttpError(status, payload, []);
      }
      return requireGuestConfigData(requireSuccessData(payload));
    },
    login: (params) => post("/passport/auth/login", { ...params }, requireSessionData),
    register: (params) => post("/passport/auth/register", { ...params }, requireSessionData),
    resetPassword: (params) => post("/passport/auth/forget", { ...params }, requireTrueData),
    sendEmailVerify: (params) =>
      post("/passport/comm/sendEmailVerify", { ...params }, requireTrueData),
    getUserInfo: () => auth("GET", "/user/info", true, requireUserInfoData),
    getAccountSummary: () =>
      auth("GET", "/auth/me", false, requireAccountSummaryData),
    getSubscriptionLink: () =>
      auth("GET", "/user/subscription/link", false, requireSubscriptionLinkData),
    getTrafficLog: () =>
      auth("GET", "/user/stat/getTrafficLog", true, requireTrafficLogData),
    getDashboardSubscription: () =>
      auth("GET", "/user/getSubscribe", true, requireDashboardSubscriptionData),
    getDashboardStat: () =>
      auth("GET", "/user/getStat", true, requireDashboardStatData),
    getNotices: () =>
      auth("GET", "/user/notice/fetch", false, requireNoticeListData),
    getServers: () =>
      auth("GET", "/user/server/fetch", true, requireServersData),
    getPlans: async (id?: number): Promise<Plan | Plan[]> => {
      if (id !== undefined) {
        if (!isSafeInt(id) || id < 1) {
          throw invalidParams("plan id must be a positive integer");
        }
        return authed(
          "GET",
          `/user/plan/fetch?id=${encodeURIComponent(String(id))}`,
          { envelope: true },
          requirePlanData,
        );
      }
      return authed("GET", "/user/plan/fetch", { envelope: true }, requirePlanListData);
    },
    createOrder: (params) => {
      const prepared = requireCreateOrderParams(params);
      return authed(
        "POST",
        "/user/order/save",
        { body: prepared.body, headers: prepared.headers, envelope: true },
        requireTradeNoData,
      );
    },
    getOrders: (status) => {
      if (status !== undefined && (!isSafeInt(status) || status < 0 || status > 3)) {
        throw invalidParams("order status must be an integer in 0..3");
      }
      const query = status === undefined ? "" : `?status=${encodeURIComponent(String(status))}`;
      return authed("GET", `/user/order/fetch${query}`, { envelope: true }, requireOrdersData);
    },
    getOrderDetail: (tradeNo) => {
      const tradeNoValue = requireTradeNoParam(tradeNo, "trade_no");
      return authed(
        "GET",
        `/user/order/detail?trade_no=${encodeURIComponent(tradeNoValue)}`,
        { envelope: true },
        requireOrderData,
      );
    },
    cancelOrder: (tradeNo) => {
      const tradeNoValue = requireTradeNoParam(tradeNo, "trade_no");
      return authed(
        "POST",
        "/user/order/cancel",
        { body: { trade_no: tradeNoValue }, envelope: true },
        requireTrueData,
      );
    },
    checkOrder: (tradeNo) => {
      const tradeNoValue = requireTradeNoParam(tradeNo, "trade_no");
      return authed(
        "GET",
        `/user/order/check?trade_no=${encodeURIComponent(tradeNoValue)}`,
        { envelope: true },
        requireCheckStatusData,
      );
    },
    getPaymentMethods: () =>
      authed("GET", "/user/order/getPaymentMethod", { envelope: true }, requirePaymentMethodsData),
    checkCoupon: (params) => {
      const body = requireCheckCouponParams(params);
      return authed(
        "POST",
        "/user/coupon/check",
        { body, envelope: true },
        requireCouponData,
      );
    },
    checkout: (params) => {
      const body = requireCheckoutParams(params);
      return authed(
        "POST",
        "/user/order/checkout",
        { body, envelope: false },
        requireCheckoutData,
      );
    },
    getKnowledge: async (params = {}) => {
      const query = new URLSearchParams();
      if (params.keyword) query.set("keyword", nonEmptyParam(params.keyword, "keyword", 200));
      if (params.language) query.set("language", nonEmptyParam(params.language, "language", 16));
      const suffix = query.toString() ? `?${query.toString()}` : "";
      return authed("GET", `/user/knowledge/fetch${suffix}`, { envelope: true }, requireKnowledgeGroups);
    },
    getKnowledgeArticle: async (id) =>
      authed("GET", `/user/knowledge/fetch?id=${positiveId(id, "id")}`, { envelope: true }, requireKnowledgeArticle),
    getKnowledgeCategories: async () =>
      authed("GET", "/user/knowledge/getCategory", { envelope: true }, requireStringList),
    getTickets: async () =>
      authed("GET", "/user/ticket/fetch", { envelope: true }, (data) => arr(data, "tickets").map(requireTicket)),
    getTicket: async (id) =>
      authed("GET", `/user/ticket/fetch?id=${positiveId(id, "id")}`, { envelope: true }, requireTicket),
    createTicket: async (params) => {
      if (![0, 1, 2].includes(params.level)) throw invalidParams("level must be 0, 1 or 2");
      const body = {
        subject: nonEmptyParam(params.subject, "subject", 160),
        level: params.level,
        message: nonEmptyParam(params.message, "message", 10_000),
      };
      return authed("POST", "/user/ticket/save", { body, envelope: true }, requireTrueData);
    },
    replyTicket: async (id, message) =>
      authed(
        "POST",
        "/user/ticket/reply",
        { body: { id: positiveId(id, "id"), message: nonEmptyParam(message, "message", 10_000) }, envelope: true },
        requireTrueData,
      ),
    closeTicket: async (id) =>
      authed("POST", "/user/ticket/close", { body: { id: positiveId(id, "id") }, envelope: true }, requireTrueData),
    withdrawCommission: async (params) =>
      authed(
        "POST",
        "/user/ticket/withdraw",
        {
          body: {
            withdraw_method: nonEmptyParam(params.withdraw_method, "withdraw_method", 64),
            withdraw_account: nonEmptyParam(params.withdraw_account, "withdraw_account", 200),
          },
          envelope: true,
        },
        requireTrueData,
      ),
    getInvite: async () => authed("GET", "/user/invite/fetch", { envelope: true }, requireInviteOverview),
    generateInviteCode: async () => authed("GET", "/user/invite/save", { envelope: true }, requireTrueData),
    getInviteDetails: async (current, pageSize) =>
      authed(
        "GET",
        `/user/invite/details?current=${positiveId(current, "current")}&page_size=${positiveId(pageSize, "page_size")}`,
        { envelope: false },
        requireCommissionLogs,
      ),
    transferCommission: async (amountMinor, idempotencyKey) => {
      const amount = positiveId(amountMinor, "transfer_amount");
      const headers: Record<string, string> = {};
      if (idempotencyKey !== undefined) {
        if (typeof idempotencyKey !== "string" || idempotencyKey === "" || idempotencyKey.length > 120 || INVALID_HEADER_CHARS_RE.test(idempotencyKey)) {
          throw invalidParams("idempotencyKey is invalid");
        }
        headers["idempotency-key"] = idempotencyKey;
      }
      return authed("POST", "/user/transfer", { body: { transfer_amount: amount }, headers, envelope: true }, requireTrueData);
    },
    getUserCommConfig: async () => authed("GET", "/user/comm/config", { envelope: true }, requireUserCommConfig),
    checkGiftCard: async (code) =>
      authed("POST", "/user/gift-card/check", { body: { code: nonEmptyParam(code, "code", 64) }, envelope: true }, requireGiftCardCheck),
    redeemGiftCard: async (code) =>
      authed("POST", "/user/gift-card/redeem", { body: { code: nonEmptyParam(code, "code", 64) }, envelope: true }, requireGiftCardRedeem),
    getGiftCardHistory: async (page, perPage) =>
      authed(
        "GET",
        `/user/gift-card/history?page=${positiveId(page, "page")}&per_page=${positiveId(perPage, "per_page")}`,
        { envelope: false },
        requireGiftCardHistory,
      ),
    changePassword: async (params) => {
      if (typeof params.old_password !== "string" || params.old_password === "") throw invalidParams("old_password is required");
      if (typeof params.new_password !== "string" || params.new_password.length < 8 || params.new_password.length > 128) {
        throw invalidParams("new_password must be 8-128 characters");
      }
      return authed(
        "POST",
        "/user/changePassword",
        { body: { old_password: params.old_password, new_password: params.new_password }, envelope: false },
        requireChangedData,
      );
    },
    updateRemind: async (params) => {
      const body: Record<string, number> = {};
      for (const key of ["remind_expire", "remind_traffic"] as const) {
        const value = params[key];
        if (value === undefined) continue;
        if (value !== 0 && value !== 1) throw invalidParams(`${key} must be 0 or 1`);
        body[key] = value;
      }
      if (Object.keys(body).length === 0) throw invalidParams("nothing to update");
      return authed("POST", "/user/update", { body, envelope: true }, requireTrueData);
    },
    resetSecurity: async () => authed("GET", "/user/resetSecurity", { envelope: true }, requireUrlData),
    getActiveSessions: async () => authed("GET", "/user/getActiveSession", { envelope: true }, requireActiveSessions),
    removeActiveSession: async (sessionId) =>
      authed(
        "POST",
        "/user/removeActiveSession",
        { body: { session_id: nonEmptyParam(sessionId, "session_id", 64) }, envelope: true },
        requireTrueData,
      ),
    getQuickLoginUrl: async (redirect) =>
      authed(
        "POST",
        "/user/getQuickLoginUrl",
        { body: redirect ? { redirect: nonEmptyParam(redirect, "redirect", 128) } : {}, envelope: true },
        requireUrlData,
      ),
    getTelegramBotInfo: async () => authed("GET", "/user/telegram/getBotInfo", { envelope: true }, requireBotInfo),
    token2Login: async (verify) => {
      const value = nonEmptyParam(verify, "verify", 128);
      const { status, payload } = await request(
        fetchImpl,
        baseUrl,
        "GET",
        `/passport/auth/token2Login?verify=${encodeURIComponent(value)}`,
        undefined,
        timeoutMs,
      );
      if (status < 200 || status >= 300) {
        throwForHttpError(status, payload, [value]);
      }
      if (!isRecord(payload)) throw invalidResponse("token2Login is not an object");
      return requireSessionData(payload.data);
    },
    loginWithMailLink: async (params) => {
      const body: Record<string, unknown> = { email: nonEmptyParam(params.email, "email", 320) };
      if (params.redirect) body.redirect = nonEmptyParam(params.redirect, "redirect", 128);
      return post("/passport/auth/loginWithMailLink", body, requireTrueData);
    },
    logout: () => auth("POST", "/auth/logout", false, requireLogoutData),
  };
}