/**
 * @sevenboard/admin-api 测试（node:test + mock fetch，自包含）。
 * 运行方式（由主 Agent 负责）：node --experimental-strip-types --test packages/admin-api/tests/*.test.ts
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import { createAdminApi, AdminApiError, type FetchLike } from "../src/index.ts";

interface Recorded {
  url: string;
  method: string;
  headers: Record<string, string>;
  body: string | undefined;
}

function jsonResponse(value: unknown, status = 200): Response {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

/** 每次调用按序返回一个响应，并记录请求。 */
function mockFetch(responses: Array<Response | (() => Response | Promise<Response>)>) {
  const calls: Recorded[] = [];
  let i = 0;
  const fetchImpl: FetchLike = async (input, init) => {
    calls.push({
      url: String(input),
      method: String(init?.method),
      headers: { ...((init?.headers as Record<string, string>) ?? {}) },
      body: typeof init?.body === "string" ? init.body : undefined,
    });
    const next = responses[Math.min(i++, responses.length - 1)];
    // Keep the fixture response reusable when a test intentionally repeats a request.
    return typeof next === "function" ? next() : next.clone();
  };
  return { calls, fetchImpl };
}

const isErr =
  (pred: (e: AdminApiError) => boolean) =>
  (error: unknown): boolean =>
    error instanceof AdminApiError && pred(error);

const TOKEN = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
const PASSWORD = "p@ssw0rd-SECRET-xyz";

const loginBody = { token: TOKEN, token_type: "Bearer", expires_in: 28800, admin_id: 7 };
const meBody = { id: 7, email: "admin@example.com", display_name: "Admin", roles: ["owner"] };
const summaryBody = {
  generated_at: "2026-10-16 10:00:00+00",
  users: { total: 10, admins: 1 },
  subscriptions: { active_or_pending: 4 },
  plans: { active: 3 },
  orders: { total: 9 },
  fabric: { logical_nodes: 2, members: 5, online_members: 4, online_sessions: 12, online_users: 8 },
  traffic: { batches: 6, ledger_entries: 20, up_bytes: 1000, down_bytes: 5000, last_batch_at: null },
  legacy_samples: { traffic: 100, machine_load: 50 },
};
const capsBody = {
  runtime: "rust",
  database: "postgresql",
  api_namespace: "/api/v1",
  legacy_xboard_compatibility: true,
  features: { users: { read: true, write: true }, audit: { read: true, write: false } },
  bounded_page_limit: 200,
  node_report_key_required: true,
};
const schemaBody = {
  schema: "public",
  table_count: 1,
  column_count: 1,
  truncated: false,
  columns: [
    { table: "users", column: "id", data_type: "uuid", udt: "uuid", nullable: false, position: 1 },
  ],
};
const auditBody = {
  items: [
    {
      id: 42,
      request_id: null,
      actor_admin_id: 7,
      action: "node.create",
      resource_type: "logical_node",
      resource_id: "abc",
      outcome: "success",
      details: { password: "[redacted]" },
      created_at: "2026-10-16 09:00:00+00",
    },
  ],
  next_cursor: 42,
  limit: 50,
};

test("login posts JSON body to /admin/login without Authorization and parses session", async () => {
  const { calls, fetchImpl } = mockFetch([jsonResponse(loginBody)]);
  const api = createAdminApi({ fetchImpl });
  const session = await api.login({ email: "admin@example.com", password: PASSWORD });
  assert.deepEqual(session, loginBody);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/admin/login");
  assert.equal(calls[0].method, "POST");
  assert.equal(calls[0].headers.Authorization, undefined);
  assert.equal(calls[0].headers["Content-Type"], "application/json");
  assert.deepEqual(JSON.parse(calls[0].body!), {
    email: "admin@example.com",
    password: PASSWORD,
  });
  assert.equal(api.hasToken(), true);
});

test("login never sends a previously injected Authorization header", async () => {
  const { calls, fetchImpl } = mockFetch([jsonResponse(loginBody)]);
  const api = createAdminApi({ fetchImpl, token: "stale-token" });
  await api.login({ email: "a@b.co", password: PASSWORD });
  assert.equal(calls[0].headers.Authorization, undefined);
});

