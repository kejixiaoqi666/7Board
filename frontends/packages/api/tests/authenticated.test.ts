/**
 * @sevenboard/api 鉴权账户读取测试（node:test，标准 API，无需外部测试框架）。
 * 运行方式：node --experimental-strip-types tests/authenticated.test.ts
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

/** GET /user/info 成功信封 data（xboard_user.rs 22-71 全字段）。 */
const userInfo = {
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
};

/** GET /auth/me 裸 JSON（user_account.rs 210-240，含不应透传的 metadata）。 */
const accountSummary = {
  id: "3fa85f64-5717-4562-b3fc-2c963f66afa6",
  email: "user@example.com",
  status: -1,
  is_admin: false,
  balance_minor: 500,
  traffic_limit_bytes: 1_000_000_000,
  traffic_used_bytes: 123_456_789,
  expires_at: "2026-12-31 23:59:59",
  metadata: { secret: 1 },
};

const trafficLog = [
  { u: 1000, d: 2000, record_at: 1_720_000_000, server_rate: "1.00" },
  { u: 0, d: 0, record_at: 1_710_000_000, server_rate: "1.00" },
];

const guestConfig = {
  tos_url: null,
  is_email_verify: 1,
  is_invite_force: 0,
  email_whitelist_suffix: 0,
  is_recaptcha: 0,
  recaptcha_site_key: null,
  app_description: "7Board",
  app_url: null,
  logo: null,
};

const successSession = {
  status: "success",
  message: "ok",
  data: { token: "tok-1", auth_data: "Bearer tok-1", is_admin: false },
  error: null,
};

test("getUserInfo: GET /user/info, Authorization header, unwraps envelope, picks fields only", async () => {
  const calls: Array<{
    url: string;
    method?: string;
    body?: string;
    headers: Record<string, string>;
  }> = [];
  const fetchImpl: FetchLike = async (input, init = {}) => {
    calls.push({
      url: String(input),
      method: init.method,
      body: typeof init.body === "string" ? init.body : undefined,
      headers: (init.headers ?? {}) as Record<string, string>,
    });
    return jsonResponse({
      status: "success",
      message: "ok",
      data: { ...userInfo, metadata: { leak: 1 } },
      error: null,
    });
  };
  const api = createAccountApi({ fetchImpl, getAuthData: () => AUTH });
  const result = await api.getUserInfo();

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/user/info");
  assert.equal(calls[0].method, "GET");
  assert.equal(calls[0].body, undefined);
  assert.equal(calls[0].headers.Authorization, AUTH);
  assert.deepEqual(result, userInfo);
  assert.ok(!("metadata" in result), "metadata must not be passed through");
});

test("getAccountSummary: GET /auth/me bare JSON, authoritative traffic, no metadata, negative status ok", async () => {
  const calls: Array<{ url: string; method?: string; headers: Record<string, string> }> = [];
  const fetchImpl: FetchLike = async (input, init = {}) => {
    calls.push({
      url: String(input),
      method: init.method,
      headers: (init.headers ?? {}) as Record<string, string>,
    });
    return jsonResponse(accountSummary);
  };
  const api = createAccountApi({ fetchImpl, getAuthData: () => AUTH });
  const result = await api.getAccountSummary();

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/auth/me");
  assert.equal(calls[0].method, "GET");
  assert.equal(calls[0].headers.Authorization, AUTH);
  assert.equal(result.status, -1);
  assert.equal(result.traffic_used_bytes, 123_456_789);
  assert.equal(result.expires_at, "2026-12-31 23:59:59");
  assert.deepEqual(Object.keys(result).sort(), [
    "balance_minor",
    "email",
    "expires_at",
    "id",
    "is_admin",
    "status",
    "traffic_limit_bytes",
    "traffic_used_bytes",
  ]);
});

test("getSubscriptionLink: GET /user/subscription/link bare token/subscription_url, relative path allowed", async () => {
  const calls: Array<{ url: string; method?: string; headers: Record<string, string> }> = [];
  const fetchImpl: FetchLike = async (input, init = {}) => {
    calls.push({
      url: String(input),
      method: init.method,
      headers: (init.headers ?? {}) as Record<string, string>,
    });
    return jsonResponse({
      token: "sub-token-1",
      subscription_url: "/api/v1/client/subscribe?token=sub-token-1",
    });
  };
  const api = createAccountApi({ fetchImpl, getAuthData: () => AUTH });
  const result = await api.getSubscriptionLink();

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/user/subscription/link");
  assert.equal(calls[0].method, "GET");
  assert.equal(calls[0].headers.Authorization, AUTH);
  assert.deepEqual(result, {
    token: "sub-token-1",
    subscription_url: "/api/v1/client/subscribe?token=sub-token-1",
  });
});

