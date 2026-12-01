# V2bX v0.4.0 / 7Board HTTP 契约与验收

日期：2026-10-08。范围：官方 `wyx2685/V2bX` 的 **v0.4.0**，7Board PostgreSQL 兼容层。源码已通过 GitHub API/raw 直读确认；真实 release 的 Linux 接入证据以本文第 8 节列出的结果文件为准。接口可达、源码字段匹配、真实协议转发、故障下计费保证必须分别判定。

## 1. 固定来源与二进制

- [官方 release v0.4.0](https://github.com/wyx2685/V2bX/releases/tag/v0.4.0)，发布时间 2025-09-20。
- [Linux amd64 发布包](https://github.com/wyx2685/V2bX/releases/download/v0.4.0/V2bX-linux-64.zip)。
- GitHub release 资产 SHA-256：`ba694f3285a5653ce75db305b37407f553490dc524012890bacec8f0c2770253`；本机下载后核对相同。
- ZIP 内 `V2bX` ELF SHA-256：`8158c79740fcb4b628844bb63cf98ac3c4810c4c81550e6be609538fcc89fb19`。
- 测试客户端为官方 sing-box 1.14.2，ELF SHA-256：`fc9c6e6ab345f045b16a0ed10d1ff28d68e8e56e7749fca30738d1406e98d7b8`。
- 7Board/7Node 本机交叉编译，服务器只运行已校验 ELF；不在服务器运行 `cargo build`，不使用安装脚本或系统服务覆盖。

## 2. 认证与公共参数

证据：[api/panel/panel.go](https://github.com/wyx2685/V2bX/blob/v0.4.0/api/panel/panel.go#L31-L79)，`New()`。

- `ApiHost` 为面板 base URL，`ApiKey` 放入 query `token`，`NodeID` 放入整数 query `node_id`，`NodeType` 放入 query `node_type`。
- 客户端先转小写，`v2ray` 转为 `vmess`。v0.4.0 支持 `vmess/vless/trojan/shadowsocks/hysteria/hysteria2/tuic/anytls`。
- 7Board 兼容归一化同时保留原有 `socks/http/naive/mieru`，不把 V2bX 的协议子集误用于禁止旧兼容路径。
- Resty `SetRetryCount(3)`；超时优先配置值，未配置为 5 秒。这个设置不是持久 outbox，更不是 exactly-once 协议。
- `node_id + token` 在数据库中定位成员；`node_type` 不替代认证。不得把 bearer token 写入访问日志或普通证据。

## 3. HTTP 接口

所有路径前缀为 `/api/v1/server/UniProxy`。

| 后缀 | 方法 | 请求 | 响应/客户端语义 |
|---|---|---|---|
| `config` | GET | query 公共认证，`If-None-Match` | 直接 JSON object；304 沿用旧配置 |
| `user` | GET | query，`If-None-Match`，`X-Response-Format: msgpack` | `{users:[{id,uuid,speed_limit,device_limit}]}`；可回 JSON，304 沿用旧用户 |
| `push` | POST | query，JSON `{用户ID:[上传字节,下载字节]}` | transport error 或 HTTP >=400 失败；不检查固定业务成功字段 |
| `alive` | POST | query，JSON `{用户ID:[IP,...]}` | 在线 IP 快照；v0.4.0 吞掉报告错误，不能当成可靠送达 ACK |
| `alivelist` | GET | query | `{alive:{用户ID:设备数}}`；请求/解码错误降级为空 map，启动不硬依赖它 |
| `status` | POST | **v0.4.0 客户端未实现** | 不声称真实 V2bX 会调用；7Board 保留 XBoard/7Node 扩展 |

证据：[api/panel/user.go](https://github.com/wyx2685/V2bX/blob/v0.4.0/api/panel/user.go)，`GetUserList`、`GetUserAlive`、`ReportUserTraffic`、`ReportNodeOnlineUsers`；[api/panel/utils.go](https://github.com/wyx2685/V2bX/blob/v0.4.0/api/panel/utils.go#L17-L25)，`checkResponse`。

### JSON / MessagePack

`GetUserList` 只在实际响应 `Content-Type` 含 `application/x-msgpack` 时使用 MessagePack decoder，否则读取 JSON 的 `users` 数组。**请求头 msgpack 不强制服务器提供 MessagePack**；7Board 的 `application/json` 是受上游支持的回退，没必要为了基础兼容新增二进制编码实现。空用户列表必须是 `[]`，不能用 null/object 替代。

### status 的参考面板契约

本地固定 XBoard 参考的 `app/Http/Controllers/V1/Server/UniProxyController.php::status` 要求 `cpu`（0..100）和 `mem/swap/disk` 各自非负整数 `total/used`，响应 `{data:true,code:0,message:"success"}`。这只证明参考面板形态，不证明 V2bX v0.4.0 实际发送它。7Board 的状态报告保持已有在线快照，不因状态上报删除会话。

## 4. Config 字段与缓存

证据：[api/panel/node.go](https://github.com/wyx2685/V2bX/blob/v0.4.0/api/panel/node.go)，结构 `CommonNode`、各协议结构、`GetNodeInfo()`。

- 公共：`host:string`、`server_port:int`、`server_name:string`、`routes:array`、`base_config:{push_interval,pull_interval}`；间隔以秒解释。
- VMess/VLESS：`tls:int`（0/1/2）、`tls_settings:object`、`network:string`、`network_settings:object`；也接受 `tlsSettings` 和 `networkSettings`，若两种同时存在驼峰后备字段覆盖下划线字段。
- VLESS：`flow`、`encryption`、`encryption_settings`；REALITY 需要正确的 `private_key/server_name/dest/short_id` 等字段，不接受 secret_ref 伪装成已展开密钥。
- Trojan：`network`、**`networkSettings`**（驼峰），由客户端协议结构直接读取。
- Shadowsocks：`cipher`、`server_key`（2022 方法需要）。
- Hysteria：`up_mbps/down_mbps/obfs`。
- Hysteria2：`ignore_client_bandwidth/up_mbps/down_mbps/obfs/obfs-password`，密码键有连字符。
- TUIC：`congestion_control/zero_rtt_handshake`。
- AnyTLS：`padding_scheme` 为字符串数组。
- Routes：`id:int,match:string|array,action:string,action_value:string`；未知或错误字段不能静默宣称数据面支持。
- config、user 都保存 ETag 并发送 `If-None-Match`；304 表示未变化。config 还用 body SHA-256 检测同内容。7Board 目前以稳定 JSON 内容哈希产生 ETag，尚非 revision 缓存。

## 5. 限速与跨节点设备数

证据：[limiter/limiter.go](https://github.com/wyx2685/V2bX/blob/v0.4.0/limiter/limiter.go#L188-L190)：`Mbps * 1000000 / 8` 为字节/秒。

- `UserInfo.id`、`speed_limit`、`device_limit` 均为整数，`uuid` 为字符串。
- 7Board 内部 `plans.speed_limit_bps` 虽名字带 bps，当前规范语义是**字节/秒**；兼容输出为 `ceil(bytes_per_second / 125000)` Mbps。0 不限速，正数至少 1 Mbps。
- 数据库 `10,000,000` B/s -> HTTP `speed_limit=80`；已加入 PostgreSQL 夹具和 Linux HTTP E2E 断言。
- 小于 1 Mbps 的细粒度限制不能由整数 Mbps wire 精确表示；向上取整避免意外变成不限速，不能声称逐字节精度。
- 参考 XBoard 的 `DeviceStateService::getAliveList/getDeviceCount` 按用户跨节点去重 IP，过滤过期数据。7Board 现用在线 session 的 `metadata.device_ip` 聚合：IPv4/IPv6/带端口地址归一化，相同 IP 不因不同节点/连接而重复计数，占位会话不冒充真实 IP。
- alivelist 只返回当前逻辑节点可见、有正设备限制的有效用户，不返回无权用户；节点禁用和 session 过期后不计入。多租户模型仍须独立验收，不能将该过滤当作已完成租户隔离。

## 6. 计费与失败边界（重要限制）

### 官方 V2bX 不是持久批次客户端

证据：[node/user.go](https://github.com/wyx2685/V2bX/blob/v0.4.0/node/user.go#L10-L59) 的 `reportUserTrafficTask()` 先调用 `GetUserTrafficSlice(tag,true)` 再 POST；[core/sing/user.go](https://github.com/wyx2685/V2bX/blob/v0.4.0/core/sing/user.go#L137-L172) 和 [core/xray/user.go](https://github.com/wyx2685/V2bX/blob/v0.4.0/core/xray/user.go#L60-L94) 在 `reset=true` 时清零计数。

因此上报失败后控制器仅记录日志，下一轮不会自动恢复这些已清零字节；重启也没有类似 7Node 的持久 outbox。旧 `push` 没有 epoch、batch ID、sequence。面板的内容指纹既可能吞掉内容相同的新批次，也不能可靠区分变化报文的重试。**官方 release 接通且正常网络计量通过，不等于其故障计费达到严格标准。** 不修改客户端协议或增加持久桥接层就不能给出 exactly-once 承诺。

### 7Node batch v1 的独立保证

- 201 为新账、200 为精确重复、409 为身份或载荷冲突。
- 兼容 batch 用户映射失败时，7Board 显式 rollback 成功后给出 422 `error=traffic_user_unknown,applied=false,batch_id,node_epoch,sequence`。
- 7Node 验证回滚收据和完整身份，才把原字节存入有界拒绝队列并继续后续 pending；恢复授权后 `--traffic-retry-rejected <sequence>` 使用原身份重发。
- 其他 4xx/409/5xx/timeout/畸形响应仍是 `Uncertain`，不能仅凭 HTTP 状态猜测未入账。连接尚未建立失败为 `NotSent`。
- 拒绝队列上限 256，满时发送前背压；这不是吞掉欠账。混合批次中的正常用户也会随原批次保留，需修复后对账。

## 7. 可重复测试工具与通过标准

- `src/native_postgres_tests.rs`：0001–0004 重复迁移、并发重复、授权/绑定、回滚、模式门禁、80 Mbps 数据库投影、跨节点 IP 去重/过期/用户可见性。
- `tools/acceptance/e2e_remote.py`：实际 7Board + PostgreSQL + 7Node，34 条 TCP/UDP/传输/复用用例，精确字节对账、重启旧账不重放且新账精确、201/200/409/401/旧路径拒绝、真实过期拒绝和修复重放。
- `tools/acceptance/v2bx_remote.py`：官方 V2bX + 官方 sing-box，11 用例（7 协议基础、Hysteria2 obfs、VLESS WS、VMess gRPC、Trojan WS）；先测 JSON fallback、ETag/304、alive/alivelist/status、错误 token，再转发 TCP/UDP 并核对有流量和 ledger/user 一致。
- 本机调用器在 `.Codex/project-ops/run-linux-{postgres-acceptance,e2e,v2bx}.py`；V2bX 上传前冻结输入快照，核对本机/远端 SHA-256 后才创建测试库。
- 只新增 `/opt/7board-acceptance-*`、`sevenboard_test_*`、loopback 进程；前后核对现有服务 PID/重启数/状态、旧服务 ELF 哈希、旧站 schema 和 batch 数，不改服务、域名、Google 文档或探针。
- V2bX 的计量至少须覆盖每用例 69,000 字节/方向且用户累计值与 ledger 相等。此处若协议包装字节使计数增加，会如实记录，不能冒充 7Node 的应用字节精确保证。

## 8. 已取得证据与剩余门禁

- `linux-postgres-acceptance-507c216a9abf.json`：PASS；真实 Linux PostgreSQL 事务与 alivelist/speed 断言。
- `linux-e2e-fbd7794ffe17.json`：PASS；34 用例、4,692,000 字节精确、拒绝恢复、80 Mbps。此版重启新增流量断言较弱，后续增强版本优先。
- `linux-e2e-313ba1d6eae2.json`：PASS；进一步要求重启后新增各 1,000 字节精确入账，idle 没有新批次。
- `linux-v2bx-c80b0d212f36.json`：FAIL 于上传哈希校验，尚未建测试库或运行客户端；已以冻结快照方式修复夹具并重试，不把这次失败改写为 PASS。
- `linux-v2bx-59be6bc8b9b1.json`：**PASS**，`inner_status=PASS`。官方未修改 V2bX v0.4.0（sing core）与 7Board 接通，11 用例全部通过：VLESS、VMess、Trojan、Shadowsocks、AnyTLS、Hysteria2、TUIC、Hysteria2-salamander、VLESS-WS、VMess-gRPC、Trojan-WS。每节点实测各 69,000 字节上/下行，HTTP 契约通过，ledger 与用户累计一致；7Board VmHWM 7 MiB、V2bX 74 MiB（仅本夹具，不是容量承诺）；现有服务/候选库标记前后相同。
- V2bX 结果必须检查 `inner_status` 和具体用例/账本，不只看调用器退出码。上面 PASS 不覆盖 Xray core、全部协议变体、重启故障持久化或生产链路。
- 剩余：Hysteria v1、REALITY/SS2022 密钥引用、WSS/私有 CA、证书续期、目标规模负载、长期稳定性、多租户隔离、官方 V2bX 故障上报持久化、全 XBoard 业务/UI parity。
- 独立代码审查 Agent 本轮 Provider 失败；当前主 Agent 自检和复现测试不能替代独立审查签字。整体项目保持 PARTIAL，禁止生产切换。