test("login rejects empty input before any request", async () => {
  const { calls, fetchImpl } = mockFetch([jsonResponse(loginBody)]);
  const api = createAdminApi({ fetchImpl });
  await assert.rejects(
    api.login({ email: "", password: "x" }),
    isErr((e) => e.kind === "client" && e.code === "invalid_credentials_input"),
  );
  await assert.rejects(api.login({ email: "a@b.co", password: "" }));
  assert.equal(calls.length, 0);
});

test("authenticated methods use GET with Bearer token and correct paths", async () => {
  const { calls, fetchImpl } = mockFetch([
    jsonResponse(meBody),
    jsonResponse(summaryBody),
    jsonResponse(capsBody),
    jsonResponse(schemaBody),
    jsonResponse(auditBody),
  ]);
  const api = createAdminApi({ fetchImpl, baseUrl: "https://panel.example.com/api/v1/" });
  api.setToken(TOKEN);

  assert.deepEqual(await api.me(), meBody);
  assert.deepEqual(await api.summary(), summaryBody);
  assert.deepEqual(await api.capabilities(), capsBody);
  assert.deepEqual(await api.schema(), schemaBody);
  assert.deepEqual(await api.audit(), auditBody);

  assert.deepEqual(
    calls.map((c) => c.url),
    [
      "https://panel.example.com/api/v1/admin/me",
      "https://panel.example.com/api/v1/admin/summary",
      "https://panel.example.com/api/v1/admin/capabilities",
      "https://panel.example.com/api/v1/admin/schema",
      "https://panel.example.com/api/v1/admin/audit",
    ],
  );
  for (const call of calls) {
    assert.equal(call.method, "GET");
    assert.equal(call.headers.Authorization, `Bearer ${TOKEN}`);
    assert.equal(call.body, undefined);
  }
});

test("audit builds limit and cursor query parameters", async () => {
  const { calls, fetchImpl } = mockFetch([jsonResponse(auditBody)]);
  const api = createAdminApi({ fetchImpl, token: TOKEN });
  await api.audit({ limit: 25, cursor: 42 });
  await api.audit({ cursor: "99" });
  await api.audit({ limit: 200, cursor: null });
  assert.deepEqual(
    calls.map((c) => c.url),
    [
      "/api/v1/admin/audit?limit=25&cursor=42",
      "/api/v1/admin/audit?cursor=99",
      "/api/v1/admin/audit?limit=200",
    ],
  );
});

test("audit validates limit and cursor locally without sending a request", async () => {
  const { calls, fetchImpl } = mockFetch([jsonResponse(auditBody)]);
  const api = createAdminApi({ fetchImpl, token: TOKEN });
  for (const query of [
    { limit: 0 },
    { limit: 201 },
    { limit: 1.5 },
    { cursor: "abc" },
    { cursor: "1&limit=1" },
    { cursor: -3 },
    { cursor: "0" },
  ]) {
    await assert.rejects(api.audit(query), isErr((e) => e.kind === "client"));
  }
  assert.equal(calls.length, 0);
});

test("audit page exposes null next_cursor at the end", async () => {
  const { fetchImpl } = mockFetch([jsonResponse({ items: [], next_cursor: null, limit: 50 })]);
  const api = createAdminApi({ fetchImpl, token: TOKEN });
  const page = await api.audit();
  assert.deepEqual(page, { items: [], next_cursor: null, limit: 50 });
});

test("missing token fails locally with admin_auth_required and sends nothing", async () => {
  const { calls, fetchImpl } = mockFetch([jsonResponse(meBody)]);
  const api = createAdminApi({ fetchImpl });
  await assert.rejects(
    api.me(),
    isErr((e) => e.kind === "client" && e.code === "admin_auth_required" && e.status === 0),
  );
  assert.equal(calls.length, 0);
});

test("token injection and clearing; invalid tokens are rejected", async () => {
  const { calls, fetchImpl } = mockFetch([jsonResponse(meBody), jsonResponse(meBody)]);
  const api = createAdminApi({ fetchImpl });
  assert.equal(api.hasToken(), false);
  api.setToken("tok-1");
  assert.equal(api.hasToken(), true);
  await api.me();
  assert.equal(calls[0].headers.Authorization, "Bearer tok-1");
  api.clearToken();
  assert.equal(api.hasToken(), false);
  await assert.rejects(api.me(), isErr((e) => e.code === "admin_auth_required"));
  assert.equal(calls.length, 1);

  for (const bad of ["", "has space", "line\nbreak", "Bearer x y"]) {
    assert.throws(() => api.setToken(bad), isErr((e) => e.code === "invalid_token"));
  }
  assert.throws(() => createAdminApi({ token: "bad token" }), isErr((e) => e.code === "invalid_token"));
});

