/**
 * @sevenboard/api 仪表盘（dashboard）读取测试（node:test，标准 API，无需外部测试框架）。
 * 运行方式：node --experimental-strip-types tests/dashboard.test.ts
 * 注意：本文件由主 Agent 负责运行；子 Agent 不执行测试。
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

/** GET /user/getSubscribe 成功信封 data（xboard_dashboard.rs 264-281；plan 带不透传的富字段）。 */
const subscription = {
  plan_id: 3,
  token: "sub-token-9",
  expired_at: 1_800_000_000,
  u: 1_234,
  d: 567,
  transfer_enable: 1_000_000_000,
  email: "user@example.com",
  uuid: "uuid-9",
  device_limit: 5,
  speed_limit: 10.5,
  next_reset_at: 1_790_000_000,
  plan: {
    id: 3,
    group_id: null,
    name: "Pro",
    tags: ["pro"],
    content: "rich plan metadata",
    metadata: { secret: 1 },
  },
  subscribe_url: "/api/v1/client/subscribe?token=sub-token-9",
  reset_day: 5,
};

/** GET /user/server/fetch 成功信封 data（xboard_dashboard.rs 120-141 九字段，payload 带不透传字段）。 */
const servers = [
  {
    id: 7,
    type: "vless",
    version: 2,
    name: "Edge",
    rate: 1.5,
    tags: ["edge", "eu"],
    is_online: 2,
    last_check_at: 1_720_000_000,
    cache_key: "a".repeat(64),
    protocol_policy: { host: "10.0.0.1", password: "do-not-leak-this" },
  },
  {
    id: 8,
    type: "hysteria",
    version: 2,
    name: "HK",
    rate: 1,
    tags: [],
    is_online: 0,
    last_check_at: null,
    cache_key: "b".repeat(64),
  },
];

/** GET /user/notice/fetch 裸 JSON（xboard_content.rs 207-224，无信封）。 */
const noticeList = {
  data: [
    {
      id: 1,
      title: "公告",
      content: "<p>纯数据内容，前端不得 v-html</p>",
      show: true,
      img_url: null,
      tags: ["重要"],
      sort: 0,
      created_at: 1_710_000_000,
      updated_at: 1_710_000_000,
    },
    {
      id: 2,
      title: "维护",
      content: "maintenance window",
      show: true,
      img_url: "https://cdn.example.com/banner.png",
      tags: [],
      sort: 1,
      created_at: 1_711_000_000,
      updated_at: 1_711_000_000,
    },
  ],
  total: 2,
};

const envelope = (data: unknown) => ({
  status: "success",
  message: "操作成功",
  data,
  error: null,
});

test("getDashboardSubscription: GET /user/getSubscribe, envelope unwrap, explicit fields, plan picks name only, no metadata", async () => {
  const calls: Array<{ url: string; method?: string; headers: Record<string, string> }> = [];
  const fetchImpl: FetchLike = async (input, init = {}) => {
    calls.push({
      url: String(input),
      method: init.method,
      headers: (init.headers ?? {}) as Record<string, string>,
    });
    return jsonResponse(envelope(subscription));
  };
  const api = createAccountApi({ fetchImpl, getAuthData: () => AUTH });
  const result = await api.getDashboardSubscription();

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/user/getSubscribe");
  assert.equal(calls[0].method, "GET");
  assert.equal(calls[0].headers.Authorization, AUTH);
  assert.deepEqual(result, {
    plan_id: 3,
    token: "sub-token-9",
    expired_at: 1_800_000_000,
    u: 1_234,
    d: 567,
    transfer_enable: 1_000_000_000,
    email: "user@example.com",
    uuid: "uuid-9",
    device_limit: 5,
    speed_limit: 10.5,
    next_reset_at: 1_790_000_000,
    plan: { name: "Pro" },
    subscribe_url: "/api/v1/client/subscribe?token=sub-token-9",
    reset_day: 5,
  });
  const plan = result.plan;
  assert.ok(plan !== null);
  assert.deepEqual(Object.keys(plan), ["name"]);
  const serialized = JSON.stringify(result);
  assert.ok(!serialized.includes("secret"), "metadata must not pass through");
  assert.ok(!serialized.includes("group_id"), "plan group_id must not pass through");
  assert.ok(!serialized.includes('"tags"'), "plan tags must not pass through");
  assert.ok(!serialized.includes('"content"'), "plan content must not pass through");
});

