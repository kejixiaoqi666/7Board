# XBoard 功能对照矩阵（7Board 对等验收依据）

> **⚠️ 历史文档，勿当最新事实。** 本文件为历史记录：其中的旧日期、完成比例、134/177 条计数与新包自动覆盖建议均不可再作最新口径；`registered 158` 仅为路由路径+方法匹配，不是功能 PASS。当前权威为 `.Codex/project-ops/state.json`。最新计划与状态修正见 [REBUILD_MASTER_PLAN.md](REBUILD_MASTER_PLAN.md) 与 [REBUILD_STATUS_CORRECTIONS.md](REBUILD_STATUS_CORRECTIONS.md)。

状态：汇总版，2026-10-08。判断均为静态阅读，未运行；线格式和表单提取能力标 UNVERIFIED。逐路由明细表（B 节）见文末"待补"，由后续工作包完成。

## A. 路由权威清单与总数

权威来源：官方 XBoard 浅克隆 `xboard-reference-r35\app\Http\Routes\V1|V2\*.php`（由 `RouteServiceProvider::mapApiRoutes()` 装载），不是 `routes/` 目录。官方共 **221 条 API 路由**，另有 3 条 web 页面路由。

| 版本 | passport | guest | user | client | server | admin | 小计 |
|---|---:|---:|---:|---:|---:|---:|---:|
| V1 | 8 | 4 | 41 | 3 | 11 | - | 67 |
| V2 | 8 | - | 2 | 2 | 10 | 132 | 154 |

说明：admin 前缀是 `secure_path`，中间件是 `admin` 加 `log`（审计）。admin 的 134 次命中里有 2 条注释行（`update/check`、`update/execute`），有效 132 条。`UI_STRATEGY_FINDINGS.md` 记 V1 guest 为 3 条，实际为 4 条。

## 当前覆盖（native 对 221 条）

| 状态 | 条数 | 内容 |
|---|---:|---|
| DONE | 11 | V1 `server/UniProxy/{config,user,push,alive,status}`；V2 `server/{handshake,report,config,user}`；V2 `server/machine/{nodes,status}` |
| PARTIAL | 5 | V1 `user/info`、`user/checkLogin`（路径对，但包络是 `{"error":"code"}`）；V1 `user/getSubscribe`；V1 `client/subscribe`；V2 `user/info` |
| MISSING | 205 | 其余全部 |

PARTIAL 的 native 实现为 `user_me`、`user_get_subscribe`、`client_subscribe`。关键语义差异：

- `getSubscribe`：XBoard 只读取 token；native 的 `rotate_subscription_token` 每次调用都会**轮换并吊销旧 token**，而官方客户端每次打开页面都会调用它，会使旧订阅链接失效。
- `client_subscribe` 只支持 `base64`、`raw`、`json`；XBoard 按 UA/flag 匹配 11 种客户端协议类（Clash、ClashMeta、Surge、Shadowrocket、SingBox、Stash、Loon、QuantumultX、Surfboard、Shadowsocks、General）。
- V2 `server/{push,alive,alivelist,status}`、V1 `UniProxy/alivelist`、两个 Tidalab 组共 6 条也是 MISSING（`legacy_xboard_main.rs` 有 `alivelist`）。V2bX 对接需要这些，见 `V2BX_COMPAT_SPEC.md`。
- admin 的 132 条按路径统计为 MISSING：native 的 `/api/v1/admin/*` 自有路由（`list_users`、`save_plan`、`order_action` 等）功能近似，但 XBoard 管理端前端调不到。
- `run()` 当前共 54 条 `.route(...)`，其余为 7Board 自有路由。

## 前 10 缺口（按阻断面排序）

1. **响应包络不兼容。** native 失败返回 `{"error":"code"}`（`error_response`，`src/native/util.rs`），XBoard 前端需要 `{status,message,data,error}`；所有兼容路由都要先解决。
2. **V2 admin 132 条全缺，`secure_path` 校验缺。** native 没有 `secure_path` 设置项，`app_settings` 目前只读 `schema` 键。
3. **passport 8 条全缺**：`register`、`login`、`forget`、`token2Login`、`getQuickLoginUrl`、`loginWithMailLink`、`sendEmailVerify`、`pv`。native 只有自有 `/api/v1/auth/*` 且只接受 JSON，XBoard 前端提交 `application/x-www-form-urlencoded`，代码里没有 `Form` 提取器（UNVERIFIED）。
4. **没有邮件能力**：`Cargo.toml` 无 SMTP 依赖；验证码、找回密码、邮件模板、测试邮件都依赖它；`legacy` 的 `passport_send_email_verify` 也只返回 501。
5. **订单创建、结算、支付全缺**：只有 admin 的 `order_action`；没有 `INSERT INTO orders`、`payment_attempts`、`coupon_redemptions`；下单、`checkout`、`check`、`cancel`、`getPaymentMethod`、`payment/notify/{method}/{uuid}` 都缺。
6. **优惠券与礼品卡缺**：`coupons` 表存在但没有读写路径；礼品卡表缺。
7. **工单缺**：user 5 条加 admin 3 条；PostgreSQL 无 `tickets`、`ticket_messages`。
8. **公告、知识库缺**：user 3 条加 admin 12 条；无对应表。
9. **邀请返佣与提现缺**：`invite/*`、`transfer`、佣金结算；无 `invite_codes`、`commission_log`，`users` 无 `invite_user_id`、`commission_*`、`discount` 列。
10. **节点组、路由规则、流量重置、统计缺**：`server/group` 3 条、`server/route` 3 条（`logical_nodes` 无 `group_id`，`route_policy` 是 jsonb 而非规则表）；`traffic-reset` 4 条加定时任务；`stat/*` 9 条（XBoard 有 `v2_stat`、`v2_stat_server`、`v2_stat_user` 三张预聚合表）。