test("getToken callback is authoritative and is read per request", async () => {
  const { calls, fetchImpl } = mockFetch([jsonResponse(meBody), jsonResponse(meBody)]);
  let external: string | null = "ext-1";
  const api = createAdminApi({ fetchImpl, token: "mem-1", getToken: () => external });
  await api.me();
  external = "ext-2";
  await api.me();
  assert.equal(calls[0].headers.Authorization, "Bearer ext-1");
  assert.equal(calls[1].headers.Authorization, "Bearer ext-2");

  external = null;
  await assert.rejects(api.me(), isErr((e) => e.code === "admin_auth_required"));
  assert.equal(calls.length, 2);
});

test("two clients keep tokens isolated from each other", async () => {
  const a = mockFetch([jsonResponse(meBody)]);
  const b = mockFetch([jsonResponse(meBody)]);
  const apiA = createAdminApi({ fetchImpl: a.fetchImpl, token: "token-a" });
  const apiB = createAdminApi({ fetchImpl: b.fetchImpl });
  assert.equal(apiB.hasToken(), false);
  await apiA.me();
  apiA.clearToken();
  assert.equal(apiA.hasToken(), false);
  await assert.rejects(apiB.me(), isErr((e) => e.code === "admin_auth_required"));
  assert.equal(b.calls.length, 0);
});

test("default no persistence: no storage or cookie access during login/logout", async () => {
  const g = globalThis as Record<string, unknown>;
  const touched: string[] = [];
  const trap = (name: string) =>
    new Proxy(
      {},
      {
        get() {
          touched.push(name);
          return undefined;
        },
      },
    );
  const saved = { localStorage: g.localStorage, sessionStorage: g.sessionStorage, document: g.document };
  g.localStorage = trap("localStorage");
  g.sessionStorage = trap("sessionStorage");
  g.document = trap("document");
  try {
    const { fetchImpl } = mockFetch([jsonResponse(loginBody), jsonResponse({ revoked: true })]);
    const api = createAdminApi({ fetchImpl });
    await api.login({ email: "a@b.co", password: PASSWORD });
    await api.logout();
  } finally {
    g.localStorage = saved.localStorage;
    g.sessionStorage = saved.sessionStorage;
    g.document = saved.document;
  }
  assert.deepEqual(touched, []);
});

test("requests omit credentials/cookies and disable caching", async () => {
  const seen: RequestInit[] = [];
  const fetchImpl: FetchLike = async (_input, init) => {
    seen.push(init ?? {});
    return jsonResponse(meBody);
  };
  const api = createAdminApi({ fetchImpl, token: TOKEN });
  await api.me();
  assert.equal(seen[0].credentials, "omit");
  assert.equal(seen[0].cache, "no-store");
  assert.equal(seen[0].redirect, "error");
});

test("logout posts with Bearer, clears token on success", async () => {
  const { calls, fetchImpl } = mockFetch([jsonResponse({ revoked: true })]);
  const api = createAdminApi({ fetchImpl, token: TOKEN });
  const result = await api.logout();
  assert.deepEqual(result, { revoked: true });
  assert.equal(calls[0].url, "/api/v1/admin/logout");
  assert.equal(calls[0].method, "POST");
  assert.equal(calls[0].headers.Authorization, `Bearer ${TOKEN}`);
  assert.equal(calls[0].body, undefined);
  assert.equal(api.hasToken(), false);
});

test("logout clears token on 401 but keeps it on 503", async () => {
  const unauth = mockFetch([jsonResponse({ error: "admin_session_invalid" }, 401)]);
  const apiA = createAdminApi({ fetchImpl: unauth.fetchImpl, token: TOKEN });
  await assert.rejects(apiA.logout(), isErr((e) => e.status === 401));
  assert.equal(apiA.hasToken(), false);

  const down = mockFetch([jsonResponse({ error: "database_unavailable" }, 503)]);
  const apiB = createAdminApi({ fetchImpl: down.fetchImpl, token: TOKEN });
  await assert.rejects(apiB.logout(), isErr((e) => e.status === 503));
  assert.equal(apiB.hasToken(), true);
});

