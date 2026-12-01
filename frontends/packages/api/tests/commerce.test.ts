/**
 * @sevenboard/api 交易（commerce）测试（node:test，标准 API，无需外部测试框架）。
 * 运行方式：node --experimental-strip-types tests/commerce.test.ts
 * 注意：本文件由主 Agent 负责运行；子 Agent 不执行测试。
 *
 * 契约依据（后端 src/native/xboard_orders.rs / xboard_plans.rs / payments.rs / xboard_coupon.rs）：
 * - 成功信封 data：getPlans 无 id 为数组、有 id 为单个对象；createOrder 为 trade_no 字符串；
 *   getOrders/getPaymentMethods 为数组；getOrderDetail 为单个订单；cancelOrder 为 true；
 *   checkOrder 为 0..4 整数；checkout 为裸 { type, data }（无信封）；checkCoupon 为单个优惠券对象
 *   （body 必含 code，plan_id/period 可选，不回传 id/created_at/updated_at/metadata）。
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  createAccountApi,
  AccountApiError,
  type FetchLike,
} from "../src/index.ts";

function jsonResponse(value: unknown, status = 200): Response {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

const hasCode = (code: string) => (error: unknown) =>
  error instanceof AccountApiError && error.code === code;

const AUTH = "Bearer tok-1";

/** GET /user/plan/fetch 成功信封 data 中单套餐（xboard_plan_resource，含不应透传的 group_id/metadata）。 */
const plan = {
  id: 3,
  group_id: null,
  name: "Basic",
  tags: ["popular"],
  content: "1 GB traffic",
  capacity_limit: 100,
  transfer_enable: 10,
  speed_limit: 500,
  device_limit: 3,
  show: true,
  sell: true,
  renew: true,
  reset_traffic_method: 0,
  sort: 1,
  created_at: 1_710_000_000,
  updated_at: 1_710_000_000,
  month_price: 1500,
  quarter_price: 4000,
  half_year_price: 7000,
  year_price: 12000,
  two_year_price: 22000,
  three_year_price: 30000,
  onetime_price: null,
  reset_price: 300,
  metadata: { leak: 1 },
};

/** GET /user/order/fetch|detail 成功信封 data 中单订单（order_resource）。 */
const order = {
  id: 101,
  plan_id: 3,
  coupon_id: null,
  payment_id: null,
  type: 1,
  period: "month_price",
  trade_no: "T202610150001",
  callback_no: null,
  total_amount: 1500,
  handling_amount: null,
  discount_amount: 0,
  surplus_amount: 0,
  refund_amount: 0,
  balance_amount: 0,
  surplus_order_ids: null,
  status: 0,
  paid_at: null,
  created_at: 1_710_000_000,
  updated_at: 1_710_000_000,
  plan,
  invite_user_id: 7,
  commission_status: 0,
  commission_balance: 0,
  actual_commission_balance: 0,
  try_out_plan_id: 0,
  metadata: { leak: 1 },
};

/** GET /user/order/getPaymentMethod 成功信封 data 中单支付方式。 */
const paymentMethod = {
  id: 1,
  name: "支付宝",
  payment: "EPay",
  icon: null,
  handling_fee_fixed: 0,
  handling_fee_percent: 1.25,
  extra: "leak",
};

/** POST /user/coupon/check 成功信封 data 中单优惠券（xboard_coupon_check；后端不回传 id/created_at/updated_at/metadata）。 */
const coupon = {
  name: "新客立减",
  code: "NEW10",
  type: 1,
  value: 1000,
  show: true,
  limit_use: 50,
  limit_use_with_user: 3,
  limit_plan_ids: ["3", "5"],
  limit_period: ["month_price", "year_price"],
  started_at: 1_710_000_000,
  ended_at: 4_102_444_800,
  // 后端不保证以下字段；SDK 一律不透传。
  id: 999,
  created_at: 1_710_000_000,
  updated_at: 1_710_000_000,
  metadata: { leak: 1 },
};

/** 构造记录全部请求的 mock 客户端；respond 可按 url 选择响应。 */
function apiWith(
  respond: (url: string, init: RequestInit) => Response,
  getAuthData: () => string | null | undefined = () => AUTH,
) {
  const calls: Array<{
    url: string;
    method?: string;
    body?: string;
    headers: Record<string, string>;
  }> = [];
  const api = createAccountApi({
    getAuthData,
    fetchImpl: async (input, init = {}) => {
      calls.push({
        url: String(input),
        method: init.method,
        body: typeof init.body === "string" ? init.body : undefined,
        headers: (init.headers ?? {}) as Record<string, string>,
      });
      return respond(String(input), init);
    },
  });
  return { api, calls };
}

