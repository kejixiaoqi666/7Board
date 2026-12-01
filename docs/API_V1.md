# 7Board `/api/v1` 第一批原生接口

这些接口属于新的 PostgreSQL 原生面板。核心业务不读取 `v2_*` 表；旧 XBoard/7Node 的 `/api/v2` 和 `/api/v1/server/UniProxy/*` 由同一进程中的窄兼容适配层接收，并投影到 PostgreSQL 规范表。

## 就绪和元数据

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/healthz` | 只证明 Rust 进程存活，始终不代表数据库可用 |
| `GET` | `/readyz` | 必须连接 PostgreSQL 且 `app_settings.schema` 版本至少为 4（含兼容身份、用户凭据、成员映射和成员计量模式）才返回 200 |
| `GET` | `/api/v1/meta` | 返回运行时、数据库引擎、schema 版本和能力边界；不返回连接串 |

`GET /ws/admin` 是管理员的只读实时通道。浏览器可以先用 `Authorization: Bearer <token>` 完成握手，也可以在握手后 10 秒内发送 `{"type":"auth","token":"<token>"}`；服务端只发送有界的 `hello`、15 秒心跳和节点/成员运行摘要变化，不接受写操作。会话失效或数据库不可用时只返回稳定错误码并关闭连接。

`GET /ws/node?token=...&node_id=...&machine_id=...` 是 7Node/XBNode 的节点通道。它在查询参数完成节点成员认证，首帧返回 `auth.success`，随后只在配置或用户摘要变化时发送 `sync.config`/`sync.users`；节点必须继续通过 REST 拉取权威数据，断线后由客户端指数退避重连。节点 WebSocket 不接受写操作。

## 管理员会话

`POST /api/v1/admin/login` 接受：

```json
{"email":"admin@example.com","password":"<password>"}
```

成功后返回一次性 Bearer token。数据库只保存 token 的 SHA-256 摘要，明文 token 不写入日志、不写入数据库。当前会话最长 8 小时。

| 方法 | 路径 | 成功行为 |
| --- | --- | --- |
| `GET` | `/api/v1/admin/me` | 返回管理员基本信息和角色，不返回密码摘要 |
| `POST` | `/api/v1/admin/logout` | 在 PostgreSQL 中写入 `revoked_at`，随后同一 token 失效 |

无 token、过期 token、已撤销 token 统一返回 `401`。数据库不可用返回 `503`，不把数据库错误细节暴露给客户端。

## 普通用户会话

| 方法 | 路径 | 成功行为 |
| --- | --- | --- |
| `POST` | `/api/v1/auth/register` | 创建普通用户并返回 30 天 Bearer 会话；邮箱规范化，密码只保存 bcrypt 摘要 |
| `POST` | `/api/v1/auth/login` | 校验 PostgreSQL 中的 bcrypt 摘要（兼容 PHP `$2y$` 前缀）并签发会话 |
| `GET` | `/api/v1/auth/me` | 返回当前用户的状态、余额/流量计数和脱敏 metadata |
| `POST` | `/api/v1/auth/logout` | 撤销当前会话 |

兼容门户的别名 `/api/v1/user/info`、`/api/v1/user/checkLogin` 读取同一用户投影。`GET /api/v1/user/getSubscribe` 需要用户 Bearer 会话，返回当前代的稳定订阅令牌与 `subscription_url`（令牌由环境密钥 `SEVENBOARD_SUBSCRIPTION_KEY` 按用户与代次 HMAC 派生，数据库只保存 SHA-256 摘要；查看不轮换）。只有 `GET /api/v1/user/resetSecurity` 显式吊销旧代、生成新链接并轮换节点凭据 UUID。`GET /api/v1/client/subscribe?token=...&target=base64|raw|json` 使用该令牌生成当前有效逻辑节点的订阅内容，并附带 `subscription-userinfo`、`ETag` 和 `profile-update-interval`。节点地址优先取规范策略中的 `host/server`，否则取在线/待机成员地址；协议 URI 只使用公开字段和用户稳定凭据，不把 `*_ref` 当成密码展开。

浏览器用户入口为 `/user`，当前页面只在内存中保存会话令牌，提供注册、登录、账户状态、订阅令牌轮换和 Base64/raw/JSON 三种订阅链接；真实支付、套餐购买和订阅客户端兼容性仍需隔离 PostgreSQL canary 验收。

会话表只保存 SHA-256 摘要；迁移导入不会把旧的登录会话或订阅 token 设为可用。

## 逻辑节点

所有节点接口都要求有效管理员 Bearer token。

`GET /api/v1/admin/nodes?limit=50&cursor=<uuid>` 使用有界 keyset 分页，`limit` 会被限制在 1–200；响应只返回当前页和 `next_cursor`，不会把海量节点一次性放进浏览器。

`GET /api/v1/admin/nodes/<logical_uuid>` 返回一个逻辑节点的脱敏详情、协议/路由策略和最多 500 个成员；成员 token、哈希和私钥不会返回。`members_truncated=true` 表示需要继续使用成员专用查询或运维工具读取剩余成员。

`POST /api/v1/admin/nodes/<logical_uuid>` 支持对 `name`、`node_kind`、`enabled`、`protocol_policy` 和 `route_policy` 做受控更新。请求可以带 `expected_updated_unix` 做乐观并发检查；版本不一致返回 `409 node_version_conflict`。更新会递增 `desired_revision`，并和审计写入放在同一 PostgreSQL 事务中。

`POST /api/v1/admin/nodes` 接受：

```json
{
  "name":"Europe-AT",
  "node_kind":"vless",
  "protocol_policy":{},
  "route_policy":{}
}
```

节点创建和 `audit_events` 写入位于同一个 PostgreSQL 事务中：任一写入失败都不会留下半个节点。协议策略和路由策略使用 `jsonb`，当前接口只保存策略对象，不接受私钥、DNS API token 或明文证书；证书通过 `node_certificates.secret_ref` 关联外部秘密存储，后续由 7Node 负责续期和加载。

节点成员由管理员显式登记，避免凭一个节点编号自动占用机器：

`POST /api/v1/admin/nodes/<logical_uuid>/members` 接受 `member_key`、`endpoint_host`、`endpoint_port` 和可选 `compat_machine_id`，返回 `member_id`、兼容 `compat_node_id`/`compat_machine_id`。旧 7Node 的 `token` 必须使用创建成员时的 `member_key`；数据库只保存它的 SHA-256 摘要。

## 运行摘要和多 VPS 聚合

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/api/v1/admin/summary` | 返回用户、订阅、订单、逻辑节点、成员、当前在线会话、durable 流量批次和历史样本的计数/字节汇总 |
| `GET` | `/api/v1/admin/traffic/summary` | 返回当前批次/账本、在线成员/用户和迁移历史样本的独立汇总 |
| `GET` | `/api/v1/admin/fabric/logical-nodes?limit=50&cursor=<uuid>` | 按逻辑节点（一个面板节点可有多个 7Node/VPS 成员）返回成员数、在线成员、去重在线用户、在线会话和已接收流量；使用有界 keyset 分页 |
| `GET` | `/api/v1/admin/fabric/logical-nodes/<logical_uuid>` | 返回一个逻辑节点的脱敏成员租约、负载、在线会话/用户、流量和推荐入口；成员最多返回 500 条 |

