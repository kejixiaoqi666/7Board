# 7Board 管理面板 API

> 兼容边界说明：本文件是旧 XBoard/MySQL 候选运行时的历史接口参考，不是当前 PostgreSQL 原生 7Board 的实现契约。新面板的实际接口、字段和验收以 [API_V1.md](API_V1.md) 与 [POSTGRES_NATIVE_ARCHITECTURE.md](POSTGRES_NATIVE_ARCHITECTURE.md) 为准；本文件中的 `mysql-shadow`、`mysql-write`、`v2_user` 和旧管理页不得作为新服务的运行配置。

这份文档描述 7Board 当前面板控制面。它只覆盖面板职责：管理员会话、XBoard MySQL 字段读取、节点展示字段、用户状态操作、资源分页、能力检查和实时事件。协议进程、AnyTLS/REALITY 等节点内核能力由 7Node 负责。

## 数据库模式

服务端支持两种显式模式：

| 模式 | 环境变量 | 行为 |
| --- | --- | --- |
| 只读 shadow | `SEVENBOARD_DB_MODE=mysql-shadow` | 可登录、读取真实数据、推送节点变化；所有写接口返回 `403 write_apis_disabled` |
| 受控写入 | `SEVENBOARD_DB_MODE=mysql-write` 且 `SEVENBOARD_WRITE_ENABLED=true` | 仅允许代码中列出的字段写入；启动时必须完成 `information_schema` 字段检查 |

默认值仍是 `unconfigured`，因此不能因为数据库 URL 存在就自动启用写入。生产切换前必须使用独立数据库账号、备份、回滚副本和灰度节点验证。

## 会话与通用约束

`POST /api/v1/admin/login` 使用 `v2_user` 的管理员记录进行 PHP 兼容密码校验，成功后返回 8 小时内存会话 token。后续请求携带：

```http
Authorization: Bearer <token>
```

会话不写入 `last_login_at`。服务端不把协议密钥、完整 `base_config`、证书配置或自定义路由投影给浏览器。

所有列表接口都使用 `id > cursor` 的游标分页，`limit` 被限制在 1 到 500。客户端应保存 `next_cursor`，不要按页码重复扫描海量节点。