/** 联合返回（Plan | Plan[]）窄化辅助：期望数组。 */
function expectArray<T>(value: T | T[]): T[] {
  if (!Array.isArray(value)) {
    throw new Error("expected an array");
  }
  return value;
}

/** 联合返回（Plan | Plan[]）窄化辅助：期望单个对象。 */
function expectObject<T>(value: T | T[]): T {
  if (Array.isArray(value)) {
    throw new Error("expected a single object");
  }
  return value;
}

const successEnvelope = (data: unknown) =>
  jsonResponse({ status: "success", message: "ok", data, error: null });

test("getPlans: GET /user/plan/fetch, auth header, envelope array, picks Plan fields only", async () => {
  const { api, calls } = apiWith(() => successEnvelope([plan]));
  const result = await api.getPlans();

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/user/plan/fetch");
  assert.equal(calls[0].method, "GET");
  assert.equal(calls[0].body, undefined);
  assert.equal(calls[0].headers.Authorization, AUTH);
  const plans = expectArray(result);
  assert.equal(plans.length, 1);
  assert.equal(plans[0].id, 3);
  assert.equal(plans[0].month_price, 1500);
  assert.equal(plans[0].onetime_price, null);
  assert.equal(plans[0].transfer_enable, 10);
  assert.ok(!("group_id" in plans[0]), "group_id must not be passed through");
  assert.ok(!("metadata" in plans[0]), "metadata must not be passed through");
});

test("getPlans(3): fixed ?id= query, returns a single plan object", async () => {
  const { api, calls } = apiWith(() => successEnvelope(plan));
  const result = expectObject(await api.getPlans(3));

  assert.equal(calls[0].url, "/api/v1/user/plan/fetch?id=3");
  assert.equal(result.id, 3);
  assert.equal(calls[0].method, "GET");
});

test("createOrder: POST /user/order/save with auth body, returns trade_no, no idempotency header unless given", async () => {
  const { api, calls } = apiWith(() => successEnvelope("T202610150001"));
  const tradeNo = await api.createOrder({
    plan_id: 3,
    period: "month_price",
    coupon_code: "SUM7",
  });

  assert.equal(tradeNo, "T202610150001");
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/user/order/save");
  assert.equal(calls[0].method, "POST");
  assert.equal(calls[0].headers.Authorization, AUTH);
  assert.deepEqual(JSON.parse(calls[0].body ?? "{}"), {
    plan_id: 3,
    period: "month_price",
    coupon_code: "SUM7",
  });
  assert.equal(calls[0].headers["idempotency-key"], undefined);
});

test("createOrder idempotencyKey: sent as idempotency-key header, never in body", async () => {
  const { api, calls } = apiWith(() => successEnvelope("T1"));
  await api.createOrder({ plan_id: 3, period: "monthly", idempotencyKey: "key-abc-123" });

  assert.equal(calls[0].headers["idempotency-key"], "key-abc-123");
  assert.deepEqual(JSON.parse(calls[0].body ?? "{}"), { plan_id: 3, period: "monthly" });
});

test("getOrders: GET /user/order/fetch without query, envelope array, no passthrough fields", async () => {
  const { api, calls } = apiWith(() => successEnvelope([order]));
  const result = await api.getOrders();

  assert.equal(calls[0].url, "/api/v1/user/order/fetch");
  assert.equal(calls[0].method, "GET");
  assert.equal(calls[0].headers.Authorization, AUTH);
  assert.equal(result.length, 1);
  assert.equal(result[0].trade_no, "T202610150001");
  assert.equal(result[0].status, 0);
  assert.equal(result[0].plan?.id, 3);
  assert.ok(!("try_out_plan_id" in result[0]), "try_out_plan_id must not be passed through");
  assert.ok(!("payment_id" in result[0]), "payment_id must not be passed through");
  assert.ok(!("handling_amount" in result[0]), "handling_amount must not be passed through");
  assert.ok(!("surplus_order_ids" in result[0]), "surplus_order_ids must not be passed through");
  assert.ok(!("metadata" in result[0]), "metadata must not be passed through");
  assert.ok(!("group_id" in (result[0].plan ?? {})), "plan group_id must not be passed through");
});

