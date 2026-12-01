# 7Board 统一协议与字段规范（Spec v2）

状态：规范 v2，2026-10-07。相较于 v1，本版闭合了 Hysteria2 带宽字段的空值归一化、正数范围校验、嵌套 `bandwidth` 别名和拥塞控制枚举。代码里的唯一事实来源是 `src/protocols.rs`；本文是它的人读版本。两者不一致时以代码和其单元测试为准，并在同一次提交里改文档。

## 为什么需要这份规范

XBoard 的协议字段散落在宽表、JSON 列和各节点实现里，面板、节点、迁移脚本各自维护一份“它认为的协议清单”，于是出现过：节点被面板返回 200 却在节点端因未知字段解码失败；Hysteria 的两代协议共用一个 `type`；Rust 7Node 与 Go 7Node 支持面不同却没有任何地方写明。统一规范只做三件事：

1. 给每种协议一个**规范名**和一组**允许字段**，未知字段在写入时就拒绝，而不是等节点拒绝。
2. 给每个字段一个**适用协议**范围，不适用就报错，不静默丢弃。
3. 给秘密一条**唯一出路**：只能存引用，不能内联。

开发、运维、迁移三方都对着同一张表办事。

## 协议注册表

下拉顺序与 XBoard 管理端一致。

| 规范名 `kind` | 显示名 | 流传输 `network` | Go 7Node | Rust 7Node | 7Node 运行时名称 |
|---|---|---|---|---|---|
| `shadowsocks` | Shadowsocks | 无 | 支持 | 支持 | `shadowsocks` |
| `vmess` | VMess | tcp/ws/grpc/httpupgrade/h2 | 支持 | 支持 | `vmess` |
| `trojan` | Trojan | 同上 | 支持 | 支持 | `trojan` |
| `hysteria` | Hysteria | 无 | 支持 | 支持 | `version=2` 时为 `hysteria2`，否则 `hysteria` |
| `vless` | VLess | 同上 | 支持 | 支持 | `vless` |
| `tuic` | TUIC | 无 | 支持 | 支持 | `tuic` |
| `socks` | SOCKS | 无 | 支持 | 支持 | `socks` |
| `naive` | Naive | 无 | 支持 | 支持 | `naive` |
| `http` | HTTP | 无 | 支持 | 支持 | `http` |
| `mieru` | Mieru | 无 | 支持 | **原生不支持；旧 XBNode 的 Mieru-enabled sing-box fork 可兼容** | Go 后端或 Rust 外部兼容模式 |
| `anytls` | AnyTLS | 无 | 支持 | 支持 | `anytls` |

“支持”的依据：Go 列来自 2026-10-05 在隔离候选面板上的 11/11 协议真实 HTTP 回程验收（见 `7NODE_FLASH_XBOARD_COMPATIBILITY.md`）；Rust 列表示默认内置 Rust 数据面的 `SUPPORTED_PROTOCOLS`。Mieru 已加入 Rust 兼容层的外部配置投影，但旧 XBNode 使用的是带 Mieru inbound 的 `cedar2025/sing-box` 定制 fork，官方 vanilla sing-box 不含该类型；这条路径必须显式配置兼容 fork 的 `singbox_executable`，不能当成纯 Rust 数据面。Rust 支持不等于已通过数据面验收，该验收仍单独记录。

这里的“支持”分成五层，不能互相替代：

| 层级 | 当前结果 | 含义 |
|---|---|---|
| 面板目录与 UI | 11/11 | 下拉、字段目录和显示顺序完整 |
| 规范存储与校验 | 11/11 | `src/protocols.rs` 校验协议名、字段作用域、版本和秘密引用 |
| XBoard wire 投影 | 11 种名称可映射 | 旧字段转换为严格 `NodeSpec`；仍需逐协议节点实跑 |
| Rust 7Node 原生运行时 | 10/11 | `mieru` 不进入内置 Rust 数据面；其余 10 项在 `SUPPORTED_PROTOCOLS` 中 |
| Rust 7Node 外部兼容模式 | Mieru 配置投影已完成 | 仅显式指向旧 XBNode 使用的 Mieru-enabled `singbox_executable`；TCP/UDP、`traffic_pattern` 和 UUID 同名用户密码已映射，官方 vanilla sing-box 会在预检查阶段拒绝，仍需真实客户端验收 |
| 生产业务验收 | 未完成 | 还要逐协议跑连接、订阅、在线、流量、重启和证书门禁 |