## 面板接口

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/healthz` | 进程存活检查 |
| `GET` | `/readyz` | 数据库和模式状态；shadow 会返回 `200` 但标记 `degraded` |
| `GET` | `/api/v1/meta` | 构建、数据库模式、schema 检查和 WS 能力 |
| `GET` | `/api/v1/admin/me` | 当前管理员和写入模式 |
| `GET` | `/api/v1/admin/summary` | 节点、用户、订单、负载历史摘要 |
| `GET` | `/api/v1/admin/capabilities` | 每个面板模块的读写能力和阻断原因 |
| `GET` | `/api/v1/admin/schema` | 当前数据库实际表/字段快照 |
| `GET` | `/api/v1/admin/nodes?limit=200&cursor=...&q=...&enabled=true&shown=true&node_type=...` | 受限节点列表和服务端过滤 |
| `GET` | `/api/v1/admin/nodes/{id}` | 节点展示字段和脱敏配置详情；`config.effective_node_config` 是按 7Node 严格字段投影后的预览 |
| `POST` | `/api/v1/admin/nodes/{id}` | 受控更新展示字段、协议类型、协议/证书对象补丁、出站/路由数组和节点组 |
| `POST` | `/api/v1/admin/nodes/bulk` | 最多 500 个明确 ID 的 `enabled` 或 `show` 批量更新 |
| `POST` | `/api/v2/{secure_path}/server/manage/trafficMode` | Owner 在节点无在线会话、近期心跳和近期批次时，将该节点全部成员受控切换为 `legacy` 或 `batch_v1`；冲突返回 409，写入审计和配置版本 |
| `POST` | `/api/v1/admin/nodes/reorder` | 以 `before_id` 或 `after_id` 更新单个节点排序键 |
| `GET` | `/api/v1/admin/nodes/{id}/events` | 读取当前进程中的节点操作事件 |
| `GET` | `/api/v1/admin/users?limit=100&cursor=...&search=...` | 用户列表投影 |
| `GET` | `/api/v1/admin/subscriptions?limit=100&cursor=...` | 从用户权益字段生成的订阅摘要投影 |
| `POST` | `/api/v1/admin/users/{id}/status` | 受控更新 `banned/expired_at` |
| `GET` | `/api/v1/admin/orders?limit=100&cursor=...` | 订单只读投影 |
| `GET` | `/api/v1/admin/plans?limit=100&cursor=...` | 套餐只读投影 |
| `GET` | `/api/v1/admin/traffic/summary` | 节点统计/负载历史行数和 7Node 写入归属 |
| `GET` | `/api/v1/admin/fabric/logical-nodes?limit=100&cursor=...` | 按 `mcid`/兼容映射聚合逻辑节点、成员健康度、在线人数、流量和推荐入口 |
| `GET` | `/api/v1/admin/fabric/logical-nodes/{logical_id}` | 查看一个逻辑节点的配置成员和运行成员详情 |
| `POST` | `/api/v1/admin/fabric/runtime/heartbeat` | 使用独立 `X-7Node-Report-Key` 接收有界运行心跳；未配置报告密钥时关闭 |
| `POST` | `/api/v1/node/traffic/batches` | 7Node 新计量路径；在 MySQL 事务内持久化回执并结算节点组内用户的 `v2_user.u/d` |
| `POST` | `/api/v1/admin/fabric/traffic/batches` | 候选期兼容路径；与 node 路径使用同一 UUID/序号/载荷摘要和事务语义 |
| `GET` | `/api/v1/admin/audit` | 读取最近 1024 条审计；完成 `0003_audit_events.sql` 后来自 MySQL，未迁移时回退到进程内缓冲 |
| `GET` | `/ws/admin` | 管理员认证后发送首屏节点摘要、心跳和变更事件 |

### 节点更新

节点更新必须提交 JSON。若数据库存在 `updated_at`，客户端应把详情返回的 `updated_unix` 原样作为 `expected_updated_unix` 提交，或者放在 `If-Match` 请求头中，以便在并发编辑时得到 `409` 而不是覆盖新值。

```json
{
  "enabled": false,
  "shown": true,
  "expected_updated_unix": 1760000000
}
```

服务端会验证端口范围、名称/主机长度、控制字符和字段存在性；未知字段不会被拼接进 SQL。成功后会向 `/ws/admin` 推送 `node_change`。

节点协议配置使用对象级补丁，避免浏览器提交整份可能已经过期的 JSON。字段 `protocol_settings_patch`（别名 `protocol_settings`）和 `cert_config_patch`（别名 `cert_config`）只能接收对象或 `null`；对象键会合并到当前列，证书补丁为 `null` 时清空证书策略。`custom_outbounds`、`custom_routes`、`group_ids` 是完整数组替换，其中节点组只接受正整数并自动去重。单个补丁序列化后最多 512 KiB。

服务端不会接受 `password`、`token`、`private_key`、`server_key`、证书内容、DNS 密钥等内联秘密；证书自动续期应使用 7Node 自己读取的 `dns_env_refs`、`cert_content_env` 或 `key_content_env` 环境变量引用。`GET` 返回的源配置和有效配置会递归脱敏，引用名称可以显示但秘密值不会回到浏览器。运行时激活仍由 7Node 完成，面板写入成功不代表节点已经完成重载；应等待节点下一次拉取/报告并检查 `/api/v1/admin/fabric/logical-nodes/{logical_id}`。

批量接口只允许修改 `enabled` 或 `show` 其中一个字段，并限制为 500 个明确 ID。所有写接口可以带 `Idempotency-Key`；同一 key 在 24 小时内重复提交会返回 `409`，避免浏览器重试造成重复操作。

排序接口只移动一个节点的 `sort` 键，并使用数据库事务锁定目标和锚点。它不会接收完整排序数组；如果同时提交 `before_id` 和 `after_id`、锚点不存在或版本冲突，操作会被拒绝。

### 用户状态更新

```json
{
  "banned": true,
  "expired_unix": 1760000000,
  "expected_updated_unix": 1760000000
}
```

管理员用户状态写入不会直接修改余额、支付状态或订阅 token；这些字段仍由各自的事务接口维护。套餐和订单兼容写入已接入，支付方式配置和 EPay 回调见下节。

### 套餐、订单与支付

7Board 对 XBoard 常用的带安全路径接口提供兼容响应：

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/api/v2/{secure}/plan/fetch` | 套餐分页；返回 XBoard 分页字段和脱敏套餐数据 |
| `POST` | `/api/v2/{secure}/plan/save` | 新建或更新套餐；字段按实际 schema 检查并写审计 |
| `POST` | `/api/v2/{secure}/plan/drop` | 删除未被用户/订单引用的套餐 |
| `POST` | `/api/v2/{secure}/plan/sort` | 事务内更新排序 |
| `GET` | `/api/v2/{secure}/order/fetch` | 订单分页 |
| `POST` | `/api/v2/{secure}/order/paid` | 管理员手工标记已付并在同一事务激活权益 |
| `POST` | `/api/v2/{secure}/order/cancel` | 取消待支付订单并按账本字段退款 |
| `GET` | `/api/v2/{secure}/payment/fetch` | 支付方式分页；密钥只返回 `***` |
| `GET` | `/api/v2/{secure}/payment/getPaymentMethods` | 已安装支付驱动列表 |
| `POST` | `/api/v2/{secure}/payment/getPaymentForm` | 支付驱动字段描述 |
| `POST` | `/api/v2/{secure}/payment/save` | 创建/更新 EPay 配置；空密钥或 `***` 保留原密钥 |
| `POST` | `/api/v2/{secure}/payment/show` | 启用/停用支付方式 |
| `POST` | `/api/v2/{secure}/payment/drop` | 删除未被订单引用的支付方式 |
| `POST` | `/api/v2/{secure}/payment/sort` | 事务内更新支付方式顺序 |