test("getOrders(3) and getOrderDetail encode fixed query values", async () => {
  const urls: string[] = [];
  const api = createAccountApi({
    getAuthData: () => AUTH,
    fetchImpl: async (input) => {
      urls.push(String(input));
      if (String(input).startsWith("/api/v1/user/order/fetch")) {
        return successEnvelope([order]);
      }
      return successEnvelope(order);
    },
  });

  await api.getOrders(3);
  await api.getOrderDetail("TNO 12/3&x=1");

  assert.deepEqual(urls, [
    "/api/v1/user/order/fetch?status=3",
    "/api/v1/user/order/detail?trade_no=TNO%2012%2F3%26x%3D1",
  ]);
});

test("cancelOrder/checkOrder/getPaymentMethods: exact paths, bodies and data shapes", async () => {
  const urls: string[] = [];
  const bodies: string[] = [];
  const api = createAccountApi({
    getAuthData: () => AUTH,
    fetchImpl: async (input, init) => {
      urls.push(String(input));
      bodies.push(typeof init?.body === "string" ? init.body : "");
      const url = String(input);
      if (url.includes("/order/cancel")) {
        return successEnvelope(true);
      }
      if (url.includes("/order/check")) {
        return successEnvelope(0);
      }
      return successEnvelope([paymentMethod]);
    },
  });

  assert.equal(await api.cancelOrder("T202610150001"), true);
  assert.equal(await api.checkOrder("T202610150001"), 0);
  const methods = await api.getPaymentMethods();
  assert.equal(methods.length, 1);
  assert.equal(methods[0].name, "支付宝");
  assert.equal(methods[0].handling_fee_percent, 1.25);
  assert.equal(methods[0].handling_fee_fixed, 0);
  assert.ok(!("extra" in methods[0]), "payment method extra must not be passed through");

  assert.deepEqual(urls, [
    "/api/v1/user/order/cancel",
    "/api/v1/user/order/check?trade_no=T202610150001",
    "/api/v1/user/order/getPaymentMethod",
  ]);
  assert.deepEqual(JSON.parse(bodies[0] ?? "{}"), { trade_no: "T202610150001" });
  assert.equal(bodies[1], "", "GET must not send a body");
});

test("checkCoupon: POST /user/coupon/check, body {code}, picks Coupon fields only", async () => {
  const { api, calls } = apiWith(() => successEnvelope(coupon));
  const result = await api.checkCoupon({ code: "NEW10" });

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/user/coupon/check");
  assert.equal(calls[0].method, "POST");
  assert.equal(calls[0].headers.Authorization, AUTH);
  assert.deepEqual(JSON.parse(calls[0].body ?? "{}"), { code: "NEW10" });
  assert.equal(result.code, "NEW10");
  assert.equal(result.name, "新客立减");
  assert.equal(result.type, 1);
  assert.equal(result.value, 1000);
  assert.equal(result.show, true);
  assert.equal(result.limit_use, 50);
  assert.equal(result.limit_use_with_user, 3);
  assert.deepEqual(result.limit_plan_ids, ["3", "5"]);
  assert.deepEqual(result.limit_period, ["month_price", "year_price"]);
  assert.equal(result.started_at, 1_710_000_000);
  assert.equal(result.ended_at, 4_102_444_800);
  assert.ok(!("id" in result), "id is not guaranteed, must not be passed through");
  assert.ok(!("created_at" in result), "created_at must not be passed through");
  assert.ok(!("updated_at" in result), "updated_at must not be passed through");
  assert.ok(!("metadata" in result), "metadata must not be passed through");
});

test("checkCoupon: optional plan_id/period forwarded only when present", async () => {
  const { api, calls } = apiWith(() => successEnvelope(coupon));
  await api.checkCoupon({ code: "NEW10", plan_id: 3, period: "month_price" });
  assert.deepEqual(JSON.parse(calls[0].body ?? "{}"), {
    code: "NEW10",
    plan_id: 3,
    period: "month_price",
  });

  await api.checkCoupon({ code: "NEW10" });
  assert.deepEqual(JSON.parse(calls[1].body ?? "{}"), { code: "NEW10" });
});

test("checkCoupon: missing/illegal code, plan_id or period rejected with INVALID_PARAMS before any fetch", async () => {
  const { api, calls } = apiWith(() => successEnvelope(coupon));
  const bad: Array<unknown> = [
    {},
    { code: "" },
    { code: "  " },
    { code: 123 },
    { code: "NEW10", plan_id: 0 },
    { code: "NEW10", plan_id: -1 },
    { code: "NEW10", plan_id: 1.5 },
    { code: "NEW10", plan_id: Number.NaN },
    { code: "NEW10", plan_id: "3" as unknown as number },
    { code: "NEW10", period: "" },
    { code: "NEW10", period: "  " },
  ];
  for (const params of bad) {
    await assert.rejects(
      async () => api.checkCoupon(params as Parameters<typeof api.checkCoupon>[0]),
      hasCode("INVALID_PARAMS"),
    );
  }
  assert.equal(calls.length, 0, "no invalid coupon params may reach the network");
});

