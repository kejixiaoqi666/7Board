import { useEffect, useRef, useState, type ReactNode } from 'react'
import { AdminApiProvider, useAdminApi, useXboardAdminApi } from './api/client'
import { normalizeError, type AdminApiError } from './api/contract'
import { XBoardShell } from './components/XBoardShell'
import { AuditPage } from './pages/AuditPage'
import { CapabilitiesPage } from './pages/CapabilitiesPage'
import { DashboardHome } from './pages/dashboard/DashboardHome'
import { UsersPage } from './pages/users/UsersPage'
import { NodesPage } from './pages/nodes/NodesPage'
import { PlansPage } from './pages/plans/PlansPage'
import { OrdersPage } from './pages/orders/OrdersPage'
import { TicketsPage } from './pages/tickets/TicketsPage'
import { CouponsPage } from './pages/coupons/CouponsPage'
import { GiftCardPage } from './pages/giftcard/GiftCardPage'
import { GroupsPage } from './pages/servers/GroupsPage'
import { RoutesPage } from './pages/servers/RoutesPage'
import { MachinesPage } from './pages/servers/MachinesPage'
import { NoticesPage } from './pages/content/NoticesPage'
import { KnowledgePage } from './pages/content/KnowledgePage'
import { PaymentsPage } from './pages/payment/PaymentsPage'
import { SystemConfigPage } from './pages/system/SystemConfigPage'
import { ThemesPage } from './pages/system/ThemesPage'
import { PluginsPage } from './pages/system/PluginsPage'
import { LoginPage } from './pages/LoginPage'
import { SchemaPage } from './pages/SchemaPage'
import { navigate, useRoute, type RoutePath } from './lib/router'
import { clearSession, useSession } from './lib/session'
import { useResource } from './lib/useResource'
import { fmtBytes } from './lib/format'
import { adminRuntime } from './app/runtime'

function DiagnosticsIndex({ onNavigate }: { onNavigate: (path: string) => void }) {
  return <div className="xb-diagnostics-index"><h2>系统诊断</h2><p>这里保留 7Board 原生运行时诊断工具，不属于 XBoard 业务工作台。</p><div className="xb-diagnostic-links"><button onClick={() => onNavigate('/diagnostics/audit')}>审计日志</button><button onClick={() => onNavigate('/diagnostics/capabilities')}>能力矩阵</button><button onClick={() => onNavigate('/diagnostics/schema')}>数据结构</button></div></div>
}

function PlaceholderPage({ title }: { title: string }) {
  return <div className="xb-placeholder"><span className="xb-placeholder-kicker">XBoard workspace</span><h2>{title}</h2><p>该业务入口已按固定后台导航接入，真实领域接口适配后开放完整操作。当前不显示伪造数据。</p><span className="xb-placeholder-state">接口适配中</span></div>
}