test("getSubscriptionLink accepts http(s) absolute subscription URLs", async () => {
  for (const url of [
    "https://panel.example.com/api/v1/client/subscribe?token=abc",
    "http://localhost:8080/api/v1/client/subscribe?token=abc",
  ]) {
    const api = createAccountApi({
      fetchImpl: async () => jsonResponse({ token: "t", subscription_url: url }),
      getAuthData: () => AUTH,
    });
    assert.deepEqual(await api.getSubscriptionLink(), { token: "t", subscription_url: url });
  }
});

test("getSubscriptionLink rejects unsafe subscription URLs", async () => {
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
      fetchImpl: async () => jsonResponse({ token: "t", subscription_url: url }),
      getAuthData: () => AUTH,
    });
    await assert.rejects(
      api.getSubscriptionLink(),
      hasCode("INVALID_RESPONSE"),
      `should reject: ${JSON.stringify(url)}`,
    );
  }
});

test("getTrafficLog: GET /user/stat/getTrafficLog passport envelope array", async () => {
  const calls: Array<{ url: string; method?: string; headers: Record<string, string> }> = [];
  const fetchImpl: FetchLike = async (input, init = {}) => {
    calls.push({
      url: String(input),
      method: init.method,
      headers: (init.headers ?? {}) as Record<string, string>,
    });
    return jsonResponse({ status: "success", message: "ok", data: trafficLog, error: null });
  };
  const api = createAccountApi({ fetchImpl, getAuthData: () => AUTH });
  const result = await api.getTrafficLog();

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/user/stat/getTrafficLog");
  assert.equal(calls[0].method, "GET");
  assert.equal(calls[0].headers.Authorization, AUTH);
  assert.deepEqual(result, trafficLog);
});

test("logout: POST /auth/logout bare {revoked:true}, returns true, carries auth header", async () => {
  const calls: Array<{ url: string; method?: string; headers: Record<string, string> }> = [];
  const fetchImpl: FetchLike = async (input, init = {}) => {
    calls.push({
      url: String(input),
      method: init.method,
      headers: (init.headers ?? {}) as Record<string, string>,
    });
    return jsonResponse({ revoked: true });
  };
  const api = createAccountApi({ fetchImpl, getAuthData: () => AUTH });
  assert.equal(await api.logout(), true);

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/auth/logout");
  assert.equal(calls[0].method, "POST");
  assert.equal(calls[0].headers.Authorization, AUTH);
});

test("public methods never attach Authorization even when getAuthData is configured", async () => {
  const captured: Array<{ url: string; authorization?: string }> = [];
  const fetchImpl: FetchLike = async (input, init = {}) => {
    const headers = (init.headers ?? {}) as Record<string, string>;
    captured.push({ url: String(input), authorization: headers.Authorization });
    if (String(input).includes("guest/comm/config")) {
      return jsonResponse({ status: "success", message: "ok", data: guestConfig, error: null });
    }
    if (String(input).includes("/forget") || String(input).includes("sendEmailVerify")) {
      return jsonResponse({ status: "success", message: "ok", data: true, error: null });
    }
    return jsonResponse(successSession);
  };
  const api = createAccountApi({ fetchImpl, getAuthData: () => AUTH });
  await api.login({ email: "a@b.c", password: "pw" });
  await api.register({ email: "a@b.c", password: "pw" });
  await api.resetPassword({ email: "a@b.c", password: "p", email_code: "c" });
  await api.sendEmailVerify({ email: "a@b.c" });
  await api.getGuestConfig();

  assert.equal(captured.length, 5);
  assert.ok(
    captured.every((c) => c.authorization === undefined),
    `leaked auth header: ${JSON.stringify(captured)}`,
  );
});

test("missing or null getAuthData rejects AUTH_REQUIRED before any fetch", async () => {
  let calls = 0;
  const fetchImpl: FetchLike = async () => {
    calls++;
    return jsonResponse({});
  };
  await assert.rejects(
    createAccountApi({ fetchImpl }).getUserInfo(),
    (err: unknown) => {
      assert.ok(err instanceof AccountApiError);
      assert.equal(err.code, "AUTH_REQUIRED");
      assert.equal(err.message, "Authentication required");
      return true;
    },
  );
  await assert.rejects(
    createAccountApi({ fetchImpl, getAuthData: () => null }).getAccountSummary(),
    hasCode("AUTH_REQUIRED"),
  );
  await assert.rejects(
    createAccountApi({ fetchImpl, getAuthData: () => undefined }).getTrafficLog(),
    hasCode("AUTH_REQUIRED"),
  );
  assert.equal(calls, 0, "no session must not trigger any fetch");
});

