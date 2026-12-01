export type AdminNavItem = {
  path: string
  label: string
  icon: string
  permission?: string
}

export type AdminNavGroup = {
  id: string
  label: string
  icon: string
  items: AdminNavItem[]
}

export const dashboardNav: AdminNavItem = {
  path: '/',
  label: '仪表盘',
  icon: '⌂',
}

export const adminNavGroups: AdminNavGroup[] = [
  {
    id: 'system',
    label: '系统管理',
    icon: '⚙',
    items: [
      { path: '/business/system', label: '系统配置', icon: '◈', permission: 'settings.manage' },
      { path: '/business/plugin', label: '插件管理', icon: '▣', permission: 'settings.manage' },
      { path: '/business/theme', label: '主题配置', icon: '▤', permission: 'settings.manage' },
      { path: '/business/notice', label: '公告管理', icon: '▰', permission: 'content.manage' },
      { path: '/business/payment', label: '支付配置', icon: '▱', permission: 'payments.manage' },
      { path: '/business/knowledge', label: '知识库管理', icon: '▤', permission: 'content.manage' },
    ],
  },
  {
    id: 'nodes',
    label: '节点管理',
    icon: '▤',
    items: [
      { path: '/business/machine', label: '服务器管理', icon: '▰', permission: 'owner' },
      { path: '/business/nodes', label: '节点管理', icon: '◉', permission: 'owner' },
      { path: '/business/groups', label: '权限组管理', icon: '⌘', permission: 'owner' },
      { path: '/business/routes', label: '路由管理', icon: '⌁', permission: 'owner' },
    ],
  },
  {
    id: 'subscription',
    label: '订阅管理',
    icon: '▣',
    items: [
      { path: '/business/plans', label: '套餐管理', icon: '▦', permission: 'plans.manage' },
      { path: '/business/orders', label: '订单管理', icon: '▤', permission: 'owner' },
      { path: '/business/coupons', label: '优惠券管理', icon: '◇', permission: 'coupons.manage' },
      { path: '/business/gift-card', label: '礼品卡管理', icon: '✦', permission: 'giftcard.manage' },
    ],
  },
  {
    id: 'users',
    label: '用户管理',
    icon: '♧',
    items: [
      { path: '/business/users', label: '用户管理', icon: '♙', permission: 'users.manage' },
      { path: '/business/tickets', label: '工单管理', icon: '▱', permission: 'tickets.manage' },
    ],
  },
]

export const diagnosticNav: AdminNavGroup = {
  id: 'diagnostics',
  label: '系统诊断',
  icon: '◌',
  items: [
    { path: '/diagnostics/audit', label: '审计日志', icon: '≡' },
    { path: '/diagnostics/capabilities', label: '能力矩阵', icon: '◎' },
    { path: '/diagnostics/schema', label: '数据结构', icon: '▥' },
  ],
}