function DashboardRoute() {
  const api = useAdminApi()
  const xboard = useXboardAdminApi()
  const dashboard = useResource((signal) => api.summary({ signal }), [api])
  const stats = useResource((signal) => xboard.getStats(signal), [xboard])
  const revenueResource = useResource((signal) => {
    const end = new Date()
    const start = new Date(end)
    start.setDate(start.getDate() - 29)
    const day = (value: Date) => value.toISOString().slice(0, 10)
    return xboard.getOrder({ start_date: day(start), end_date: day(end) }, signal)
  }, [xboard])
  const statsData = stats.state.phase === 'ready' && stats.state.data && typeof stats.state.data === 'object' ? (stats.state.data as Record<string, unknown>) : null
  const revenueData = revenueResource.state.phase === 'ready' && revenueResource.state.data && typeof revenueResource.state.data === 'object' ? (revenueResource.state.data as Record<string, unknown>) : null
  const revenuePayload = revenueData?.data && typeof revenueData.data === 'object' ? revenueData.data as Record<string, unknown> : null
  const revenueSummary = revenuePayload?.summary && typeof revenuePayload.summary === 'object' ? revenuePayload.summary as Record<string, unknown> : null
  const revenueList = Array.isArray(revenuePayload?.list) ? revenuePayload.list : []
  const revenueValue = (key: string) => typeof revenueSummary?.[key] === 'number' ? Number(revenueSummary[key]) : null
  const revenueSeries = revenueList.flatMap((entry) => {
    if (!entry || typeof entry !== 'object') return []
    const item = entry as Record<string, unknown>
    if (typeof item.date !== 'string') return []
    const type = typeof item.type === 'string' ? item.type : ''
    const value = typeof item.value === 'number' ? item.value : null
    const isCommission = type.includes('佣金') || type.toLowerCase().includes('commission')
    return [{ date: item.date, amount: isCommission ? null : (typeof item.paid_total === 'number' ? item.paid_total : value), count: isCommission ? null : (typeof item.paid_count === 'number' ? item.paid_count : null), commission: isCommission ? (typeof item.commission_total === 'number' ? item.commission_total : value) : (typeof item.commission_total === 'number' ? item.commission_total : null), commissionCount: typeof item.commission_count === 'number' ? item.commission_count : null }]
  })
  const dashboardRevenue = { income: revenueValue('paid_total'), commission: revenueValue('commission_total'), incomeCount: revenueValue('paid_count'), commissionCount: revenueValue('commission_count'), averageOrder: revenueValue('avg_paid_amount'), commissionRate: revenueValue('commission_rate'), hasSeries: revenueSeries.length > 0, series: revenueSeries }
  const asNumber = (key: string) => typeof statsData?.[key] === 'number' ? Number(statsData[key]) : null
  const amount = (value: number | null) => value === null ? null : `¥${(value / 100).toFixed(2)}`
  const metrics = statsData ? {
    todayIncome: { value: amount(asNumber('todayIncome')), hint: '今日已支付订单' }, monthlyIncome: { value: amount(asNumber('currentMonthIncome')), hint: '本月已支付订单' }, pendingTickets: { value: asNumber('ticketPendingTotal'), hint: '需要处理的工单' }, pendingCommission: { value: asNumber('commissionPendingTotal'), hint: '待确认佣金订单数' }, monthlyNewUsers: { value: asNumber('currentMonthNewUsers'), hint: '本月注册用户' }, totalUsers: { value: asNumber('totalUsers'), hint: `活跃用户 ${asNumber('activeUsers') ?? '—'}` }, monthlyUpload: { value: statsData.monthTraffic && typeof statsData.monthTraffic === 'object' && typeof (statsData.monthTraffic as Record<string, unknown>).upload === 'number' ? fmtBytes(Number((statsData.monthTraffic as Record<string, unknown>).upload)) : null, hint: '本月上传流量' }, monthlyDownload: { value: statsData.monthTraffic && typeof statsData.monthTraffic === 'object' && typeof (statsData.monthTraffic as Record<string, unknown>).download === 'number' ? fmtBytes(Number((statsData.monthTraffic as Record<string, unknown>).download)) : null, hint: '本月下载流量' },
  } : undefined
  return <DashboardHome summary={dashboard.state.phase === 'ready' ? dashboard.state.data : null} metrics={metrics} revenue={dashboardRevenue} loading={dashboard.state.phase === 'loading' || stats.state.phase === 'loading' || revenueResource.state.phase === 'loading'} onRefresh={() => { dashboard.reload(); stats.reload(); revenueResource.reload() }} />
}