test("checkCoupon: bare/envelope mismatch and invalid coupon fields are rejected", async () => {
  const withFetch = (payload: unknown) =>
    createAccountApi({ fetchImpl: async () => jsonResponse(payload), getAuthData: () => AUTH });

  // 期待成功信封，裸对象被拒。
  await assert.rejects(withFetch(coupon).checkCoupon({ code: "NEW10" }), hasCode("INVALID_RESPONSE"));
  // data 非对象被拒。
  await assert.rejects(withFetch(successEnvelope("NEW10")).checkCoupon({ code: "NEW10" }), hasCode("INVALID_RESPONSE"));
  // type 越界 / value 负数 / 字符串字段形态错 / 时间非整数被拒。
  await assert.rejects(withFetch(successEnvelope({ ...coupon, type: 3 })).checkCoupon({ code: "NEW10" }), hasCode("INVALID_RESPONSE"));
  await assert.rejects(withFetch(successEnvelope({ ...coupon, value: -1 })).checkCoupon({ code: "NEW10" }), hasCode("INVALID_RESPONSE"));
  await assert.rejects(withFetch(successEnvelope({ ...coupon, limit_plan_ids: [3] })).checkCoupon({ code: "NEW10" }), hasCode("INVALID_RESPONSE"));
  await assert.rejects(withFetch(successEnvelope({ ...coupon, limit_period: [""] })).checkCoupon({ code: "NEW10" }), hasCode("INVALID_RESPONSE"));
  await assert.rejects(withFetch(successEnvelope({ ...coupon, started_at: "1_710_000_000" })).checkCoupon({ code: "NEW10" }), hasCode("INVALID_RESPONSE"));
  await assert.rejects(withFetch(successEnvelope({ ...coupon, name: null })).checkCoupon({ code: "NEW10" }), hasCode("INVALID_RESPONSE"));
});

test("checkCoupon requires valid auth like other commerce methods", async () => {
  let calls = 0;
  const fetchImpl: FetchLike = async () => {
    calls++;
    return successEnvelope(coupon);
  };
  await assert.rejects(
    createAccountApi({ fetchImpl }).checkCoupon({ code: "NEW10" }),
    hasCode("AUTH_REQUIRED"),
  );
  await assert.rejects(
    createAccountApi({ fetchImpl, getAuthData: () => "Bearer bad value" }).checkCoupon({ code: "NEW10" }),
    hasCode("INVALID_AUTH_DATA"),
  );
  assert.equal(calls, 0, "no auth must not trigger any fetch");
});

test("checkout: POST bare {type,data} without envelope, data string or true", async () => {
  const cases: Array<{
    response: unknown;
    expected: { type: number; data: string | true };
  }> = [
    {
      response: { type: 0, data: "https://pay.example.com/checkout/abc" },
      expected: { type: 0, data: "https://pay.example.com/checkout/abc" },
    },
    { response: { type: -1, data: true }, expected: { type: -1, data: true } },
  ];
  for (const { response, expected } of cases) {
    const { api, calls } = apiWith(() => jsonResponse(response));
    const result = await api.checkout({ trade_no: "T202610150001" });

    assert.deepEqual(result, expected);
    assert.equal(calls[0].url, "/api/v1/user/order/checkout");
    assert.equal(calls[0].method, "POST");
    assert.equal(calls[0].headers.Authorization, AUTH);
    assert.deepEqual(JSON.parse(calls[0].body ?? "{}"), { trade_no: "T202610150001" });
  }
});

