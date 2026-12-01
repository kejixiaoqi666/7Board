import { useMemo, useState } from 'react'
import { useAdminApi } from '../api/client'
import type { AdminSchemaColumn } from '../api/contract'
import { Empty, PageHeader, Resource, StatusBanner } from '../components/ui'
import { fmtNum } from '../lib/format'
import { useResource } from '../lib/useResource'

function groupByTable(cols: AdminSchemaColumn[]): [string, AdminSchemaColumn[]][] {
  const m = new Map<string, AdminSchemaColumn[]>()
  for (const c of cols) {
    const list = m.get(c.table)
    if (list) list.push(c)
    else m.set(c.table, [c])
  }
  return [...m.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([t, list]) => [t, list.sort((x, y) => x.position - y.position)])
}

export function SchemaPage({ onRelogin }: { onRelogin: () => void }) {
  const api = useAdminApi()
  const { state, reload } = useResource((signal) => api.schema({ signal }), [api])
  const [q, setQ] = useState('')
  const needle = q.trim().toLowerCase()
  const tables = useMemo(
    () =>
      state.phase === 'ready'
        ? groupByTable(state.data.columns).filter(([t]) => !needle || t.toLowerCase().includes(needle))
        : [],
    [state, needle],
  )
  return (
    <>
      <PageHeader
        title="数据结构"
        desc="数据库 public schema 的字段快照"
        actions={
          <>
            <input
              className="search"
              type="search"
              placeholder="筛选表名"
              aria-label="筛选表名"
              value={q}
              onChange={(e) => setQ(e.target.value)}
            />
            <button className="btn" onClick={reload}>刷新</button>
          </>
        }
      />
      <Resource state={state} onRetry={reload} onRelogin={onRelogin}>
        {(d) =>
          d.columns.length === 0 ? (
            <Empty title="没有表结构" desc="后端未返回任何字段。" />
          ) : (
            <>
              <StatusBanner status={d.truncated ? 'degraded' : 'ok'}>
                快照已被截断：字段数超过上限，仅显示部分表结构。
              </StatusBanner>
              <p className="muted">
                Schema <code className="mono">{d.schema}</code> · {fmtNum(d.table_count)} 张表 · {fmtNum(d.column_count)} 个字段
              </p>
              {tables.length === 0 ? (
                <Empty title="没有匹配的表" desc={`没有名称包含“${q}”的表。`} />
              ) : (
                tables.map(([name, cols]) => (
                  <section className="panel" key={name}>
                    <div className="panel-head">
                      <h2 className="mono">{name}</h2>
                      <span className="muted">{cols.length} 列</span>
                    </div>
                    <table className="table">
                      <thead>
                        <tr><th>#</th><th>字段</th><th>类型</th><th>UDT</th><th>可空</th></tr>
                      </thead>
                      <tbody>
                        {cols.map((c) => (
                          <tr key={c.column}>
                            <td className="muted">{c.position}</td>
                            <td className="mono">{c.column}</td>
                            <td className="mono muted">{c.data_type}</td>
                            <td className="mono muted">{c.udt}</td>
                            <td>{c.nullable ? '是' : '否'}</td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </section>
                ))
              )}
            </>
          )
        }
      </Resource>
    </>
  )
}