这些接口只统计 `online_sessions.expires_at > now()` 的有效会话，并按逻辑节点聚合成员，不会把导入的历史样本伪装成当前在线状态。历史 XBoard 记录保存在 `legacy_*` 表中，新的 7Node durable 批次进入 `traffic_batches/traffic_ledger_entries` 后才进入当前流量汇总。

## 管理员资源分页

管理员资源读取也使用有界 UUID 游标：

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | /api/v1/admin/users?limit=50&cursor=<uuid>&search=... | 用户状态、余额和流量计数的脱敏分页 |
| GET | /api/v1/admin/plans?limit=50&cursor=<uuid>&search=... | 套餐价格、周期、流量/速度限制的分页 |
| GET | /api/v1/admin/orders?limit=50&cursor=<uuid>&search=... | 订单状态、金额和交易号的分页；不返回支付配置密钥 |

## 协议目录

`GET /api/v1/admin/protocols` 返回协议注册表（规范名、允许字段、运行时名称、Go/Rust 支持）。`POST /api/v1/admin/nodes` 按 [PROTOCOL_SPEC.md](PROTOCOL_SPEC.md) 校验 `node_kind` 和 `protocol_policy`，拒绝未知字段、不适用字段、越界取值和内联秘密，错误形如 `{"error":"protocol_policy_unknown_field","field":"colour"}`。

## 管理闭环

`GET /api/v1/admin/capabilities` 返回当前原生运行时的功能矩阵、分页上限和上报认证边界。`GET /api/v1/admin/audit?limit=50&cursor=<id>` 按倒序读取审计事件；详情会递归脱敏，不返回密码、token 或私钥值。

`GET /api/v1/admin/schema` 读取 PostgreSQL `public` schema 的实际表/字段快照，最多返回 5000 个字段。它用于迁移和字段匹配核对，只读，不接受任意表名或 SQL，也不代表业务流程已经验收。