## 数据模型与调度的结构性差异

- **ID 体系**：XBoard 整数 ID，`u`、`d`、`transfer_enable` 为字段；7Board 用 UUID 加 `compat_user_id`（迁移 0003）。
- **套餐字段**：XBoard 有 `month_price`、`quarter_price`、`half_year_price`、`year_price`、`two_year_price`、`three_year_price`、`onetime_price`、`reset_price`、`reset_traffic_method`、`capacity_limit`；7Board `plans` 只有 `price_minor`、`interval_days`，无法承载多周期定价，需要迁移。
- **订单模型**：XBoard `v2_order` 有 `type`、`period`、`coupon_id`、`payment_id`、`handling_amount`、`discount_amount`、`surplus_amount`、`refund_amount`、`balance_amount`、`commission_*`；7Board `orders` 只有 `amount_minor`、`status`、`payment_method`。
- **调度器**：官方 9 个定时任务（`check:order`、`check:commission`、`check:ticket`、`check:traffic-exceeded`、`reset:traffic`、`reset:log`、`send:remindMail`、`xboard:statistics`、`cleanup:online-status`）；7Board 没有对应调度，`job_runs` 表存在但无代码引用。
- **现有迁移**：0001 到 0004。0001 含 `app_settings`、`admin_users`、`admin_sessions`、`users`、`user_sessions`、`plans`、`subscriptions`、`orders`、`payment_attempts`、`coupons`、`coupon_redemptions`、`logical_nodes`、`node_members`、`node_protocols`、`node_certificates`、`online_sessions`、`traffic_batches`、`traffic_ledger_entries`、`audit_events`、`job_runs`；0003 加 `node_user_credentials`、`node_user_bindings`、`subscription_tokens`；0004 加成员 `traffic_mode`。

## C. 实现批次与迁移（提纲）

| 批次 | 内容 | 新增迁移 |
|---|---|---|
| P0 | 包络与表单提取器兼容层；`secure_path` 与 `app_settings` 设置读写；passport 8 条；V1/V2 `user/info`、`resetSecurity` 语义对齐（`getSubscribe` 不轮换）；客户端订阅 11 种格式；`guest/comm/config`、`user/comm/config`；`guest/plan/fetch`、`user/plan/fetch`；`user/server/fetch`；admin 的 plan/user/order 基础 CRUD；V2bX 所需 `alivelist` 等 | 0005：`users` 加 `invite_user_id`、`commission_*`、`discount`、`remarks`、`device_limit`、`speed_limit`、`plan_id`、`group_id`、`next_reset_at`；`plans` 加多周期价格、`reset_traffic_method`、`capacity_limit`、`show`、`sort`、`renew`、`group_id`；`orders` 加 `type`、`period`、`coupon_id`、`payment_id`、各金额列、`commission_*`；`email_codes`；`mail_log`、`mail_templates` |
| P1 | 下单、结算、`checkout`、支付网关回调；优惠券；礼品卡；流量重置；工单；公告与知识库；邀请返佣；节点组与路由规则；以及这些域的 admin 路由 | 0006+：`payments`、`gift_card_templates`、`gift_card_codes`、`gift_card_usages`、`tickets`、`ticket_messages`、`notices`、`knowledge`、`invite_codes`、`commission_log`、`traffic_reset_logs`、`server_groups`、`server_routes` |
| P2 | 统计预聚合与 `stat/*` 9 条；邮件模板与队列；调度器（9 个任务）；主题与插件管理（占位）；`system/*` 6 条；Telegram；Tidalab 旧协议组 | 0007+：`stat_daily`、`stat_server`、`stat_user`、`plugins`、`subscribe_templates` |

迁移编号必须由主脑统一分配，避免多个包冲突。

## UNVERIFIED

- 管理端 dist 实际调用的路由子集（本机没有 dist，见 `UI_STRATEGY_FINDINGS.md`）。
- 表单体能否被 native 接收。
- V1 guest 的 `payment/notify` 在 native 中的行为。
- 插件是否动态注册路由。

## B. 逐路由明细（待补）

221 行表格，每行含：XBoard 路由、native 状态与函数名/路由字符串、`legacy_xboard_main.rs` 参考位置（处理函数示例：`passport_register`、`user_order_save`、`admin_plan_save`）、PostgreSQL 表、验收方式。由独立工作包 WP-GAP-1c 完成，native 行号不引用（拆分后行号不稳定，引用函数名）。
