/**
 * @sevenboard/api 最小验收测试（node:test，标准 API，无需外部测试框架）。
 * 运行方式：node --experimental-strip-types tests/account.test.ts
 * 注意：本文件由主 Agent 负责运行；子 Agent 不执行测试。
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  createAccountApi,
  AccountApiError,
  MAX_RESPONSE_BYTES,
  type FetchLike,
} from "../src/index.ts";

function jsonResponse(value: unknown, status = 200): Response {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

const successSession = {
  status: "success",
  message: "操作成功",
  data: { token: "tok-1", auth_data: "Bearer tok-1", is_admin: false },
  error: null,
};

test("login: exact path/body and success shape", async () => {
  const calls: Array<{ url: string; method?: string; body?: string; headers: Record<string, string>; credentials?: RequestCredentials; cache?: RequestCache; redirect?: RequestRedirect }> = [];
  const fetchImpl: FetchLike = async (input, init = {}) => {
    calls.push({
      url: String(input),
      method: init.method,
      body: typeof init.body === "string" ? init.body : undefined,
      headers: (init.headers ?? {}) as Record<string, string>,
      credentials: init.credentials,
      cache: init.cache,
      redirect: init.redirect,
    });
    return jsonResponse(successSession);
  };
  const api = createAccountApi({ fetchImpl });
  const session = await api.login({ email: "user@example.com", password: "s3cr3t!" });

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/passport/auth/login");
  assert.equal(calls[0].method, "POST");
  assert.equal(calls[0].credentials, "same-origin");
  assert.equal(calls[0].cache, "no-store");
  assert.equal(calls[0].redirect, "error");
  assert.equal(calls[0].headers["Content-Type"], "application/json");
  assert.equal(calls[0].headers["Accept"], "application/json");
  assert.deepEqual(JSON.parse(calls[0].body ?? "{}"), {
    email: "user@example.com",
    password: "s3cr3t!",
  });
  assert.deepEqual(session, successSession.data);
});

test("register: forwards all provided fields", async () => {
  let capturedBody: string | undefined;
  const fetchImpl: FetchLike = async (_input, init) => {
    capturedBody = typeof init?.body === "string" ? init.body : undefined;
    return jsonResponse({
      status: "success",
      message: "ok",
      data: { token: "t", auth_data: "Bearer t", is_admin: true },
      error: null,
    });
  };
  const api = createAccountApi({ fetchImpl });
  const session = await api.register({
    email: "a@b.c",
    password: "p@ssw0rd",
    invite_code: "INV7",
    email_code: "654321",
  });
  assert.deepEqual(JSON.parse(capturedBody ?? "{}"), {
    email: "a@b.c",
    password: "p@ssw0rd",
    invite_code: "INV7",
    email_code: "654321",
  });
  assert.equal(session.is_admin, true);
});

test("resetPassword and sendEmailVerify resolve true on exact paths", async () => {
  const urls: string[] = [];
  const fetchImpl: FetchLike = async (input) => {
    urls.push(String(input));
    return jsonResponse({ status: "success", message: "ok", data: true, error: null });
  };
  const api = createAccountApi({ fetchImpl });
  assert.equal(
    await api.resetPassword({ email: "a@b.c", password: "newpass1", email_code: "111111" }),
    true,
  );
  assert.equal(await api.sendEmailVerify({ email: "a@b.c" }), true);
  assert.deepEqual(urls, [
    "/api/v1/passport/auth/forget",
    "/api/v1/passport/comm/sendEmailVerify",
  ]);
});

test("422 business error: keeps safe server message, secrets redacted", async () => {
  const password = "super-secret-123";
  const fetchImpl: FetchLike = async () =>
    jsonResponse(
      { status: "fail", message: `密码不能为 ${password}`, data: null, error: `密码不能为 ${password}` },
      422,
    );
  const api = createAccountApi({ fetchImpl });
  await assert.rejects(api.login({ email: "a@b.c", password }), (err: unknown) => {
    assert.ok(err instanceof AccountApiError);
    assert.equal(err.code, "HTTP_ERROR");
    assert.equal(err.status, 422);
    assert.ok(!err.message.includes(password), `leaked password: ${err.message}`);
    assert.ok(err.message.includes("[redacted]"));
    return true;
  });
});

test("422 error with HTML/stack content is replaced by a safe generic message", async () => {
  const fetchImpl: FetchLike = async () =>
    jsonResponse(
      { status: "fail", message: "Error: boom\n at fn (/srv/app/main.js:12:3)", data: null, error: "x" },
      422,
    );
  const api = createAccountApi({ fetchImpl });
  await assert.rejects(api.login({ email: "a@b.c", password: "pw" }), (err: unknown) => {
    assert.ok(err instanceof AccountApiError);
    assert.equal(err.status, 422);
    assert.ok(!err.message.includes("/srv/app"), `leaked stack: ${err.message}`);
    assert.ok(err.message.length > 0);
    return true;
  });
});

test("HTTP 200 with data:false is rejected, not a fake success", async () => {
  const fetchImpl: FetchLike = async () =>
    jsonResponse({ status: "success", message: "ok", data: false, error: null });
  const api = createAccountApi({ fetchImpl });
  await assert.rejects(api.sendEmailVerify({ email: "a@b.c" }), (err: unknown) => {
    assert.ok(err instanceof AccountApiError);
    assert.equal(err.code, "INVALID_RESPONSE");
    return true;
  });
});

test("network errors are masked", async () => {
  const fetchImpl: FetchLike = async () => {
    throw new Error("connect ECONNREFUSED 10.0.0.5:8080 (internal)");
  };
  const api = createAccountApi({ fetchImpl });
  await assert.rejects(api.login({ email: "a@b.c", password: "pw" }), (err: unknown) => {
    assert.ok(err instanceof AccountApiError);
    assert.equal(err.code, "NETWORK_ERROR");
    assert.equal(err.message, "Network request failed");
    return true;
  });
});

test("timeout aborts and surfaces TIMEOUT", async () => {
  const fetchImpl: FetchLike = (_input, init) =>
    new Promise<Response>((_resolve, reject) => {
      const signal = init?.signal;
      if (signal?.aborted) {
        reject(new DOMException("Aborted", "AbortError"));
        return;
      }
      signal?.addEventListener(
        "abort",
        () => reject(new DOMException("Aborted", "AbortError")),
        { once: true },
      );
    });
  const api = createAccountApi({ fetchImpl, timeoutMs: 30 });
  await assert.rejects(api.login({ email: "a@b.c", password: "pw" }), (err: unknown) => {
    assert.ok(err instanceof AccountApiError);
    assert.equal(err.code, "TIMEOUT");
    assert.ok(!err.message.includes("Aborted"));
    return true;
  });
});

test("corrupted JSON on HTTP 200 is rejected", async () => {
  const fetchImpl: FetchLike = async () =>
    new Response("<html>not json</html>", { status: 200 });
  const api = createAccountApi({ fetchImpl });
  await assert.rejects(api.getGuestConfig(), (err: unknown) => {
    assert.ok(err instanceof AccountApiError);
    assert.equal(err.code, "INVALID_RESPONSE");
    return true;
  });
});

test("HTTP 200 session missing auth_data is rejected", async () => {
  const fetchImpl: FetchLike = async () =>
    jsonResponse({
      status: "success",
      message: "ok",
      data: { token: "t", is_admin: false },
      error: null,
    });
  const api = createAccountApi({ fetchImpl });
  await assert.rejects(api.login({ email: "a@b.c", password: "pw" }), (err: unknown) => {
    assert.ok(err instanceof AccountApiError);
    assert.equal(err.code, "INVALID_RESPONSE");
    assert.ok(err.message.includes("auth_data"));
    return true;
  });
});

test("getGuestConfig: GET exact path, no body, validates and returns config", async () => {
  const calls: Array<{ url: string; method?: string; body?: string }> = [];
  // 后端实际返回的字段子集
  const config = {
    tos_url: null,
    is_email_verify: 1,
    is_invite_force: 0,
    email_whitelist_suffix: 0,
    is_recaptcha: 0,
    recaptcha_site_key: null,
    app_description: "7Board",
    app_url: null,
    logo: "https://cdn.example.com/logo.png",
  };
  const fetchImpl: FetchLike = async (input, init) => {
    calls.push({
      url: String(input),
      method: init?.method,
      body: typeof init?.body === "string" ? init.body : undefined,
    });
    return jsonResponse({ status: "success", message: "ok", data: config, error: null });
  };
  const api = createAccountApi({ fetchImpl });
  const result = await api.getGuestConfig();

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/api/v1/guest/comm/config");
  assert.equal(calls[0].method, "GET");
  assert.equal(calls[0].body, undefined);
  assert.deepEqual(result, config);
  assert.equal(result.email_whitelist_suffix, 0);
});

test("responses larger than 1 MiB are rejected", async () => {
  const big = JSON.stringify({
    status: "success",
    message: "x".repeat(MAX_RESPONSE_BYTES + 100),
    data: true,
    error: null,
  });
  const fetchImpl: FetchLike = async () => new Response(big, { status: 200 });
  const api = createAccountApi({ fetchImpl });
  await assert.rejects(api.sendEmailVerify({ email: "a@b.c" }), (err: unknown) => {
    assert.ok(err instanceof AccountApiError);
    assert.equal(err.code, "RESPONSE_TOO_LARGE");
    return true;
  });
});

test("baseUrl validation rejects invalid bases and accepts valid ones", () => {
  assert.throws(
    () => createAccountApi({ baseUrl: "http://user:pass@x.example/api" }),
    (err: unknown) => err instanceof AccountApiError && err.code === "INVALID_BASE_URL",
  );
  assert.throws(
    () => createAccountApi({ baseUrl: "ftp://x.example/api" }),
    (err: unknown) => err instanceof AccountApiError && err.code === "INVALID_BASE_URL",
  );
  assert.throws(
    () => createAccountApi({ baseUrl: "/api/v1?token=abc" }),
    (err: unknown) => err instanceof AccountApiError && err.code === "INVALID_BASE_URL",
  );
  assert.throws(
    () => createAccountApi({ baseUrl: "api/v1" }),
    (err: unknown) => err instanceof AccountApiError && err.code === "INVALID_BASE_URL",
  );
  assert.doesNotThrow(() => createAccountApi({ baseUrl: "https://x.example/api/v1" }));
  assert.doesNotThrow(() => createAccountApi({ baseUrl: "/api/v1/" }));
});