test("error mapping: 401/403/409/422/503 distinguished with stable codes", async () => {
  const cases: Array<[number, string, string, (e: AdminApiError) => boolean]> = [
    [401, "admin_session_invalid", "unauthorized", (e) => e.isUnauthorized],
    [403, "forbidden", "forbidden", (e) => e.isForbidden],
    [409, "node_version_conflict", "conflict", (e) => e.isConflict],
    [422, "traffic_user_unknown", "unprocessable", (e) => e.isUnprocessable],
    [503, "database_unavailable", "unavailable", (e) => e.isUnavailable],
  ];
  for (const [status, code, kind, flag] of cases) {
    const { fetchImpl } = mockFetch([jsonResponse({ error: code }, status)]);
    const api = createAdminApi({ fetchImpl, token: TOKEN });
    await assert.rejects(
      api.summary(),
      isErr((e) => e.status === status && e.code === code && e.kind === kind && flag(e)),
    );
  }
});

test("error mapping: field, 429, other 4xx/5xx, non-JSON and unsafe codes", async () => {
  const field = mockFetch([jsonResponse({ error: "protocol_policy_unknown_field", field: "colour" }, 422)]);
  await assert.rejects(
    createAdminApi({ fetchImpl: field.fetchImpl, token: TOKEN }).me(),
    isErr((e) => e.field === "colour" && e.code === "protocol_policy_unknown_field"),
  );

  const limited = mockFetch([jsonResponse({ error: "too_many_attempts" }, 429)]);
  await assert.rejects(
    createAdminApi({ fetchImpl: limited.fetchImpl }).login({ email: "a@b.co", password: PASSWORD }),
    isErr((e) => e.kind === "rate_limited" && e.status === 429),
  );

  const bad = mockFetch([jsonResponse({ error: "x" }, 400)]);
  await assert.rejects(
    createAdminApi({ fetchImpl: bad.fetchImpl, token: TOKEN }).me(),
    isErr((e) => e.kind === "bad_request"),
  );

  const boom = mockFetch([jsonResponse({ error: "session_generation_failed" }, 500)]);
  await assert.rejects(
    createAdminApi({ fetchImpl: boom.fetchImpl, token: TOKEN }).me(),
    isErr((e) => e.kind === "server_error" && e.code === "session_generation_failed"),
  );

  const html = mockFetch([new Response("<html>oops</html>", { status: 502 })]);
  await assert.rejects(
    createAdminApi({ fetchImpl: html.fetchImpl, token: TOKEN }).me(),
    isErr((e) => e.status === 502 && e.code === "http_502" && e.kind === "server_error"),
  );

  const unsafe = mockFetch([jsonResponse({ error: "SELECT * FROM users; host=10.0.0.1 password" }, 503)]);
  await assert.rejects(
    createAdminApi({ fetchImpl: unsafe.fetchImpl, token: TOKEN }).me(),
    isErr((e) => e.code === "http_503" && !e.message.includes("SELECT")),
  );
});

test("login failure keeps no token and error never leaks password or token", async () => {
  const { fetchImpl } = mockFetch([jsonResponse({ error: "invalid_credentials" }, 401)]);
  const api = createAdminApi({ fetchImpl, token: TOKEN });
  let caught: unknown;
  try {
    await api.login({ email: "admin@example.com", password: PASSWORD });
  } catch (error) {
    caught = error;
  }
  assert.ok(caught instanceof AdminApiError);
  const dump = [
    caught.message,
    caught.stack ?? "",
    JSON.stringify(caught),
    JSON.stringify(Object.fromEntries(Object.entries(caught))),
  ].join("\n");
  assert.ok(!dump.includes(PASSWORD));
  assert.ok(!dump.includes(TOKEN));
  assert.ok(!dump.includes("Bearer"));
  assert.equal(caught.code, "invalid_credentials");
});

test("errors never include Authorization/token even when the server echoes them", async () => {
  const { fetchImpl } = mockFetch([
    jsonResponse({ error: "admin_session_invalid", token: TOKEN, authorization: `Bearer ${TOKEN}` }, 401),
  ]);
  const api = createAdminApi({ fetchImpl, token: TOKEN });
  let caught: unknown;
  try {
    await api.me();
  } catch (error) {
    caught = error;
  }
  assert.ok(caught instanceof AdminApiError);
  const dump = `${caught.message}\n${caught.stack}\n${JSON.stringify(caught)}`;
  assert.ok(!dump.includes(TOKEN));
});

