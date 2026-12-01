import { useAdminApi } from '../api/client'
import type { AdminFeatureFlags } from '../api/contract'
import { Empty, PageHeader, Resource, StatusBadge, StatusBanner } from '../components/ui'
import { useResource } from '../lib/useResource'

function featureState(f: AdminFeatureFlags) {
  if (f.read && f.write) return 'enabled' as const
  if (f.read) return 'readonly' as const
  return 'disabled' as const
}

export function CapabilitiesPage({ onRelogin }: { onRelogin: () => void }) {
  const api = useAdminApi()
  const { state, reload } = useResource((signal) => api.capabilities({ signal }), [api])
  return (
    <>
      <PageHeader
        title="能力矩阵"
        desc="各功能域的读写开放情况"
        actions={<button className="btn" onClick={reload}>刷新</button>}
      />
      <Resource state={state} onRetry={reload} onRelogin={onRelogin}>
        {(c) => {
          const entries = Object.entries(c.features).sort(([a], [b]) => a.localeCompare(b))
          return (
            <>
              <StatusBanner status={c.legacy_xboard_compatibility ? 'shadow' : 'ok'}>
                已启用旧版 XBoard 兼容层：兼容接口与原生接口并行，请核对双写结果。
              </StatusBanner>
              <section className="panel">
                <dl className="kv">
                  <div><dt>运行时</dt><dd className="mono">{c.runtime}</dd></div>
                  <div><dt>数据库</dt><dd className="mono">{c.database}</dd></div>
                  <div><dt>API 命名空间</dt><dd className="mono">{c.api_namespace}</dd></div>
                  <div><dt>分页上限</dt><dd className="mono">{c.bounded_page_limit}</dd></div>
                  <div><dt>节点上报密钥</dt><dd>{c.node_report_key_required ? '必须' : '不要求'}</dd></div>
                </dl>
              </section>
              {entries.length === 0 ? (
                <Empty title="没有功能项" desc="后端未声明任何功能域。" />
              ) : (
                <div className="cap-grid">
                  {entries.map(([name, flags]) => {
                    const st = featureState(flags)
                    return (
                      <article className={`cap cap-${st}`} key={name}>
                        <div className="cap-top">
                          <h3 className="mono">{name}</h3>
                          <StatusBadge state={st} />
                        </div>
                        <span className="muted">读取：{flags.read ? '是' : '否'} · 写入：{flags.write ? '是' : '否'}</span>
                      </article>
                    )
                  })}
                </div>
              )}
            </>
          )
        }}
      </Resource>
    </>
  )
}
