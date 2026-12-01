import { useEffect, useMemo, useState, type ReactNode } from 'react'
import { adminNavGroups, dashboardNav, diagnosticNav, type AdminNavGroup } from '../app/navigation'

export function XBoardShell({
  path,
  email,
  version,
  children,
  onNavigate,
  onLogout,
  onTheme,
  onLocale,
}: {
  path: string
  email?: string
  version?: string
  children: ReactNode
  onNavigate: (path: string) => void
  onLogout: () => void
  onTheme: () => void
  onLocale: () => void
}) {
  const activeGroup = useMemo(
    () => [...adminNavGroups, diagnosticNav].find((group) => group.items.some((item) => item.path === path)),
    [path],
  )
  const [collapsed, setCollapsed] = useState(false)
  const [mobileOpen, setMobileOpen] = useState(false)
  const [openGroups, setOpenGroups] = useState<Record<string, boolean>>(() => ({ system: true, nodes: false, subscription: false, users: false, diagnostics: false }))
  useEffect(() => {
    if (activeGroup) setOpenGroups((current) => ({ ...current, [activeGroup.id]: true }))
  }, [activeGroup?.id])
  const [search, setSearch] = useState('')
  const groups = [...adminNavGroups, diagnosticNav]
  const visibleGroups = groups
    .map((group) => ({
      ...group,
      items: group.items.filter((item) => !search.trim() || item.label.includes(search.trim())),
    }))
    .filter((group) => !search.trim() || group.items.length > 0)

  const navigate = (next: string) => {
    onNavigate(next)
    setMobileOpen(false)
  }

  const menu = (
    <>
      <button className="xb-brand" onClick={() => navigate('/')} aria-label="返回仪表盘">
        <span className="xb-brand-mark" aria-hidden="true">↗</span>
        <span>
          <strong>7Board</strong>
          <small>管理控制台</small>
        </span>
      </button>
      <nav className="xb-nav" aria-label="后台导航">
        <button className={`xb-nav-item xb-dashboard ${path === '/' ? 'is-active' : ''}`} onClick={() => navigate('/') }>
          <span className="xb-nav-icon">{dashboardNav.icon}</span><span>{dashboardNav.label}</span>
        </button>
        {visibleGroups.map((group) => (
          <XBoardNavGroup
            key={group.id}
            group={group}
            open={search.trim() ? true : openGroups[group.id] ?? false}
            activePath={path}
            onToggle={() => setOpenGroups((current) => ({ ...current, [group.id]: !current[group.id] }))}
            onNavigate={navigate}
          />
        ))}
      </nav>
      <div className="xb-side-footer">
        <div className="xb-online"><span />运行状态 · 本地控制面</div>
        <div className="xb-user"><span className="xb-avatar">{(email?.[0] ?? 'A').toUpperCase()}</span><span className="xb-user-copy"><strong>{email ?? '管理员'}</strong><small>Owner</small></span><button onClick={onLogout} aria-label="退出登录">↪</button></div>
        <small className="xb-version">{version ?? '7Board native'} · admin</small>
      </div>
    </>
  )

  return (
    <div className={`xb-layout${collapsed ? ' is-collapsed' : ''}`}>
      <aside className={`xb-sidebar${mobileOpen ? ' is-mobile-open' : ''}`}>{menu}</aside>
      {mobileOpen ? <button className="xb-side-mask" onClick={() => setMobileOpen(false)} aria-label="关闭导航" /> : null}
      <main className="xb-main">
        <header className="xb-topbar">
          <div className="xb-top-left"><button className="xb-icon-button xb-mobile-menu" onClick={() => setMobileOpen(true)} aria-label="打开导航">☰</button><button className="xb-icon-button xb-collapse" onClick={() => setCollapsed((value) => !value)} aria-label={collapsed ? '展开侧栏' : '收起侧栏'}>{collapsed ? '»' : '«'}</button><div><h1>{path === '/' ? 'Dashboard' : activeGroup?.items.find((item) => item.path === path)?.label ?? 'Admin'}</h1><span className="xb-breadcrumb">7Board / {path === '/' ? 'Dashboard' : activeGroup?.label ?? 'Workspace'}</span></div></div>
          <div className="xb-top-actions"><label className="xb-menu-search"><span aria-hidden="true">⌕</span><input value={search} onChange={(event) => setSearch(event.target.value)} placeholder="搜索菜单和功能" aria-label="搜索菜单和功能" /></label><button className="xb-icon-button" onClick={onTheme} aria-label="切换主题">☾</button><button className="xb-locale" onClick={onLocale}>中</button><button className="xb-top-avatar" onClick={() => undefined} aria-label="管理员菜单">{(email?.[0] ?? 'A').toUpperCase()}</button></div>
        </header>
        <section className="xb-content">{children}</section>
      </main>
    </div>
  )
}

function XBoardNavGroup({ group, open, activePath, onToggle, onNavigate }: { group: AdminNavGroup; open: boolean; activePath: string; onToggle: () => void; onNavigate: (path: string) => void }) {
  return <section className="xb-nav-group"><button className="xb-group-title" onClick={onToggle} aria-expanded={open}><span className="xb-nav-icon">{group.icon}</span><span>{group.label}</span><span className="xb-chevron">{open ? '⌃' : '⌄'}</span></button>{open ? <div className="xb-group-items">{group.items.map((item) => <button key={item.path} className={`xb-nav-item xb-child${activePath === item.path ? ' is-active' : ''}`} onClick={() => onNavigate(item.path)}><span className="xb-nav-icon">{item.icon}</span><span>{item.label}</span></button>)}</div> : null}</section>
}