test("getDashboardStat: GET /user/getStat, envelope tuple of three non-negative counts", async () => {
  const calls: Array<{ url: string; method?: string; headers: Record<string, string> }> = [];
  const fetchImpl: FetchLike = async (input, init = {}) => {
    calls.push({
      url: String(input),
      method: init.method,
      headers: (init.headers ?? {}) as Record<string, string>,
    });
    return jsonResponse(envelope([2, 1, 4]));
  };
  const api = createAccountApi({ fetchImpl, getAuthData: () => AUTH });
  const result = await api.getDashboardStat();

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/user/getStat");
  assert.equal(calls[0].method, "GET");
  assert.equal(calls[0].headers.Authorization, AUTH);
  assert.deepEqual(result, [2, 1, 4]);
});

test("getNotices: GET /user/notice/fetch bare { data, total }, content kept as pure string data", async () => {
  const calls: Array<{ url: string; method?: string; headers: Record<string, string> }> = [];
  const fetchImpl: FetchLike = async (input, init = {}) => {
    calls.push({
      url: String(input),
      method: init.method,
      headers: (init.headers ?? {}) as Record<string, string>,
    });
    return jsonResponse(noticeList);
  };
  const api = createAccountApi({ fetchImpl, getAuthData: () => AUTH });
  const result = await api.getNotices();

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/user/notice/fetch");
  assert.equal(calls[0].method, "GET");
  assert.equal(calls[0].headers.Authorization, AUTH);
  // 裸 JSON，无信封：顶层就是 { data, total }。
  assert.deepEqual(Object.keys(result), ["data", "total"]);
  assert.equal(result.total, 2);
  assert.equal(result.data.length, 2);
  // content 是纯数据字符串：含 HTML 标记也原样保留，绝不转义、截断或解析。
  assert.equal(result.data[0].content, "<p>纯数据内容，前端不得 v-html</p>");
  assert.equal(result.data[0].img_url, null);
  assert.equal(result.data[0].show, true);
  assert.deepEqual(result.data[0].tags, ["重要"]);
  assert.deepEqual(result.data[1].tags, []);
  assert.deepEqual(result.data[1].img_url, "https://cdn.example.com/banner.png");
});

test("getServers: GET /user/server/fetch, envelope array, nine fields only, no protocol policy/host/password", async () => {
  const calls: Array<{ url: string; method?: string; headers: Record<string, string> }> = [];
  const fetchImpl: FetchLike = async (input, init = {}) => {
    calls.push({
      url: String(input),
      method: init.method,
      headers: (init.headers ?? {}) as Record<string, string>,
    });
    return jsonResponse(envelope(servers));
  };
  const api = createAccountApi({ fetchImpl, getAuthData: () => AUTH });
  const result = await api.getServers();

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/user/server/fetch");
  assert.equal(calls[0].method, "GET");
  assert.equal(calls[0].headers.Authorization, AUTH);
  assert.equal(result.length, 2);
  assert.deepEqual(result[0], {
    id: 7,
    type: "vless",
    version: 2,
    name: "Edge",
    rate: 1.5,
    tags: ["edge", "eu"],
    is_online: 2,
    last_check_at: 1_720_000_000,
    cache_key: "a".repeat(64),
  });
  assert.deepEqual(result[1], {
    id: 8,
    type: "hysteria",
    version: 2,
    name: "HK",
    rate: 1,
    tags: [],
    is_online: 0,
    last_check_at: null,
    cache_key: "b".repeat(64),
  });
  const serialized = JSON.stringify(result);
  assert.ok(!serialized.includes("protocol_policy"), "protocol_policy must not pass through");
  assert.ok(!serialized.includes("do-not-leak-this"), "password must not pass through");
  assert.ok(!serialized.includes("10.0.0.1"), "host must not pass through");
});