function ShellPage({ route, email, onRelogin, onLogout, onTheme, onLocale, onNavigate }: { route: RoutePath; email?: string; onRelogin: () => void; onLogout: () => void; onTheme: () => void; onLocale: () => void; onNavigate: (path: RoutePath) => void }) {
  const xboard = useXboardAdminApi()
  let page: ReactNode
  if (route === '/') page = <DashboardRoute />
  else if (route === '/business/users') page = <UsersPage api={xboard} />
  else if (route === '/business/nodes') page = <NodesPage api={xboard} />
  else if (route === '/business/plans') page = <PlansPage api={xboard} />
  else if (route === '/business/orders') page = <OrdersPage api={xboard} />
  else if (route === '/business/tickets') page = <TicketsPage api={xboard} />
  else if (route === '/business/coupons') page = <CouponsPage api={xboard} />
  else if (route === '/business/gift-card') page = <GiftCardPage api={xboard} />
  else if (route === '/business/groups') page = <GroupsPage api={xboard} />
  else if (route === '/business/routes') page = <RoutesPage api={xboard} />
  else if (route === '/business/machine') page = <MachinesPage api={xboard} />
  else if (route === '/business/notice') page = <NoticesPage api={xboard} />
  else if (route === '/business/knowledge') page = <KnowledgePage api={xboard} />
  else if (route === '/business/payment') page = <PaymentsPage api={xboard} />
  else if (route === '/business/system') page = <SystemConfigPage api={xboard} />
  else if (route === '/business/theme') page = <ThemesPage api={xboard} />
  else if (route === '/business/plugin') page = <PluginsPage api={xboard} />
  else if (route === '/diagnostics/audit') page = <AuditPage onRelogin={onRelogin} />
  else if (route === '/diagnostics/capabilities') page = <CapabilitiesPage onRelogin={onRelogin} />
  else if (route === '/diagnostics/schema') page = <SchemaPage onRelogin={onRelogin} />
  else if (route === '/diagnostics') page = <DiagnosticsIndex onNavigate={(path) => onNavigate(path as RoutePath)} />
  else page = <PlaceholderPage title="管理模块" />
  return <XBoardShell path={route} email={email} version={adminRuntime.version} onNavigate={(path) => onNavigate(path as RoutePath)} onLogout={onLogout} onTheme={onTheme} onLocale={onLocale}>{page}</XBoardShell>
}

function Router() {
  const api = useAdminApi()
  const route = useRoute()
  const session = useSession()
  const verifiedToken = useRef<string | null>(null)
  const [verification, setVerification] = useState<'idle' | 'checking' | 'ready' | 'failed'>('idle')
  const [verificationError, setVerificationError] = useState<AdminApiError | null>(null)
  const [dark, setDark] = useState(adminRuntime.theme === 'dark')

  useEffect(() => {
    document.documentElement.dataset.theme = dark ? 'dark' : 'light'
  }, [dark])

  useEffect(() => {
    if (!session) {
      verifiedToken.current = null
      setVerification('idle')
      setVerificationError(null)
      if (route !== '/login') navigate('/login', true)
      return
    }
    if (verifiedToken.current === session.authData) {
      if (route === '/login') navigate('/', true)
      return
    }
    let disposed = false
    setVerification('checking')
    setVerificationError(null)
    api.me().then(() => {
      if (disposed) return
      verifiedToken.current = session.authData
      setVerification('ready')
      if (route === '/login') navigate('/', true)
    }, (error) => {
      if (disposed) return
      const normalized = normalizeError(error)
      setVerificationError(normalized)
      setVerification('failed')
      if (normalized.kind === 'unauthorized') {
        api.clearToken(); clearSession(); navigate('/login', true)
      }
    })
    return () => { disposed = true }
  }, [api, route, session])

  if (!session) return route === '/login' ? <LoginPage /> : null
  if (verification === 'checking' || verification === 'idle') return <div className="state state-loading" role="status"><span className="spinner" aria-hidden="true" /><span>正在验证管理员会话…</span></div>
  if (verification === 'failed' && verificationError) return <main className="login-wrap"><div className="login-card"><strong>无法验证管理员会话</strong><p className="muted">管理服务暂不可用（{verificationError.code}）。</p><button className="btn btn-primary btn-block" onClick={() => window.location.reload()}>重新验证</button></div></main>
  if (route === '/login') return null
  const relogin = () => { api.clearToken(); clearSession(); navigate('/login') }
  const logout = () => { api.logout().catch(() => undefined).finally(relogin) }
  return <ShellPage route={route} email={session.email} onRelogin={relogin} onLogout={logout} onTheme={() => setDark((value) => !value)} onLocale={() => undefined} onNavigate={(path) => navigate(path)} />
}

export function App() {
  return <AdminApiProvider><Router /></AdminApiProvider>
}
