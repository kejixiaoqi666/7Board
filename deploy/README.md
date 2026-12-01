# 部署边界

- `sevenboard-canary.service` 是旧的 XBoard 兼容候选配置，保留作历史回滚资料。本次 PostgreSQL 原生改造不会修改、停止或连接它使用的旧数据库。
- `sevenboard-native.service` 是新的 PostgreSQL 原生 7Board 隔离候选，默认绑定 `127.0.0.1:18121`。它必须使用独立的服务目录、环境文件、日志和 PostgreSQL 数据库。
- 启动时设置 `SEVENBOARD_DB_MIGRATE=true` 会按 `0001_initial.sql`、`0002_migration_support.sql`、`0003_node_compat.sql` 顺序建立或升级 schema；`/readyz` 在版本低于 3 时保持阻断。
- `0003_node_compat.sql` 增加 UUID 到旧 7Node 数字 wire 的投影、成员/用户凭据映射、显式节点成员绑定和哈希订阅令牌表，不创建 MySQL 表，也不复制密码或私钥。订阅令牌原文只在轮换接口响应中出现；同一 machine 可承载多个逻辑节点，因此 machine lookup 索引保持非唯一。
- 新候选只在本地编译和隔离数据库验收通过后才允许部署到生产主机；部署时先新增服务和 upstream，不替换旧服务，不改旧域名 DNS，不复用旧数据库凭据。
