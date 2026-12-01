import { useMemo, useState } from 'react'
import type { AdminSummary } from '../../api/contract'
import { fmtBytes, fmtNum, fmtTime } from '../../lib/format'

export type DashboardMetric = { value?: string | number | null; hint?: string; trend?: string; icon?: string }
export type RevenuePoint = { date: string; amount?: number | null; count?: number | null; commission?: number | null; commissionCount?: number | null }
export type DashboardRevenue = { income?: number | null; commission?: number | null; incomeCount?: number | null; commissionCount?: number | null; averageOrder?: number | null; commissionRate?: number | null; hasSeries: boolean; series?: RevenuePoint[] }

type ChartMode = 'amount' | 'count'

function numberValue(value: number | null | undefined, mode: ChartMode) {
  if (value == null || !Number.isFinite(value)) return null
  return mode === 'amount' ? value / 100 : value
}

function RevenueChart({ series, mode }: { series: RevenuePoint[]; mode: ChartMode }) {
  const points = useMemo(() => series.map((item) => {
    const income = numberValue(mode === 'amount' ? item.amount : item.count, mode)
    const commission = numberValue(mode === 'amount' ? item.commission : item.commissionCount, mode)
    return { ...item, income, commission }
  }).filter((item) => item.income != null || item.commission != null), [mode, series])
  if (points.length === 0) return <div className="xb-chart-empty"><div className="xb-chart-grid" /><span>当前范围没有可展示的收入序列。</span></div>

  const width = 720
  const height = 116
  const left = 12
  const right = 12
  const top = 12
  const bottom = 24
  const values = points.flatMap((point) => [point.income, point.commission]).filter((value): value is number => value != null)
  const max = Math.max(...values, 1)
  const x = (index: number) => points.length === 1 ? width / 2 : left + index * ((width - left - right) / (points.length - 1))
  const y = (value: number) => top + (1 - value / max) * (height - top - bottom)
  const line = (key: 'income' | 'commission') => points.map((point, index) => point[key] == null ? null : `${x(index).toFixed(1)},${y(point[key] as number).toFixed(1)}`).filter(Boolean).join(' ')
  const label = (point: RevenuePoint) => point.date.slice(5)
  const formatter = (value: number) => mode === 'amount' ? `¥${value.toFixed(2)}` : `${Math.round(value)} 笔`

  return <div className="xb-chart-wrap" aria-label={mode === 'amount' ? '收入金额趋势图' : '交易数量趋势图'}>
    <svg className="xb-revenue-chart" viewBox={`0 0 ${width} ${height}`} role="img">
      {[0.25, 0.5, 0.75, 1].map((ratio) => <line key={ratio} x1={left} x2={width - right} y1={y(max * ratio)} y2={y(max * ratio)} className="xb-chart-line" />)}
      <polyline points={line('income')} className="xb-chart-income" fill="none" />
      <polyline points={line('commission')} className="xb-chart-commission" fill="none" />
      {points.map((point, index) => <g key={`${point.date}-${index}`}>
        {point.income != null ? <circle cx={x(index)} cy={y(point.income)} r="3.5" className="xb-chart-dot-income"><title>{`${point.date} · 收入 ${formatter(point.income)}`}</title></circle> : null}
        {point.commission != null ? <circle cx={x(index)} cy={y(point.commission)} r="3.5" className="xb-chart-dot-commission"><title>{`${point.date} · 佣金 ${formatter(point.commission)}`}</title></circle> : null}
        <text x={x(index)} y={height - 8} textAnchor="middle" className="xb-chart-label">{label(point)}</text>
      </g>)}
    </svg>
    <div className="xb-chart-legend"><span><i className="xb-legend-income" />收入</span><span><i className="xb-legend-commission" />佣金</span><em>峰值 {formatter(max)}</em></div>
  </div>
}