test("envelope confusion: subscribe/stat/servers reject bare bodies, notices rejects envelope", async () => {
  const apiWith = (payload: unknown) =>
    createAccountApi({ fetchImpl: async () => jsonResponse(payload), getAuthData: () => AUTH });

  await assert.rejects(
    apiWith(subscription).getDashboardSubscription(),
    hasCode("INVALID_RESPONSE"),
  );
  await assert.rejects(
    apiWith([2, 1, 4]).getDashboardStat(),
    hasCode("INVALID_RESPONSE"),
  );
  await assert.rejects(
    apiWith(servers).getServers(),
    hasCode("INVALID_RESPONSE"),
  );
  // notice/fetch 是裸 JSON：服务端若返回成功信封（data 再包一层）反而非法。
  await assert.rejects(
    apiWith({ status: "success", message: "ok", data: noticeList, error: null }).getNotices(),
    hasCode("INVALID_RESPONSE"),
  );
});

test("subscription numeric validation: negative, fractional, stringified values rejected", async () => {
  const apiWith = (overrides: Record<string, unknown>) =>
    createAccountApi({
      fetchImpl: async () =>
        jsonResponse(envelope({ ...subscription, ...overrides })),
      getAuthData: () => AUTH,
    });

  for (const bad of [
    { u: -1 },
    { d: 1.5 },
    { transfer_enable: -100 },
    { plan_id: -2 },
    { expired_at: 1_800_000_000.5 },
    { device_limit: -1 },
    { speed_limit: "10" },
    { speed_limit: -2 },
    { speed_limit: 0 },
    { next_reset_at: "1790000000" },
    { reset_day: 1.5 },
    { token: "" },
    { email: 123 },
  ]) {
    await assert.rejects(
      apiWith(bad).getDashboardSubscription(),
      hasCode("INVALID_RESPONSE"),
      `should reject: ${JSON.stringify(bad)}`,
    );
  }
});

test("dashboard stat validation: wrong length or non-non-negative values rejected", async () => {
  const apiWith = (data: unknown) =>
    createAccountApi({
      fetchImpl: async () => jsonResponse(envelope(data)),
      getAuthData: () => AUTH,
    });

  for (const bad of [[], [1], [1, 2, 3, 4], [-1, 0, 0], [0, 0, 1.5], [0, "1", 2], { a: 1 }]) {
    await assert.rejects(
      apiWith(bad).getDashboardStat(),
      hasCode("INVALID_RESPONSE"),
      `should reject: ${JSON.stringify(bad)}`,
    );
  }
});

test("server item validation: rate is a real finite positive number, version/is_online/tags strict", async () => {
  const apiWith = (item: unknown) =>
    createAccountApi({
      fetchImpl: async () => jsonResponse(envelope([item])),
      getAuthData: () => AUTH,
    });

  for (const bad of [
    { ...servers[1], rate: "1.5" }, // 字符串形态不是后端真实输出
    { ...servers[1], rate: 0 },
    { ...servers[1], rate: -1 },
    { ...servers[1], version: "2" },
    { ...servers[1], version: true },
    { ...servers[1], is_online: 3 },
    { ...servers[1], is_online: true },
    { ...servers[1], tags: "edge" },
    { ...servers[1], tags: [1] },
    { ...servers[1], cache_key: "" },
    { ...servers[1], last_check_at: 1.5 },
    { ...servers[1], id: -7 },
    { ...servers[1], name: 7 },
  ]) {
    await assert.rejects(
      apiWith(bad).getServers(),
      hasCode("INVALID_RESPONSE"),
      `should reject: ${JSON.stringify(bad)}`,
    );
  }
});

test("server numeric versions preserve finite fractional backend values", async () => {
  const api = createAccountApi({
    getAuthData: () => AUTH,
    fetchImpl: async () => jsonResponse(envelope([{ ...servers[1], version: 2.5 }])),
  });
  assert.equal((await api.getServers())[0].version, 2.5);
});

test("subscription subscribe_url reuses the safe URL validation and rejects unsafe forms", async () => {
  const bad = [
    "javascript:alert(1)",
    "//evil.example/x",
    "https://user:pass@evil.example/x",
    "/\\evil.example/x",
    "https://evil.example\\@x/",
    "https://evil.example/\u0000x",
    "ftp://evil.example/x",
    "data:text/html,<script>",
  ];
  for (const url of bad) {
    const api = createAccountApi({
      fetchImpl: async () =>
        jsonResponse(envelope({ ...subscription, subscribe_url: url })),
      getAuthData: () => AUTH,
    });
    await assert.rejects(
      api.getDashboardSubscription(),
      hasCode("INVALID_RESPONSE"),
      `should reject: ${JSON.stringify(url)}`,
    );
  }
});

