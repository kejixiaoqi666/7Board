import { useAdminApi } from '../api/client'
import type { AdminSummary, HealthState } from '../api/contract'
import { PageHeader, Resource, StatusBadge, StatusBanner } from '../components/ui'
import { fmtBytes, fmtNum, fmtTime } from '../lib/format'
import { useResource } from '../lib/useResource'

interface Check {
  name: string
  status: HealthState
  detail: string
}

/** 由真实 summary 推导健康状态：节点全部离线、从未入账流量、仍存在旧采样数据。 */
function deriveChecks(s: AdminSummary): Check[] {
  const f = s.fabric
  const fabric: Check =
    f.members === 0
      ? { name: 'fabric', status: 'degraded', detail: '尚无节点成员' }
      : f.online_members === 0
        ? { name: 'fabric', status: 'degraded', detail: `${f.members} 个成员全部离线` }
        : { name: 'fabric', status: 'ok', detail: `${f.online_members}/${f.members} 成员在线，${f.online_sessions} 会话` }
  const traffic: Check =
    s.traffic.batches === 0
      ? { name: 'traffic', status: 'degraded', detail: '尚未收到任何流量批次' }
      : { name: 'traffic', status: 'ok', detail: `最近批次 ${fmtTime(s.traffic.last_batch_at)}` }
  const legacyCount = s.legacy_samples.traffic + s.legacy_samples.machine_load
  const legacy: Check =
    legacyCount > 0
      ? { name: 'legacy_samples', status: 'shadow', detail: `旧采样 流量 ${fmtNum(s.legacy_samples.traffic)} / 负载 ${fmtNum(s.legacy_samples.machine_load)}` }
      : { name: 'legacy_samples', status: 'ok', detail: '无旧采样数据' }
  return [fabric, traffic, legacy]
}

function worst(checks: Check[]): HealthState {
  if (checks.some((c) => c.status === 'degraded')) return 'degraded'
  if (checks.some((c) => c.status === 'shadow')) return 'shadow'
  return 'ok'
}

export function DashboardPage({ onRelogin }: { onRelogin: () => void }) {
  const api = useAdminApi()
  const { state, reload } = useResource((signal) => api.summary({ signal }), [api])
  return (
    <>
      <PageHeader
        title="仪表盘"
        desc="系统运行摘要"
        actions={<button className="btn" onClick={reload}>刷新</button>}
      />
      <Resource state={state} onRetry={reload} onRelogin={onRelogin}>
        {(s) => {
          const checks = deriveChecks(s)
          const overall = worst(checks)
          const cards: { label: string; value: string; hint?: string }[] = [
            { label: '用户', value: fmtNum(s.users.total), hint: `管理员 ${fmtNum(s.users.admins)}` },
            { label: '有效/待生效订阅', value: fmtNum(s.subscriptions.active_or_pending) },
            { label: '在售套餐', value: fmtNum(s.plans.active) },
            { label: '订单', value: fmtNum(s.orders.total) },
            { label: '逻辑节点', value: fmtNum(s.fabric.logical_nodes), hint: `成员 ${fmtNum(s.fabric.members)}` },
            { label: '在线用户', value: fmtNum(s.fabric.online_users), hint: `会话 ${fmtNum(s.fabric.online_sessions)}` },
            { label: '上行流量', value: fmtBytes(s.traffic.up_bytes) },
            { label: '下行流量', value: fmtBytes(s.traffic.down_bytes), hint: `${fmtNum(s.traffic.ledger_entries)} 条账本` },
          ]
          return (
            <>
              <StatusBanner status={overall}>
                {overall === 'degraded'
                  ? '部分组件处于降级状态，数据可能不完整或存在延迟。'
                  : '存在旧版采样数据，处于兼容/影子观察阶段。'}
              </StatusBanner>
              <section className="stat-grid" aria-label="关键计数">
                {cards.map((c) => (
                  <article className="stat" key={c.label}>
                    <span className="stat-label">{c.label}</span>
                    <strong className="stat-value">{c.value}</strong>
                    {c.hint ? <span className="stat-hint">{c.hint}</span> : null}
                  </article>
                ))}
              </section>
              <section className="panel">
                <div className="panel-head">
                  <h2>组件状态</h2>
                  <StatusBadge state={overall} />
                </div>
                <table className="table">
                  <thead>
                    <tr><th>组件</th><th>状态</th><th>说明</th></tr>
                  </thead>
                  <tbody>
                    {checks.map((c) => (
                      <tr key={c.name}>
                        <td className="mono">{c.name}</td>
                        <td><StatusBadge state={c.status} /></td>
                        <td className="muted">{c.detail}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
                <p className="muted foot">生成于 {fmtTime(s.generated_at)}</p>
              </section>
            </>
          )
        }}
      </Resource>
    </>
  )
}