export function DashboardHome({ summary, metrics, revenue, loading, onRefresh }: { summary: AdminSummary | null; metrics?: Record<string, DashboardMetric>; revenue?: DashboardRevenue; loading?: boolean; onRefresh?: () => void }) {
  const [mode, setMode] = useState<ChartMode>('amount')
  const metric = (key: string, fallbackHint: string): DashboardMetric => metrics?.[key] ?? { value: null, hint: fallbackHint }
  const cards = [
    ['todayIncome', '今日收入', '当前接口未提供'],
    ['monthlyIncome', '月收入', '当前接口未提供'],
    ['pendingTickets', '待处理工单', '当前接口未提供'],
    ['pendingCommission', '待处理佣金', '当前接口未提供'],
    ['monthlyNewUsers', '月新增用户', summary ? `统计时间 ${fmtTime(summary.generated_at)}` : '等待摘要数据'],
    ['totalUsers', '总用户', summary ? `管理员 ${fmtNum(summary.users.admins)}` : '等待摘要数据'],
    ['monthlyUpload', '月上传', '当前接口未提供'],
    ['monthlyDownload', '月下载', '当前接口未提供'],
  ] as const
  return <div className="xb-dashboard">
    <div className="xb-page-title-row"><div><p>平台运营概况 · 数据来自当前可用管理接口</p></div><button className="xb-primary-button" onClick={onRefresh} disabled={loading}>{loading ? '刷新中…' : '刷新数据'}</button></div>
    <section className="xb-stat-grid" aria-label="运营统计">
      {cards.map(([key, label, fallback]) => { const item = metric(key, fallback); return <article className="xb-stat-card" key={key}><div className="xb-stat-head"><span>{label}</span><i>{item.icon ?? '◌'}</i></div><strong>{item.value === null || item.value === undefined ? '—' : item.value}</strong><small>{item.trend ?? item.hint ?? fallback}</small></article> })}
    </section>
    <section className="xb-revenue-card"><div className="xb-card-header"><div><h3>Revenue Overview</h3><p>最近 30 天 · 收入与佣金趋势</p></div><div className="xb-revenue-controls"><button className="xb-select" type="button">最近 30 天⌄</button><button className={`xb-toggle${mode === 'amount' ? ' is-active' : ''}`} type="button" onClick={() => setMode('amount')}>Amount</button><button className={`xb-toggle${mode === 'count' ? ' is-active' : ''}`} type="button" onClick={() => setMode('count')}>Count</button></div></div><div className="xb-revenue-summary"><div><span>Total Income</span><strong>{revenue?.income == null ? '—' : `¥${(revenue.income / 100).toFixed(2)}`}</strong><small>{revenue?.incomeCount == null ? '统计接口尚未提供收入序列' : `${revenue.incomeCount} 笔交易`}</small></div><div><span>Total Commission</span><strong>{revenue?.commission == null ? '—' : `¥${(revenue.commission / 100).toFixed(2)}`}</strong><small>{revenue?.commissionRate == null ? '统计接口尚未提供佣金序列' : `佣金率 ${revenue.commissionRate.toFixed(2)}%`}</small></div><div><span>当前节点流量</span><strong>{summary ? `${fmtBytes(summary.traffic.up_bytes + summary.traffic.down_bytes)}` : '—'}</strong><small>{summary ? `${fmtNum(summary.fabric.online_users)} 位在线用户` : '等待摘要数据'}</small></div></div><RevenueChart series={revenue?.series ?? []} mode={mode} /></section>
    <details className="xb-diagnostic-fold"><summary><span>运行状态</span><small>原生 7Board diagnostics · 不影响运营统计</small><b>⌄</b></summary>{summary ? <div className="xb-diagnostic-grid"><div><span>逻辑节点</span><strong>{fmtNum(summary.fabric.logical_nodes)}</strong></div><div><span>在线成员</span><strong>{fmtNum(summary.fabric.online_members)} / {fmtNum(summary.fabric.members)}</strong></div><div><span>流量批次</span><strong>{fmtNum(summary.traffic.batches)}</strong></div><div><span>最近批次</span><strong>{fmtTime(summary.traffic.last_batch_at)}</strong></div></div> : <p className="xb-empty-inline">摘要数据尚未加载。</p>}</details>
  </div>
}