test("notice validation: envelope foreign fields are not required, bad numbers/tags/types rejected", async () => {
  const apiWith = (payload: unknown) =>
    createAccountApi({ fetchImpl: async () => jsonResponse(payload), getAuthData: () => AUTH });

  // 简化但合法的裸记录通过。
  const ok = await apiWith({
    data: [{ id: 1, title: "t", content: "c", show: true, img_url: null, tags: [], sort: 0, created_at: 1, updated_at: 1 }],
    total: 1,
  }).getNotices();
  assert.equal(ok.data[0].content, "c");

  for (const bad of [
    { data: [{ ...noticeList.data[0], id: -1 }], total: 1 },
    { data: [{ ...noticeList.data[0], tags: "重要" }], total: 1 },
    { data: [{ ...noticeList.data[0], content: 7 }], total: 1 },
    { data: [{ ...noticeList.data[0], show: 1 }], total: 1 },
    { data: [{ ...noticeList.data[0], created_at: 1.5 }], total: 1 },
    { data: [], total: -1 },
    { data: [] },
    { noticeList },
  ]) {
    await assert.rejects(
      apiWith(bad).getNotices(),
      hasCode("INVALID_RESPONSE"),
      `should reject: ${JSON.stringify(bad)}`,
    );
  }
});

test("legacy authenticated methods unchanged alongside dashboard and commerce reads", async () => {
  const fetchImpl: FetchLike = async (input) => {
    const url = String(input);
    if (url.endsWith("/user/info")) {
      return jsonResponse(envelope({
        email: "user@example.com",
        transfer_enable: 1_000_000_000,
        last_login_at: 1_720_000_000,
        created_at: 1_710_000_000,
        banned: 0,
        remind_expire: 1,
        remind_traffic: 1,
        expired_at: null,
        balance: 500,
        commission_balance: 0,
        plan_id: 3,
        discount: 10,
        commission_rate: 20,
        telegram_id: null,
        uuid: "uuid-1",
        avatar_url: null,
      }));
    }
    if (url.endsWith("/auth/me")) {
      return jsonResponse({
        id: "u1",
        email: "user@example.com",
        status: -1,
        is_admin: false,
        balance_minor: 500,
        traffic_limit_bytes: 1_000_000_000,
        traffic_used_bytes: 123,
        expires_at: null,
      });
    }
    throw new Error(`unexpected url: ${url}`);
  };
  const api = createAccountApi({ fetchImpl, getAuthData: () => AUTH });

  // 旧账户/dashboard 方法与本轮 commerce 方法都在，旧方法行为不变。
  assert.deepEqual(Object.keys(api).sort(), [
    "cancelOrder",
    "changePassword",
    "checkCoupon",
    "checkGiftCard",
    "checkOrder",
    "checkout",
    "closeTicket",
    "createOrder",
    "createTicket",
    "generateInviteCode",
    "getAccountSummary",
    "getActiveSessions",
    "getDashboardStat",
    "getDashboardSubscription",
    "getGiftCardHistory",
    "getGuestConfig",
    "getInvite",
    "getInviteDetails",
    "getKnowledge",
    "getKnowledgeArticle",
    "getKnowledgeCategories",
    "getNotices",
    "getOrderDetail",
    "getOrders",
    "getPaymentMethods",
    "getPlans",
    "getQuickLoginUrl",
    "getServers",
    "getSubscriptionLink",
    "getTelegramBotInfo",
    "getTicket",
    "getTickets",
    "getTrafficLog",
    "getUserCommConfig",
    "getUserInfo",
    "login",
    "loginWithMailLink",
    "logout",
    "redeemGiftCard",
    "register",
    "removeActiveSession",
    "replyTicket",
    "resetPassword",
    "resetSecurity",
    "sendEmailVerify",
    "token2Login",
    "transferCommission",
    "updateRemind",
    "withdrawCommission",
  ]);
  const info = await api.getUserInfo();
  assert.equal(info.email, "user@example.com");
  assert.equal(info.plan_id, 3);
  assert.equal(info.balance, 500);
  const summary = await api.getAccountSummary();
  assert.equal(summary.status, -1);
  assert.equal(summary.traffic_used_bytes, 123);
});