test("invalid auth data rejected as INVALID_AUTH_DATA without fetch or value leak", async () => {
  const badValues = [
    "tok-1",
    "",
    "Bearer ",
    "Bearer tok 1",
    "Bearer  tok1",
    "Bearer\n tok1",
    "Bearer Bearer tok1",
    "Bearer tok1 Bearer",
    "Bearer tok1\t",
    "Bearer tok1\n",
    "Bearer tok1=padding=middle",
  ];
  for (const value of badValues) {
    let calls = 0;
    const fetchImpl: FetchLike = async () => {
      calls++;
      return jsonResponse({});
    };
    const api = createAccountApi({ fetchImpl, getAuthData: () => value });
    await assert.rejects(api.getSubscriptionLink(), (err: unknown) => {
      assert.ok(err instanceof AccountApiError);
      assert.equal(err.code, "INVALID_AUTH_DATA");
      assert.equal(err.message, "Invalid auth data");
      return true;
    });
    assert.equal(calls, 0, `should not fetch for: ${JSON.stringify(value)}`);
  }
});

test("HTTP 401 error echoing the auth header and token is redacted, status kept", async () => {
  const token = "super-secret-token-abc123";
  const authValue = `Bearer ${token}`;
  const fetchImpl: FetchLike = async () =>
    jsonResponse({ status: "fail", message: `session expired, auth=${authValue}`, error: "x" }, 401);
  const api = createAccountApi({ fetchImpl, getAuthData: () => authValue });
  await assert.rejects(api.getUserInfo(), (err: unknown) => {
    assert.ok(err instanceof AccountApiError);
    assert.equal(err.code, "HTTP_ERROR");
    assert.equal(err.status, 401);
    assert.ok(!err.message.includes(token), `leaked token: ${err.message}`);
    assert.ok(!err.message.includes(authValue), `leaked header: ${err.message}`);
    assert.ok(err.message.includes("[redacted]"));
    return true;
  });
});

test("HTTP 403 keeps status and never leaks the token", async () => {
  const authValue = "Bearer top-secret-token-xyz";
  const fetchImpl: FetchLike = async () =>
    jsonResponse({ status: "fail", message: "未登录或登陆已过期", data: null, error: null }, 403);
  const api = createAccountApi({ fetchImpl, getAuthData: () => authValue });
  await assert.rejects(api.getUserInfo(), (err: unknown) => {
    assert.ok(err instanceof AccountApiError);
    assert.equal(err.code, "HTTP_ERROR");
    assert.equal(err.status, 403);
    assert.ok(!err.message.includes("top-secret-token-xyz"));
    return true;
  });
});

test("503 bare error keeps status with generic message, no error field or code leaked", async () => {
  for (const res of [
    jsonResponse({ error: "database_unavailable", code: "internal" }, 503),
    new Response("<html>service unavailable</html>", { status: 503 }),
  ]) {
    const api = createAccountApi({ fetchImpl: async () => res, getAuthData: () => AUTH });
    await assert.rejects(api.getUserInfo(), (err: unknown) => {
      assert.ok(err instanceof AccountApiError);
      assert.equal(err.code, "HTTP_ERROR");
      assert.equal(err.status, 503);
      assert.equal(err.message, "Request failed with HTTP 503");
      assert.ok(!err.message.includes("database_unavailable"));
      assert.ok(!err.message.includes("internal"));
      return true;
    });
  }
});

test("passport endpoints reject bare bodies and bare endpoints reject envelopes", async () => {
  const bare = {
    id: "u1",
    email: "a@b.c",
    status: 1,
    is_admin: false,
    balance_minor: 0,
    traffic_limit_bytes: 1,
    traffic_used_bytes: 0,
    expires_at: null,
  };
  await assert.rejects(
    createAccountApi({ fetchImpl: async () => jsonResponse(bare), getAuthData: () => AUTH }).getUserInfo(),
    hasCode("INVALID_RESPONSE"),
  );
  await assert.rejects(
    createAccountApi({
      fetchImpl: async () => jsonResponse({ status: "success", message: "ok", data: bare, error: null }),
      getAuthData: () => AUTH,
    }).getAccountSummary(),
    hasCode("INVALID_RESPONSE"),
  );
});