`POST /api/v1/admin/users/<uuid>/status` 接受 `{"banned":true}` 或 `{"status":1}`。封禁用户会在同一事务内撤销其活动会话，并写入审计事件。

`GET /api/v1/admin/subscriptions?limit=50&cursor=<uuid>&user_id=<uuid>&status=active` 返回订阅生命周期和流量计数，仍使用有界 keyset 分页。

`POST /api/v1/admin/plans` 创建或更新套餐。创建时省略 `id`，更新时带已有 UUID；价格、周期、流量、速度和 metadata 在服务端校验并与审计写入同一事务。

`POST /api/v1/admin/orders/<trade_no>/action` 接受 `{"action":"paid","payment_method":"manual"}` 或 `{"action":"cancel"}`。标记已付会锁定订单、创建或顺延 active 订阅、更新用户到期时间和流量上限；重复标记已付返回幂等成功，不能把非 pending 订单强行改写。

## 7Node 运行上报

节点心跳、配置拉取和证书状态上报使用独立的 X-7Node-Report-Key，服务未配置 SEVENBOARD_NODE_REPORT_KEY 时这些接口保持关闭。流量批次的节点入口改为成员密钥，管理入口使用管理员会话，均不把全局报告密钥单独视为批次写入授权：

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | /api/v1/admin/fabric/runtime/heartbeat | 注册或更新一个逻辑节点成员，写入 90 秒租约、负载、当前在线会话和可选的有限长度 `last_error`；同一成员心跳是幂等更新 |
| POST | /api/v1/node/traffic/batches | 按 `member_id` 与 `member_key` 校验成员身份并写入 UUID 用户批次；不接受只持全局报告密钥的跨成员写入 |
| POST | /api/v1/admin/fabric/traffic/batches | 使用管理员 Bearer 会话的候选管理路径，与节点路径共用事务 |

### 管理端流量模式切换

`POST /api/v2/{secure_path}/server/manage/trafficMode` 使用 Owner 管理会话，以节点兼容 ID 和 `traffic_mode`（`legacy` 或 `batch_v1`）为 JSON 请求体。切换按逻辑节点一次性更新其全部成员，递增成员 `config_revision` 与节点 `desired_revision`，并写入 `node.traffic_mode` 审计事件。默认模式仍为 `legacy`。

为避免旧实例和批次计量交叉写入，服务端只允许静默节点切换：存在未过期在线会话、90 秒内心跳或 90 秒内已接收批次时返回 HTTP 409，不改变任何成员、版本或审计行。未知/缺失节点或模式返回 422/400；viewer、匿名和跨租户目标拒绝且不写库。切换前必须停止节点、等待租约过期，并完成旧路径与批次账本对账。

批次只允许 `traffic_mode='batch_v1'` 的启用逻辑节点及未禁用成员写入；节点入口还校验用户状态、到期时间和该逻辑节点的显式绑定范围。批次使用 `(member_id, node_epoch, first_sequence)` 唯一键；当前只接受单序列批次，重复请求必须同时匹配原 `batch_id` 和稳定业务载荷，否则返回 409。首次提交返回 201，重复提交返回 200 和 `duplicate=true`。报告请求有大小边界；在线会话必须引用已迁移或已注册用户，批次用户不能重复，用户流量、账本和回执在同一 PostgreSQL 事务中提交。历史样本和当前 durable 批次分开统计，避免重复计费。

7Node 配置和证书生命周期也走同一上报密钥，但还必须同时提供已登记的 `logical_id`、`member_id` 和 `member_key`：

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | /api/v1/node/config/pull | 按成员身份读取逻辑节点策略、协议配置和证书引用；带相同 revision 时只返回 `changed=false`，配置中的秘密值递归脱敏 |
| POST | /api/v1/node/certificates/report | 7Node 自己续期后回报证书状态、有效期、续期时间和外部 `secret_ref`；服务端只保存引用和状态，不接收私钥 |
| GET | /api/v1/admin/certificates?limit=50&cursor=<uuid>&search=... | 管理员按页查看证书状态、到期时间、续期时间和最后错误 |

证书报告的 subject、secret_ref、状态和时间字段都有长度/枚举边界；未知或已禁用成员不能写入证书状态。真实 ACME/DNS 凭据仍由 7Node 的本地秘密引用负责，面板不代管明文密钥。

### 旧 XBoard wire 兼容