因此，面板允许配置 `mieru` 是为了保留旧 Go 数据面以及 Rust 外部兼容能力。默认内置 Rust 节点仍必须在部署前阻断并提示“Rust 原生运行时不支持 Mieru”；只有显式选择旧 XBNode 的 Mieru-enabled sing-box fork 时才允许下发，不能返回看似成功但无法启动的配置。

**命名规则**：`kind` 一律小写；写入时自动转小写。Hysteria 两代共用 `kind=hysteria`，用 `protocol_policy.version` 区分，运行时名称由 `runtime_protocol()` 计算，面板其他地方不得自行判断。

## 字段规范

`protocol_policy` 是一个 JSON 对象，只允许下面两类顶层键，其余一律返回 `protocol_policy_unknown_field`。

**通用字段（所有协议）**：`listen_ip`、`network`、`network_settings`、`tls`、`tls_settings`、`reality_settings`、`server_name`、`host`、`cert_config`、`auto_tls`、`domain`、`multiplex`、`accept_proxy_protocol`、`routes`、`kernel_type`、`kernel_log_level`、`custom_outbounds`、`custom_routes`、`custom_route_rules`。

**限定字段（只对列出的协议有效）**：

| 字段 | 适用协议 |
|---|---|
| `cipher` | shadowsocks、vmess |
| `plugin`、`plugin_opts`、`server_key` | shadowsocks |
| `flow`、`decryption` | vless |
| `padding_scheme` | anytls |
| `up_mbps`、`down_mbps`、`bandwidth`、`obfs`、`obfs_password` | hysteria |
| `version`、`congestion_control` | hysteria、tuic |
| `transport`、`traffic_pattern` | mieru |

在不适用的协议上出现限定字段，返回 `protocol_policy_field_not_applicable`。

**取值检查**：

- `network`：对有流传输的协议必须是上表枚举之一；无流传输的协议不检查。
- `tls`：整数 0（关）/1（文件证书）/2（REALITY），或对象形式。
- `version`：tuic 为 0 或 5；hysteria 为 0、1、2。
- `up_mbps`、`down_mbps`：0 到 1,000,000 的整数；字段缺失、`null`、空字符串和 `0` 都规范化为“不限速”。正数以 Mbps 写入 Hysteria2 服务端的对应方向。
- `bandwidth.up`、`bandwidth.down`：旧 XBoard/Flash 的嵌套别名，按同一规则规范化；`disableLossCompensation`/`disable_loss_compensation` 只接受布尔值。
- `congestion_control`：`cubic`、`new_reno`/`reno`、`bbr` 或 `brutal`。`brutal` 使用服务端带宽字段和 Hysteria2 的速率协商，Rust 数据面仍以 QUIC 的安全拥塞控制器承载连接。

## 秘密规则

- 面板数据库和任何 API 响应里**不得内联秘密**。字段名含 `password`、`passwd`、`token`、`private_key`、`privatekey`、`secret`，以及 `server_key`、`decryption`，或值是 PEM 私钥，都会在写入时返回 `protocol_policy_inline_secret`，并指出字段路径。
- 唯一合法写法是 `<字段>_ref`，值必须是非空字符串并指向 7Node 本机秘密存储，例如 `"private_key_ref": "vault://node-1/reality"`。
- `decryption` 的字面值 `none` 是 VLESS 默认值，不算秘密；其他值（如 mlkem 密钥串）按秘密处理。
- 读取接口（`config/pull`、节点详情）对秘密键一律返回 `[REDACTED]`，`*_ref` 原样返回。