test("user info preserves backend numeric flags and rejects boolean banned", async () => {
  for (const banned of [0, 1]) {
    const api = createAccountApi({ getAuthData: () => AUTH, fetchImpl: async () =>
      jsonResponse({ status: "success", data: { ...userInfo, banned }, error: null }) });
    assert.equal((await api.getUserInfo()).banned, banned);
  }
  for (const banned of [false, true, 2, -1]) {
    const api = createAccountApi({ getAuthData: () => AUTH, fetchImpl: async () =>
      jsonResponse({ status: "success", data: { ...userInfo, banned }, error: null }) });
    await assert.rejects(api.getUserInfo(), hasCode("INVALID_RESPONSE"));
  }
});

test("auth provider exceptions are masked without fetch or original cause", async () => {
  const secret = "fixture-provider-secret";
  for (const failure of [new Error(secret), new AccountApiError(secret), secret, { secret }]) {
    let calls = 0;
    const api = createAccountApi({
      getAuthData: () => { throw failure; },
      fetchImpl: async () => { calls++; return jsonResponse(accountSummary); },
    });
    await assert.rejects(api.getAccountSummary(), error => {
      assert.ok(error instanceof AccountApiError);
      assert.equal(error.code, "INVALID_AUTH_DATA");
      assert.equal(error.message, "Invalid auth data");
      assert.equal("cause" in error, false);
      assert.equal(JSON.stringify(error).includes(secret), false);
      return true;
    });
    assert.equal(calls, 0);
  }
});

test("login and register reject malformed session credentials at the response boundary", async () => {
  const badHeaders = ["Bearer ", "Bearer  abc", "Bearer abc\nInjected", "Bearer abc\n", "Bearer Bearer abc", "Bearer abc=def", "Bearer abc\\def"];
  const badTokens = ["", " ", "abc\n", "abc=def", "abc\\def"];
  for (const method of ["login", "register"] as const) {
    for (const auth_data of badHeaders) {
      const api = createAccountApi({ fetchImpl: async () => jsonResponse({
        ...successSession, data: { ...successSession.data, auth_data },
      }) });
      await assert.rejects(api[method]({ email: "fixture@example.test", password: "fixture-password" }), hasCode("INVALID_RESPONSE"));
    }
    for (const token of badTokens) {
      const api = createAccountApi({ fetchImpl: async () => jsonResponse({
        ...successSession, data: { ...successSession.data, token },
      }) });
      await assert.rejects(api[method]({ email: "fixture@example.test", password: "fixture-password" }), hasCode("INVALID_RESPONSE"));
    }
  }
});

test("auth provider is read once per request, including session changes", async () => {
  let value: string | null = "Bearer first-session";
  let reads = 0;
  const headers: string[] = [];
  const api = createAccountApi({
    getAuthData: () => { reads++; return value; },
    fetchImpl: async (_input, init) => {
      headers.push(new Headers(init?.headers).get("Authorization")!);
      return jsonResponse(accountSummary);
    },
  });
  await api.getAccountSummary();
  value = "Bearer second-session";
  await api.getAccountSummary();
  value = null;
  await assert.rejects(api.getAccountSummary(), hasCode("AUTH_REQUIRED"));
  assert.equal(reads, 3);
  assert.deepEqual(headers, ["Bearer first-session", "Bearer second-session"]);
});

test("numbers: negative status allowed; negative or fractional fields rejected", async () => {
  const apiWith = (data: unknown) =>
    createAccountApi({ fetchImpl: async () => jsonResponse(data), getAuthData: () => AUTH });

  const ok = await apiWith({
    id: "u1",
    email: "a@b.c",
    status: -1,
    is_admin: false,
    balance_minor: 0,
    traffic_limit_bytes: 10,
    traffic_used_bytes: 5,
    expires_at: null,
  }).getAccountSummary();
  assert.equal(ok.status, -1);
  assert.equal(ok.expires_at, null);

  await assert.rejects(
    apiWith({
      id: "u1",
      email: "a@b.c",
      status: 1,
      is_admin: false,
      balance_minor: 0,
      traffic_limit_bytes: 10,
      traffic_used_bytes: -5,
      expires_at: null,
    }).getAccountSummary(),
    hasCode("INVALID_RESPONSE"),
  );
  await assert.rejects(
    apiWith({
      id: "u1",
      email: "a@b.c",
      status: 1.5,
      is_admin: false,
      balance_minor: 0,
      traffic_limit_bytes: 10,
      traffic_used_bytes: 5,
      expires_at: null,
    }).getAccountSummary(),
    hasCode("INVALID_RESPONSE"),
  );
  await assert.rejects(
    apiWith({
      status: "success",
      message: "ok",
      data: [{ u: -1, d: 1, record_at: 1, server_rate: "1.00" }],
      error: null,
    }).getTrafficLog(),
    hasCode("INVALID_RESPONSE"),
  );
});