兼容层覆盖 handshake、machine-nodes、config、user、report、machine/status 以及 UniProxy 的 config/user/push/alive/alivelist/status。7Board 仅在携带 machine_id 的已认证成员被显式切至 `node_members.traffic_mode='batch_v1'` 后于握手声明 `capabilities.traffic_batches_v1=true`；新版 7Node 只有显式配置批次模式且握手确认能力后才向 `/api/v2/server/traffic/batches` 发送持久 `node_epoch`、`batch_id`、单调 `sequence`、用户流量记录及逐成员 token。服务端按 token、机器与节点 ID 锁定成员，在一个事务内映射已授权用户并写入原生批次账本；首次提交回 201，同一批次完全相同重试回 200，身份或载荷冲突回 409。旧 XBNode 的原有 `/report`、`/push` 请求格式不变；切换后的成员再走这些旧流量路径会返回 `traffic_mode_conflict`，在线与机器状态仍可上报。迁移 0004 默认所有成员为 `legacy`，不会自动改变现有成员；切换前必须停旧实例并用节点 outbox、旧样本与用户计费对账，确认无未清批次后才对指定隔离成员受控更新 `traffic_mode`。不要在未知流量已发送状态下切换。用户列表使用 `compat_user_id` 和稳定的 `node_user_credentials.credential_uuid` 投影；如果一个逻辑节点存在显式 `node_user_bindings`，只下发启用绑定，否则下发有效用户。只有明确携带在线快照的上报才替换 `online_sessions`；状态和纯流量上报保持现有会话。流量样本和 `traffic_used_bytes` 在同一事务内写入，未知用户会拒绝整批以便对账。旧 wire 不携带批次 ID，目前的载荷指纹只能识别字节相同的重复报文，不能区分内容相同的新批次，也不能可靠识别在线字段变化的重试；精确计费须使用带批次身份的原生流量接口，并以隔离数据库重复上报和重连实测作为切换门禁。

`plans.speed_limit_bps` 字段名带 bps，但**语义固定为字节/秒**（管理页展示和下发换算都按此），不要按 bit/s 录入，否则限速会放大 8 倍；字段重命名将随 XBoard 兼容层迁移一并处理。用户列表中的 `speed_limit` 单位为 Mbps（7Node 按 `speed_limit * 125_000` 字节/秒执行限速），而面板内部 `plans.speed_limit_bps` 是字节/秒；`legacy_users` 输出时按 `ceil(speed_limit_bps / 125_000)` 换算（0 保持 0 即不限速，任何非零值向上取整后至少为 1，不会被换算成不限速）。

`GET /api/v1/server/UniProxy/alivelist` 返回 `{"alive":{"compat_user_id":count}}`，只暴露当前逻辑节点可下发且设置正设备限制的有效用户，并跨启用节点按未过期会话中的规范 IP 去重。`alive` 中的 IPv4/IPv6 和带端口地址会归一化，占位会话不作为真实 IP 计入。

批次用户映射被拒绝时，7Board 先完成事务 rollback，再返回 422 `{"error":"traffic_user_unknown","applied":false,"batch_id":"...","node_epoch":"...","sequence":N}`。只有此身份完全匹配的回滚收据才被 7Node 判为 `Rejected`；原始批次以持久、有界的拒绝队列保留，正常新批次可继续。修复用户授权并停止节点后，用 `--config <single-node.json> --traffic-retry-rejected <sequence>` 将原身份/原字节重新排入发送，不改 epoch 或 batch ID。拒绝队列最大 256 批，满时发送前背压。其他 4xx、409、5xx、超时、响应缺失或不合法仍为 `Uncertain`，禁止按状态码猜测未入账；连接尚未建立失败为 `NotSent`。该改动不改变旧无批次路径的去重局限。

兼容层不会把 `*_ref` 伪装成私钥或密码。节点协议必须由 7Node 本地秘密存储解析引用；如果旧二进制只接受已经展开的密钥值，该协议仍需先完成受控秘密回填，这属于真实生产验收门禁。

## 错误边界

错误响应统一为 `{"error":"stable_code"}`。`database_unavailable`、`database_row_invalid`、`audit_write_failed` 等代码不包含 SQL、主机、用户名或连接串。新接口只有在隔离 PostgreSQL 实例完成迁移和真实 HTTP/事务测试后，才允许进入新的候选部署。

PostgreSQL 备份工具位于 `deploy/postgres/backup.ps1` 和 `deploy/postgres/verify-backup.ps1`。备份默认只允许 loopback 目标，远程隔离目标必须显式 `-AllowRemote`；工具会生成 custom-format dump、SHA-256 manifest，并使用 `pg_restore --list` 做只读校验。