test("schema contents never appear in thrown errors", async () => {
  const secret = "secret_table_name_zzz";
  const { fetchImpl } = mockFetch([
    jsonResponse({ schema: "public", table_count: "bad", columns: [{ table: secret }] }),
  ]);
  const api = createAdminApi({ fetchImpl, token: TOKEN });
  let caught: unknown;
  try {
    await api.schema();
  } catch (error) {
    caught = error;
  }
  assert.ok(caught instanceof AdminApiError);
  assert.equal(caught.kind, "invalid_response");
  assert.ok(!`${caught.message}${caught.stack}${JSON.stringify(caught)}`.includes(secret));
});

test("malformed success bodies raise invalid_response", async () => {
  const bodies: Array<[string, (api: ReturnType<typeof createAdminApi>) => Promise<unknown>, unknown]> = [
    ["me", (a) => a.me(), { id: "7", email: "x", display_name: "y", roles: [] }],
    ["me-roles", (a) => a.me(), { id: 7, email: "x", display_name: "y", roles: [1] }],
    ["summary", (a) => a.summary(), { users: {} }],
    ["caps", (a) => a.capabilities(), { ...capsBody, features: { users: { read: 1, write: true } } }],
    ["audit", (a) => a.audit(), { items: [{ id: "1" }], next_cursor: null, limit: 50 }],
    ["audit-cursor", (a) => a.audit(), { items: [], next_cursor: "5", limit: 50 }],
    ["array", (a) => a.me(), []],
    ["null", (a) => a.me(), null],
  ];
  for (const [name, call, body] of bodies) {
    const { fetchImpl } = mockFetch([jsonResponse(body)]);
    const api = createAdminApi({ fetchImpl, token: TOKEN });
    await assert.rejects(call(api), isErr((e) => e.kind === "invalid_response"), name);
  }
  const noJson = mockFetch([new Response("not json", { status: 200 })]);
  await assert.rejects(
    createAdminApi({ fetchImpl: noJson.fetchImpl, token: TOKEN }).me(),
    isErr((e) => e.kind === "invalid_response"),
  );
});

test("login rejects a response with an invalid token and stores nothing", async () => {
  const { fetchImpl } = mockFetch([jsonResponse({ ...loginBody, token: "bad token" })]);
  const api = createAdminApi({ fetchImpl });
  await assert.rejects(
    api.login({ email: "a@b.co", password: PASSWORD }),
    isErr((e) => e.kind === "invalid_response"),
  );
  assert.equal(api.hasToken(), false);
});

test("network failure, timeout and abort map to distinct kinds", async () => {
  const failing: FetchLike = async () => {
    throw new TypeError(`connect failed Bearer ${TOKEN}`);
  };
  let caught: unknown;
  try {
    await createAdminApi({ fetchImpl: failing, token: TOKEN }).me();
  } catch (error) {
    caught = error;
  }
  assert.ok(caught instanceof AdminApiError);
  assert.equal(caught.kind, "network");
  assert.ok(!`${caught.message}${caught.stack}`.includes(TOKEN));

  const hanging: FetchLike = (_input, init) =>
    new Promise((_resolve, reject) => {
      init?.signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")));
    });
  await assert.rejects(
    createAdminApi({ fetchImpl: hanging, token: TOKEN, timeoutMs: 20 }).me(),
    isErr((e) => e.kind === "timeout"),
  );

  const controller = new AbortController();
  const pending = createAdminApi({ fetchImpl: hanging, token: TOKEN }).me({ signal: controller.signal });
  controller.abort();
  await assert.rejects(pending, isErr((e) => e.kind === "aborted"));
});

test("oversized responses are rejected", async () => {
  const big = new Response("x".repeat(10), {
    status: 200,
    headers: { "content-length": String(64 * 1024 * 1024) },
  });
  const { fetchImpl } = mockFetch([big]);
  await assert.rejects(
    createAdminApi({ fetchImpl, token: TOKEN }).me(),
    isErr((e) => e.kind === "invalid_response" && e.code === "response_too_large"),
  );
});

test("invalid baseUrl is rejected", () => {
  assert.throws(() => createAdminApi({ baseUrl: "javascript:alert(1)" }), isErr((e) => e.code === "invalid_base_url"));
  assert.throws(() => createAdminApi({ baseUrl: "//evil.example.com" }), isErr((e) => e.code === "invalid_base_url"));
  assert.throws(() => createAdminApi({ baseUrl: "api/v1" }), isErr((e) => e.code === "invalid_base_url"));
});