test("illegal fields are rejected with INVALID_PARAMS before any fetch", async () => {
  const { api, calls } = apiWith(() => successEnvelope({}));
  const bad: Array<() => Promise<unknown>> = [
    () => api.createOrder({ plan_id: 0, period: "month_price" }),
    () => api.createOrder({ plan_id: -1, period: "month_price" }),
    () => api.createOrder({ plan_id: 1.5, period: "month_price" }),
    () => api.createOrder({ plan_id: Number.NaN, period: "month_price" }),
    () => api.createOrder({ plan_id: "3" as unknown as number, period: "month_price" }),
    () => api.createOrder({ plan_id: 3, period: "  " }),
    () => api.createOrder({ plan_id: 3, period: "month_price", coupon_code: "" }),
    () => api.createOrder({ plan_id: 3, period: "month_price", idempotencyKey: "a\nb" }),
    () => api.getPlans(0),
    () => api.getOrders(4),
    () => api.getOrders(1.5),
    () => api.getOrderDetail(""),
    () => api.cancelOrder("  "),
    () => api.checkOrder(""),
    () => api.checkout({ trade_no: "" }),
    () => api.checkout({ trade_no: "T1", method: 0 }),
  ];
  for (const run of bad) {
    // 参数校验在请求前同步抛出；用 async wrapper 让 assert.rejects 同时覆盖同步拒绝。
    await assert.rejects(async () => run(), hasCode("INVALID_PARAMS"));
  }
  assert.equal(calls.length, 0, "no invalid params may reach the network");
});

test("commerce methods require valid auth and read it once per call", async () => {
  let calls = 0;
  const fetchImpl: FetchLike = async () => {
    calls++;
    return successEnvelope([]);
  };
  await assert.rejects(
    createAccountApi({ fetchImpl }).getPlans(),
    hasCode("AUTH_REQUIRED"),
  );
  await assert.rejects(
    createAccountApi({ fetchImpl, getAuthData: () => "Bearer bad value" }).getOrders(),
    hasCode("INVALID_AUTH_DATA"),
  );
  assert.equal(calls, 0, "no auth must not trigger any fetch");

  let reads = 0;
  const api = createAccountApi({
    getAuthData: () => {
      reads++;
      return AUTH;
    },
    fetchImpl: async () => successEnvelope([]),
  });
  await api.getOrders();
  assert.equal(reads, 1, "auth must be read exactly once per request");
});

test("commerce responses are strictly validated: bare vs envelope, ranges and malformed checkout", async () => {
  const withFetch = (payload: unknown) =>
    createAccountApi({ fetchImpl: async () => jsonResponse(payload), getAuthData: () => AUTH });

  // getOrders 期待成功信封，裸数组被拒。
  await assert.rejects(withFetch([order]).getOrders(), hasCode("INVALID_RESPONSE"));
  // getPlans 单计划 id 必须为正整数。
  await assert.rejects(
    withFetch(successEnvelope({ ...plan, id: 0 })).getPlans(1),
    hasCode("INVALID_RESPONSE"),
  );
  // getOrderDetail 状态越界（5）被拒。
  await assert.rejects(
    withFetch(successEnvelope({ ...order, status: 5 })).getOrderDetail("T1"),
    hasCode("INVALID_RESPONSE"),
  );
  // checkOrder data 必须是整数 0..4，字符串被拒。
  await assert.rejects(withFetch(successEnvelope("3")).checkOrder("T1"), hasCode("INVALID_RESPONSE"));
  // createOrder data 必须是 trade_no 字符串。
  await assert.rejects(
    withFetch(successEnvelope(123)).createOrder({ plan_id: 3, period: "month_price" }),
    hasCode("INVALID_RESPONSE"),
  );
  // getPaymentMethods data 必须是数组。
  await assert.rejects(withFetch(successEnvelope(paymentMethod)).getPaymentMethods(), hasCode("INVALID_RESPONSE"));

  // checkout 期待裸 { type, data }：信封形态、类型错、data 非 string|true、非对象一律拒绝。
  const malformed = [
    { status: "success", message: "ok", data: { type: 0, data: "x" }, error: null },
    { type: "0", data: "x" },
    { type: 0, data: null },
    { type: 0, data: 1 },
    [],
  ];
  for (const payload of malformed) {
    const { api } = apiWith(() => jsonResponse(payload));
    await assert.rejects(api.checkout({ trade_no: "T1" }), hasCode("INVALID_RESPONSE"));
  }
});

test("401 on commerce endpoints redacts the auth token and keeps status", async () => {
  const token = "secret-token-abc";
  const authValue = `Bearer ${token}`;
  const api = createAccountApi({
    getAuthData: () => authValue,
    fetchImpl: async () =>
      jsonResponse({ status: "fail", message: `expired auth=${authValue}`, error: "x" }, 401),
  });
  await assert.rejects(api.getPaymentMethods(), (err: unknown) => {
    assert.ok(err instanceof AccountApiError);
    assert.equal(err.code, "HTTP_ERROR");
    assert.equal(err.status, 401);
    assert.ok(!err.message.includes(token), `leaked token: ${err.message}`);
    assert.ok(!err.message.includes(authValue), `leaked header: ${err.message}`);
    assert.ok(err.message.includes("[redacted]"));
    return true;
  });
});
