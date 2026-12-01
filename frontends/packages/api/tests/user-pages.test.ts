/**
 * @sevenboard/api 用户端扩展页方法（知识库/工单/邀请/礼品卡/个人中心/快捷登录）测试。
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import { createAccountApi, AccountApiError, type FetchLike } from "../src/index.ts";

const AUTH = "Bearer tok-1";
const ok = (data: unknown) => ({ status: "success", message: "操作成功", data, error: null });
function jsonResponse(value: unknown, status = 200): Response {
  return new Response(JSON.stringify(value), { status, headers: { "Content-Type": "application/json" } });
}
type Call = { url: string; method: string; body: unknown; headers: Record<string, string> };
function harness(routes: Record<string, (call: Call) => Response>) {
  const calls: Call[] = [];
  const fetchImpl: FetchLike = async (input, init) => {
    const url = String(input);
    const call: Call = {
      url,
      method: init?.method ?? "GET",
      body: init?.body ? JSON.parse(String(init.body)) : undefined,
      headers: (init?.headers ?? {}) as Record<string, string>,
    };
    calls.push(call);
    const key = `${call.method} ${url.split("?")[0]}`;
    const handler = routes[key];
    if (!handler) throw new Error(`unexpected ${key}`);
    return handler(call);
  };
  return { calls, api: createAccountApi({ fetchImpl, getAuthData: () => AUTH }) };
}
const hasCode = (code: string) => (error: unknown) => error instanceof AccountApiError && error.code === code;

test("knowledge list/article/categories parse bounded shapes and encode queries", async () => {
  const article = { id: 1, category: "入门", title: "Clash", updated_at: 10 };
  const { api, calls } = harness({
    "GET /api/v1/user/knowledge/fetch": (call) =>
      jsonResponse(ok(call.url.includes("id=") ? { ...article, body: "<p>hi</p>" } : { 入门: [article] })),
    "GET /api/v1/user/knowledge/getCategory": () => jsonResponse(ok(["入门"])),
  });
  const groups = await api.getKnowledge({ keyword: "clash & co" });
  assert.equal(groups["入门"][0].title, "Clash");
  assert.ok(calls[0].url.endsWith("?keyword=clash+%26+co"));
  assert.equal((await api.getKnowledgeArticle(1)).body, "<p>hi</p>");
  assert.deepEqual(await api.getKnowledgeCategories(), ["入门"]);
  await assert.rejects(() => api.getKnowledgeArticle(0), hasCode("INVALID_PARAMS"));
  assert.equal(calls.length, 3);
});

test("tickets: list, detail, create, reply, close, withdraw send upstream bodies", async () => {
  const ticket = { id: 5, level: 1, reply_status: 0, status: 0, subject: "s", created_at: 1, updated_at: 2, message: null, user_id: "x" };
  const { api, calls } = harness({
    "GET /api/v1/user/ticket/fetch": (call) =>
      jsonResponse(ok(call.url.includes("id=5") ? { ...ticket, message: [{ id: 1, ticket_id: 5, is_me: true, message: "m", created_at: 1, updated_at: 1 }] } : [ticket])),
    "POST /api/v1/user/ticket/save": () => jsonResponse(ok(true)),
    "POST /api/v1/user/ticket/reply": () => jsonResponse(ok(true)),
    "POST /api/v1/user/ticket/close": () => jsonResponse(ok(true)),
    "POST /api/v1/user/ticket/withdraw": () => jsonResponse({ status: "fail", message: "当前系统要求的提现门槛佣金需为 100", data: null, error: null }, 422),
  });
  assert.equal((await api.getTickets())[0].message, null);
  assert.equal((await api.getTicket(5)).message?.[0].is_me, true);
  await api.createTicket({ subject: " 主题 ", level: 2, message: "内容" });
  assert.deepEqual(calls[2].body, { subject: "主题", level: 2, message: "内容" });
  await api.replyTicket(5, "again");
  assert.deepEqual(calls[3].body, { id: 5, message: "again" });
  await api.closeTicket(5);
  assert.deepEqual(calls[4].body, { id: 5 });
  await assert.rejects(
    () => api.withdrawCommission({ withdraw_method: "支付宝", withdraw_account: "a@b" }),
    (error: unknown) => error instanceof AccountApiError && error.status === 422 && error.message.includes("门槛"),
  );
  assert.deepEqual(calls[5].body, { withdraw_method: "支付宝", withdraw_account: "a@b" });
  await assert.rejects(() => api.createTicket({ subject: "", level: 0, message: "x" }), hasCode("INVALID_PARAMS"));
  await assert.rejects(() => api.createTicket({ subject: "a", level: 3 as 0, message: "x" }), hasCode("INVALID_PARAMS"));
  assert.equal(calls.length, 6);
});

test("invite overview, details paging, generate and transfer with idempotency key", async () => {
  const { api, calls } = harness({
    "GET /api/v1/user/invite/fetch": () => jsonResponse(ok({ codes: [{ user_id: 1, code: "ABCD1234", pv: 3, status: 0, created_at: 1, updated_at: 1 }], stat: [2, 1000, 50, 10, 900] })),
    "GET /api/v1/user/invite/save": () => jsonResponse(ok(true)),
    "GET /api/v1/user/invite/details": () => jsonResponse({ data: [{ id: 1, order_amount: 1000, trade_no: "T1", get_amount: 100, created_at: 9 }], total: 1 }),
    "POST /api/v1/user/transfer": () => jsonResponse(ok(true)),
    "GET /api/v1/user/comm/config": () => jsonResponse(ok({ is_telegram: 0, telegram_discuss_link: null, stripe_pk: null, withdraw_methods: ["支付宝"], withdraw_close: 0, currency: "CNY", currency_symbol: "¥", commission_distribution_enable: 0, commission_distribution_l1: null, commission_distribution_l2: null, commission_distribution_l3: null, commission_withdraw_limit: 100 })),
  });
  const invite = await api.getInvite();
  assert.deepEqual(invite.stat, [2, 1000, 50, 10, 900]);
  assert.equal(invite.codes[0].code, "ABCD1234");
  await api.generateInviteCode();
  const details = await api.getInviteDetails(2, 10);
  assert.ok(calls[2].url.endsWith("?current=2&page_size=10"));
  assert.equal(details.total, 1);
  await api.transferCommission(500, "key-1");
  assert.deepEqual(calls[3].body, { transfer_amount: 500 });
  assert.equal(calls[3].headers["idempotency-key"], "key-1");
  await assert.rejects(() => api.transferCommission(0), hasCode("INVALID_PARAMS"));
  await assert.rejects(() => api.transferCommission(1, "bad\nkey"), hasCode("INVALID_PARAMS"));
  assert.deepEqual((await api.getUserCommConfig()).withdraw_methods, ["支付宝"]);
});

test("gift card check, redeem and history", async () => {
  const { api } = harness({
    "POST /api/v1/user/gift-card/check": () => jsonResponse(ok({ code_info: { code: "GC", template: { name: "新年", type_name: "通用礼品卡" } }, reward_preview: { balance: 100 }, can_redeem: true, reason: null })),
    "POST /api/v1/user/gift-card/redeem": () => jsonResponse(ok({ message: "兑换成功！", rewards: { balance: 100 }, invite_rewards: null, template_name: "新年" })),
    "GET /api/v1/user/gift-card/history": () => jsonResponse({ data: [{ id: 1, code: "GC12****", template_name: "新年", template_type: 1, template_type_name: "通用礼品卡", rewards_given: { balance: 100 }, created_at: 3 }], pagination: { current_page: 1, per_page: 15, total: 1, last_page: 1 } }),
  });
  const check = await api.checkGiftCard("GC");
  assert.equal(check.can_redeem, true);
  assert.equal(check.template_name, "新年");
  assert.equal((await api.redeemGiftCard("GC")).message, "兑换成功！");
  const history = await api.getGiftCardHistory(1, 15);
  assert.equal(history.total, 1);
  assert.equal(history.data[0].code, "GC12****");
});

test("profile: password, remind, reset security, sessions, quick login, telegram not configured", async () => {
  const { api, calls } = harness({
    "POST /api/v1/user/changePassword": () => jsonResponse({ changed: true, revoked_sessions: 1 }),
    "POST /api/v1/user/update": () => jsonResponse(ok(true)),
    "GET /api/v1/user/resetSecurity": () => jsonResponse(ok("https://panel.example/api/v1/client/subscribe?token=new")),
    "GET /api/v1/user/getActiveSession": () => jsonResponse(ok([{ id: "s1", ip: null, user_agent: "", current: true, created_at: 1, expires_at: 2 }])),
    "POST /api/v1/user/removeActiveSession": () => jsonResponse(ok(true)),
    "POST /api/v1/user/getQuickLoginUrl": () => jsonResponse(ok("https://panel.example/#/login?verify=abc&redirect=dashboard")),
    "GET /api/v1/user/telegram/getBotInfo": () => jsonResponse({ status: "fail", message: "Telegram 机器人未配置", data: null, error: null }, 400),
  });
  await api.changePassword({ old_password: "old-password", new_password: "new-password" });
  await assert.rejects(() => api.changePassword({ old_password: "x", new_password: "short" }), hasCode("INVALID_PARAMS"));
  await api.updateRemind({ remind_expire: 0 });
  assert.deepEqual(calls[1].body, { remind_expire: 0 });
  await assert.rejects(() => api.updateRemind({}), hasCode("INVALID_PARAMS"));
  assert.ok((await api.resetSecurity()).endsWith("token=new"));
  assert.equal((await api.getActiveSessions())[0].current, true);
  await api.removeActiveSession("s1");
  assert.deepEqual(calls[4].body, { session_id: "s1" });
  assert.ok((await api.getQuickLoginUrl()).includes("verify=abc"));
  await assert.rejects(() => api.getTelegramBotInfo(), (e: unknown) => e instanceof AccountApiError && e.status === 400 && e.message.includes("未配置"));
});

test("token2Login and mail link are public and never send Authorization", async () => {
  const seen: Record<string, string>[] = [];
  const fetchImpl: FetchLike = async (input, init) => {
    seen.push((init?.headers ?? {}) as Record<string, string>);
    const url = String(input);
    if (url.includes("token2Login")) {
      assert.ok(url.endsWith("?verify=abc%26x"));
      return jsonResponse({ data: { token: "t", auth_data: "Bearer s", is_admin: false } });
    }
    return jsonResponse(ok(true));
  };
  const api = createAccountApi({ fetchImpl });
  const session = await api.token2Login("abc&x");
  assert.equal(session.auth_data, "Bearer s");
  assert.equal(await api.loginWithMailLink({ email: "a@b.c" }), true);
  assert.ok(seen.every((headers) => !("Authorization" in headers)));
  const failing = createAccountApi({ fetchImpl: async () => jsonResponse({ message: "令牌有误" }, 400) });
  await assert.rejects(() => failing.token2Login("abc"), (e: unknown) => e instanceof AccountApiError && e.status === 400);
});
