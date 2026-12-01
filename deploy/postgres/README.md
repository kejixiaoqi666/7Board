# PostgreSQL 隔离候选库

这里的迁移只服务于新的 7Board PostgreSQL 候选，不连接、覆盖或改写旧 XBoard 生产库。

应用顺序：

1. 在独立 PostgreSQL 实例或独立数据库 `sevenboard` 上做备份和权限检查。
2. 使用 `0001_initial.sql` 应用初始结构；应用账号只需要新数据库的建表/写入权限，不需要旧库权限。
3. 用新 7Board 的 `SEVENBOARD_DATABASE_URL` 做 `/readyz`、管理员登录、节点 CRUD 和审计验证。
4. 迁移失败时删除或恢复候选数据库即可；旧 XBoard 生产服务不参与回滚。

## 备份命令

`backup.ps1` 使用 PostgreSQL custom format 创建可恢复备份，并同时写入 SHA-256 manifest。脚本不会把连接串打印到终端，默认拒绝非本机数据库；远程隔离目标必须显式使用 `-AllowRemote`。

```powershell
$env:SEVENBOARD_DATABASE_URL = 'postgresql://sevenboard:<password>@127.0.0.1:5432/sevenboard'
.\backup.ps1 -TargetLabel sevenboard-canary
```

恢复前先验证，不会修改任何数据库：

```powershell
.\verify-backup.ps1 .\backups\sevenboard-canary-<timestamp>.dump .\backups\sevenboard-canary-<timestamp>.dump.manifest.json
```

实际恢复只能进入独立空库，完成表计数、约束、`/readyz` 和管理员登录验证后，才允许作为旧站测试候选。不得把备份直接恢复覆盖现有 XBoard 或运行中的 7Board 数据库。

旧站旧服务的只读封存、源库回滚和独立候选迁移顺序见 维护者私有运维文档。

服务默认把候选面板绑定到 `127.0.0.1:18121`，避免与旧 `sevenboard-canary.service` 的 `18120` 监听冲突。正式部署前由宝塔 Nginx 单独配置新域名和证书，不能复用旧站点的 upstream 或数据库凭据。

`SEVENBOARD_DB_MIGRATE=true` 只允许在隔离候选库首次建库时使用；systemd 服务默认关闭自动迁移。