迁移含义：旧 XBoard 节点的秘密迁移时只保留了哈希和长度证明，这些**不能**写进 `protocol_policy`。必须走“受控回填写入 7Node 秘密存储 + 面板保存 `*_ref`”，或“7Node 本机重新注册并生成”。见 `7BOARD_ECOSYSTEM_ARCHITECTURE.md` 的“无损迁移和回滚”。

## 接口

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/v1/admin/protocols` | 协议目录：规范名、显示名、允许字段、可用 `network`、运行时名称、Go/Rust 支持情况、`spec_version` |
| POST | `/api/v1/admin/nodes` | 创建节点时按本规范校验 `node_kind` 与 `protocol_policy`；校验失败返回 400 `{"error":"<code>","field":"<字段路径>"}`，不写库 |
| POST | `/api/v1/node/config/pull` | 响应的 `node` 带 `runtime_protocol` 与 `spec_version` |

错误码：`invalid_node_kind`、`protocol_policy_not_object`、`protocol_policy_unknown_field`、`protocol_policy_field_not_applicable`、`protocol_policy_invalid_value`、`protocol_policy_inline_secret`。

管理页的“类型”已改为从 `/api/v1/admin/protocols` 取数的下拉，选中后显示该协议可用字段；选到默认 Rust 7Node 不支持原生数据面的协议（目前只有 `mieru`）时给出提示，外部 sing-box 兼容模式需由部署配置明确选择。

## 与 7Node `NodeSpec` 的关系

7Node 用 `deny_unknown_fields` 严格解码 `NodeSpec`。本规范的字段集合是 `NodeSpec` 字段加面板侧别名（`listenIP`、`networkSettings`、`reality_settings`、`bandwidth`、`obfs_password`），后者在出线前由 XBoard 兼容层规范化。目标是：**凡是通过本规范校验的节点，不会因为未知字段在节点端解码失败。**

已知尚未闭合的差距，不在规范里掩盖：

- Rust 7Node 内置数据面不支持 `mieru`；外部兼容模式可生成旧 XBNode 所需配置，但必须使用带 Mieru inbound 的定制 sing-box fork，不等同于原生 Rust 支持。
- Rust 7Node 已接通 Hysteria2 非零 `up_mbps`/`down_mbps`：严格节点模型保留字段，认证回传 `Hysteria-CC-RX` 的服务端接收上限，TCP/UDP 转发按方向执行限速；同一 7Node 进程内同一认证用户的并行连接共享预算。零值和空值不产生限速器。启动失败会沿节点同步错误回传，面板不会静默删除字段。
- 规范校验的是**字段形状**，不验证 `network_settings`、`tls_settings`、`multiplex` 等嵌套对象的内部结构；这些仍以 7Node 解码结果为最终裁判。

## 演进规则

1. **加协议**：在 `PROTOCOLS` 增一行，在 `RESTRICTED` 登记专属字段，补单元测试，更新本表。三处缺一不可合并。
2. **加字段**：先决定是通用还是限定，再改代码和文档；不允许只改文档。
3. **改语义或删字段**：`SPEC_VERSION` 加一，并在节点详情和目录里可见，让 7Node 与迁移脚本能判断自己对着哪一版。
4. **兼容层只做 wire 转换**：XBoard 适配器把旧字段名映射到本规范，不得绕过 `validate_policy` 直接写库。
5. 7Node 的 `NodeSpec` 变化时，同步核对本规范，并在 PR 里写明差异。

## 运维与迁移怎么用

- **开发**：新增节点相关功能先看 `GET /api/v1/admin/protocols`，不要在前端或脚本里硬编码协议列表。
- **运维**：节点创建被拒绝时，响应里的 `field` 直接指出问题路径；排障先看 `error` 码对应的规则，而不是改库绕过。
- **迁移**：每个旧节点导入前过一遍 `validate_policy`；失败的节点进入迁移报告的“不兼容”清单，带字段路径，由人工决定映射，不静默丢字段，也不放宽校验。