用户金额大于零时，`POST /api/v1/user/order/checkout` 会按原 EPay 协议生成 `submit.php` 地址。签名步骤与 PHP 插件一致：参数排序、`http_build_query` 后 PHP `urldecode`、拼接商户密钥并计算 MD5。回调地址为 `/api/v1/guest/payment/notify/EPay/{uuid}`，服务端会验证支付方式、签名、订单号、金额和成功状态，再锁定订单、写入回调号并调用权益激活事务。重复回调只返回 `success`，不会重复增加权益或流量。

支付配置的 `url`、`pid`、`key` 和 `type` 只存于数据库受控字段；列表接口不会返回完整密钥。当前实现只承诺 EPay，其他驱动会明确返回 `payment_provider_not_configured`，不会把未实现的驱动伪装成可用。

### XBoard 外围管理兼容边界

旧面板的模板发现接口已经保留：`GET /api/v2/{secure}/config/getEmailTemplate` 返回内置邮件模板主题 `default`，`GET /api/v2/{secure}/config/getThemeTemplate` 返回内置管理主题 `Xboard`。这两个接口只报告可用的逻辑主题名，不扫描或写入服务器文件系统。

邮件模板的列表、读取、保存和恢复使用 `v2_mail_templates`，对应 `/api/v2/{secure}/mail/template/*`；真实发送仍要求外部 SMTP/邮件 provider，未配置时返回结构化 `email_delivery_not_configured`。内置主题的 `theme/getThemes`、`theme/getThemeConfig` 和 `theme/saveThemeConfig` 使用 `v2_settings` 完成列表、脱敏读取和配置保存，只接受随 7Board 发布的 `Xboard/default`。插件列表和插件配置使用 `v2_plugins`，配置可以读写；插件包安装、上传、升级、卸载、启用、禁用、删除以及外部主题包上传、删除在 Rust 运行时尚未开放，接口返回结构化 `plugin_runtime_not_configured` 或 `theme_runtime_not_configured`，不会报告伪成功。开放这些操作前必须增加签名包校验、版本回滚、权限隔离和审计。

## 当前明确边界

- 订单创建、余额扣减、优惠码、邀请返利、套餐/订单管理和 EPay 回调已经接入 Rust 事务；真实生产关停前仍要在独立 canary 以临时支付配置跑通下单、签名回调、重复回调、金额篡改拒绝和清理回滚。
- 流量的采样和节点协议状态由 7Node 运行时负责；7Board 现在提供多 VPS 逻辑节点的租约聚合、在线用户去重、节点组过滤和可选 durable 批次接收。新批次把 `payload_sha256`、回执和 `v2_user.u/d` 结算放在同一个 MySQL 事务内，重复批次不会重复计费，改载荷或组外用户会被拒绝。默认对接使用原版 Flash `/api/v2/server/report`；7Board 兼容层接收原请求并返回 `{"data":true}`，不要求 7Node 改用私有端点。增强批次协议的双端验收独立记录。
- 审计最多向面板投影最近 1024 条；完成 `0003_audit_events.sql` 后写入独立的 `sevenboard_audit_events` 表，并在启动时恢复，未迁移或数据库不可写时才回退到进程内缓冲。它仍是控制面审计，不替代支付、退款等业务账本。
- `mysql-write` 只是代码级受控写入能力，不代表真实生产数据库已经通过迁移、备份、回滚和业务验收。
