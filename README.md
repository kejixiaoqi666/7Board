# 7Board

7Board 现在是 PostgreSQL 原生的新一代 Rust/Tokio 控制面。它使用自己的领域模型和迁移；主业务使用 `/api/v1`，同一进程还提供窄的 `/api/v2` 与 `/api/v1/server/UniProxy/*` XBoard/7Node wire 适配层。旧 XBoard 生产服务继续独立运行；本仓库只构建新的 7Board 候选，完成替代验收和回滚演练前不触碰旧生产。

面板与 7Node 的职责分开：7Board 管理 PostgreSQL 中的身份、订阅、订单、逻辑节点、多 VPS 成员、在线会话、流量账本、证书策略和审计；协议内核、AnyTLS/REALITY、流量采集和真实线路运行由 7Node 负责。架构和验收门禁见 [docs/POSTGRES_NATIVE_ARCHITECTURE.md](docs/POSTGRES_NATIVE_ARCHITECTURE.md)。

当前原生接口合同见 [docs/API_V1.md](docs/API_V1.md)。节点协议、字段和秘密的统一标准见 [docs/PROTOCOL_SPEC.md](docs/PROTOCOL_SPEC.md)，代码侧唯一事实来源是 `src/protocols.rs`。

管理员用户状态、订阅读取、套餐保存、订单手工结算和证书状态查看已经进入原生 `/api/v1`；订单结算在 PostgreSQL 事务内创建或顺延订阅并写入审计。7Node 可用成员身份按 revision 拉取脱敏配置，并回报自续期证书状态。

管理页的运行摘要使用有界查询显示用户、在线会话、流量和逻辑节点成员；节点表按逻辑节点分页并聚合多个 VPS 成员，不把历史迁移样本当作在线状态。

默认 `/` 和 `/admin` 挂载新的原生管理页；它只请求当前 `/api/v1` 游标页，旧 `web/index.html` 不会被新服务加载。

## Local

```powershell
$env:SEVENBOARD_BUILD_ID = 'local'
cargo test --locked
cargo run --release
```

默认监听地址是 `127.0.0.1:18120`。`/healthz` 只检查进程存活；没有 `SEVENBOARD_DATABASE_URL`、连接失败或 schema marker 缺失时 `/readyz` 返回 `503`，防止空壳候选被误认为已经接入 PostgreSQL。

PostgreSQL 原生开发示例：

```powershell
$env:SEVENBOARD_DATABASE_URL = 'postgres://sevenboard:REDACTED@127.0.0.1:5432/sevenboard'
$env:SEVENBOARD_DB_MIGRATE = 'false'
cargo run --release
```

首次在隔离数据库上应用仓库迁移时，显式设置 `$env:SEVENBOARD_DB_MIGRATE = 'true'`；生产服务默认不自动改表。候选现要求 0001–0004 和 schema marker v4，其中 0004 默认保持所有成员的旧计量模式；未完成受控迁移时 `/readyz` 返回 `503`，不能把进程存活冒充成业务可用。生产写入只连接 PostgreSQL 原生 schema，并通过事务、幂等键和审计完成。

当前 PostgreSQL 迁移状态、表模型和验收门禁见 [docs/POSTGRES_NATIVE_ARCHITECTURE.md](docs/POSTGRES_NATIVE_ARCHITECTURE.md)。

## Design constraints

- Rust/Tokio is the only canary runtime; PHP, Swoole, Octane, Horizon and Redis are not required.
- PostgreSQL is the only database target. The default package has no MySQL feature; the XBoard compatibility route is a wire adapter over PostgreSQL, not a second MySQL runtime. A local PostgreSQL instance is required for ready/business tests; no SQLite fallback is used by the runtime.
- The browser uses bounded cursor pages and only renders the current table window; it does not fetch a synthetic 100,000-row dataset into production storage.
- WebSocket payloads use a bounded broadcast channel, authentication, heartbeats and resync events. Sensitive protocol configuration is never sent to the browser.
- Node protocol and certificate columns are edited through optimistic, size-limited object patches. Browser detail responses recursively redact inline secrets; 7Node environment-variable references are the only supported path for DNS credentials and certificate material.
- Payment provider回调、余额扣款/退款和真实 7Node 协议配置下发仍是独立集成门禁；当前实现订阅令牌轮换、订阅内容输出、管理员手工订单结算及隔离候选验收路径，不能据此宣称已接入生产支付。
