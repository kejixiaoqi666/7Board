import { useCallback, useEffect, useState, type FormEvent } from 'react'
import {
  XboardApiError,
  type XboardAdminApi,
  type XboardGeneratedUser,
  type XboardUserDetail,
  type XboardUserHistoryPage,
  type XboardUserPage,
  type XboardUserPatch,
  type XboardUserRow,
} from '@sevenboard/admin-api'
import { fmtBytes, fmtNum } from '../../lib/format'
import { TrafficResetLogsModal, UserTrafficResetModal } from './TrafficReset'

const PAGE_SIZE = 10
const BYTES_PER_GIB = 1024 ** 3

type UserEditorMode = 'create' | 'edit'

type UserForm = {
  email: string
  password: string
  planId: string
  remarks: string
  banned: boolean
  discount: string
  deviceLimit: string
  speedLimit: string
  trafficLimitGib: string
  expiredAt: string
}

const emptyForm = (): UserForm => ({
  email: '',
  password: '',
  planId: '',
  remarks: '',
  banned: false,
  discount: '',
  deviceLimit: '',
  speedLimit: '',
  trafficLimitGib: '',
  expiredAt: '',
})

function userKey(user: XboardUserRow): number | string | null {
  return user.id ?? user.native_id ?? null
}

function formatTime(value: number | null | undefined): string {
  if (value == null) return '—'
  const date = new Date(value * 1000)
  return Number.isNaN(date.getTime()) ? '—' : date.toLocaleDateString('zh-CN')
}

function formatMoney(value: number | null | undefined): string {
  return value == null ? '—' : `¥${(value / 100).toFixed(2)}`
}

function dateInput(value: number | null | undefined): string {
  if (value == null) return ''
  const date = new Date(value * 1000)
  return Number.isNaN(date.getTime()) ? '' : date.toISOString().slice(0, 10)
}

function errorText(error: unknown): string {
  if (error instanceof XboardApiError) {
    if (error.kind === 'unauthorized') return '管理员会话已失效，请重新登录。'
    if (error.kind === 'forbidden') return '当前账号没有用户管理权限。'
    if (error.kind === 'unavailable') return '用户服务暂不可用，请稍后重试。'
    if (error.kind === 'network') return '无法连接用户服务，请检查本地控制面。'
    if (error.code === 'http_404') return '指定的套餐、邀请人或用户不存在，请核对后重试。'
    return `用户服务请求失败（${error.code}）。`
  }
  return '用户服务返回了无法识别的错误。'
}

function editorForm(user?: XboardUserRow): UserForm {
  if (!user) return emptyForm()
  return {
    email: user.email,
    password: '',
    planId: user.plan_id == null ? '' : String(user.plan_id),
    remarks: user.remarks ?? '',
    banned: Boolean(user.banned),
    discount: user.discount == null ? '' : String(user.discount),
    deviceLimit: user.device_limit == null ? '' : String(user.device_limit),
    speedLimit: user.speed_limit == null ? '' : String(user.speed_limit),
    trafficLimitGib: user.transfer_enable == null ? '' : String(user.transfer_enable / BYTES_PER_GIB),
    expiredAt: dateInput(user.expired_at),
  }
}

function numberField(value: string, label: string, options: { integer?: boolean; min?: number } = {}): number | undefined {
  if (!value.trim()) return undefined
  const parsed = Number(value)
  if (!Number.isFinite(parsed) || (options.integer && !Number.isInteger(parsed)) || (options.min !== undefined && parsed < options.min)) {
    throw new Error(`${label}格式不正确。`)
  }
  return parsed
}

function formPatch(form: UserForm, mode: UserEditorMode): XboardUserPatch {
  const email = form.email.trim()
  if (!email || !email.includes('@')) throw new Error('请输入有效的邮箱地址。')
  if (mode === 'create' && form.password.length < 8) throw new Error('新用户密码至少需要 8 个字符。')
  if (mode === 'edit' && form.password && form.password.length < 8) throw new Error('新密码至少需要 8 个字符。')

  const patch: XboardUserPatch = {
    email,
    ...(form.password ? { password: form.password } : {}),
    ...(form.planId.trim() ? { plan_id: numberField(form.planId, '套餐 ID', { integer: true, min: 1 }) } : {}),
    ...(form.remarks.trim() ? { remarks: form.remarks.trim() } : { remarks: null }),
    banned: form.banned,
  }
  const discount = numberField(form.discount, '折扣', { integer: true, min: 0 })
  const deviceLimit = numberField(form.deviceLimit, '设备数', { integer: true, min: 0 })
  const speedLimit = numberField(form.speedLimit, '速率', { integer: true, min: 0 })
  const trafficLimitGib = numberField(form.trafficLimitGib, '流量上限', { min: 0 })
  if (discount !== undefined) patch.discount = discount
  if (deviceLimit !== undefined) patch.device_limit = deviceLimit
  if (speedLimit !== undefined) patch.speed_limit = speedLimit
  if (trafficLimitGib !== undefined) patch.transfer_enable = Math.round(trafficLimitGib * BYTES_PER_GIB)
  if (form.expiredAt) {
    const timestamp = Date.parse(`${form.expiredAt}T23:59:59Z`)
    if (!Number.isFinite(timestamp)) throw new Error('到期日期格式不正确。')
    patch.expired_at = Math.floor(timestamp / 1000)
  } else {
    patch.expired_at = null
  }
  return patch
}

export function UsersPage({ api }: { api: XboardAdminApi }) {
  const [page, setPage] = useState<XboardUserPage | null>(null)
  const [current, setCurrent] = useState(1)
  const [searchInput, setSearchInput] = useState('')
  const [search, setSearch] = useState('')
  const [phase, setPhase] = useState<'loading' | 'ready' | 'error'>('loading')
  const [error, setError] = useState<unknown>(null)
  const [actionKey, setActionKey] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [editor, setEditor] = useState<{ mode: UserEditorMode; user?: XboardUserRow } | null>(null)
  const [form, setForm] = useState<UserForm>(emptyForm)
  const [editorError, setEditorError] = useState<string | null>(null)
  const [editorBusy, setEditorBusy] = useState(false)
  const [selectedKeys, setSelectedKeys] = useState<string[]>([])
  const [batchEditor, setBatchEditor] = useState(false)
  const [batchForm, setBatchForm] = useState({ remarks: '', discount: '', banned: '' as '' | 'true' | 'false' })
  const [batchError, setBatchError] = useState<string | null>(null)
  const [batchBusy, setBatchBusy] = useState(false)
  const [csvBusy, setCsvBusy] = useState(false)
  const [inviteEditor, setInviteEditor] = useState<XboardUserRow | null>(null)
  const [inviteEmail, setInviteEmail] = useState('')
  const [inviteBusy, setInviteBusy] = useState(false)
  const [inviteError, setInviteError] = useState<string | null>(null)
  const [historyUser, setHistoryUser] = useState<XboardUserRow | null>(null)
  const [resetLogsOpen, setResetLogsOpen] = useState(false)
  const [resetUser, setResetUser] = useState<XboardUserRow | null>(null)
  const [historyPage, setHistoryPage] = useState<XboardUserHistoryPage | null>(null)
  const [historyBusy, setHistoryBusy] = useState(false)
  const [historyError, setHistoryError] = useState<string | null>(null)
  const [historyCurrent, setHistoryCurrent] = useState(1)
  const [generateOpen, setGenerateOpen] = useState(false)
  const [generateForm, setGenerateForm] = useState({ prefix: '', suffix: '', count: '10', planId: '' })
  const [generateBusy, setGenerateBusy] = useState(false)
  const [generateError, setGenerateError] = useState<string | null>(null)
  const [generatedRows, setGeneratedRows] = useState<XboardGeneratedUser[] | null>(null)
  const [mailOpen, setMailOpen] = useState(false)
  const [mailForm, setMailForm] = useState({ subject: '', content: '' })
  const [mailScope, setMailScope] = useState<'selected' | 'filtered' | 'all'>('selected')
  const [mailBusy, setMailBusy] = useState(false)
  const [mailError, setMailError] = useState<string | null>(null)
  const [detailState, setDetailState] = useState<{ email: string; user: XboardUserDetail | null; busy: boolean; error: string | null } | null>(null)
  const [destroyTarget, setDestroyTarget] = useState<XboardUserRow | null>(null)
  const [destroyBusy, setDestroyBusy] = useState(false)
  const [destroyError, setDestroyError] = useState<string | null>(null)

  const load = useCallback(async (signal?: AbortSignal) => {
    setPhase('loading')
    setError(null)
    try {
      const result = await api.fetchUsers({ current, pageSize: PAGE_SIZE, ...(search ? { search } : {}) }, signal)
      setPage(result)
      setSelectedKeys([])
      setPhase('ready')
    } catch (cause) {
      if (!signal?.aborted) {
        setError(cause)
        setPhase('error')
      }
    }
  }, [api, current, search])

  useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [load])

  const submitSearch = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    setNotice(null)
    setCurrent(1)
    setSearch(searchInput.trim())
  }

  const openCreate = () => {
    setEditor({ mode: 'create' })
    setForm(emptyForm())
    setEditorError(null)
    setNotice(null)
  }

  const openEdit = (user: XboardUserRow) => {
    setEditor({ mode: 'edit', user })
    setForm(editorForm(user))
    setEditorError(null)
    setNotice(null)
  }

  const closeEditor = () => {
    if (editorBusy) return
    setEditor(null)
    setForm(emptyForm())
    setEditorError(null)
  }

  const updateForm = <K extends keyof UserForm>(key: K, value: UserForm[K]) => {
    setForm((currentForm) => ({ ...currentForm, [key]: value }))
    setEditorError(null)
  }

  const submitEditor = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (!editor) return
    setEditorBusy(true)
    setEditorError(null)
    setNotice(null)
    try {
      const patch = formPatch(form, editor.mode)
      if (editor.mode === 'create') {
        await api.saveUser(patch)
        setNotice(`${form.email.trim()} 已创建。`)
      } else {
        const id = editor.user ? userKey(editor.user) : null
        if (id == null) throw new Error('用户 ID 不可用。')
        await api.updateUser(id, patch)
        setNotice(`${form.email.trim()} 的资料已更新。`)
      }
      setEditor(null)
      setForm(emptyForm())
      await load()
    } catch (cause) {
      setEditorError(cause instanceof Error && !(cause instanceof XboardApiError) ? cause.message : errorText(cause))
    } finally {
      setEditorBusy(false)
    }
  }

  const runAction = async (user: XboardUserRow, action: 'ban' | 'traffic' | 'secret') => {
    const id = userKey(user)
    if (id == null) return
    const label = action === 'ban' ? (user.banned ? '解除封禁' : '封禁') : action === 'traffic' ? '重置流量' : '重置订阅密钥'
    if (!window.confirm(`确认对 ${user.email} 执行“${label}”吗？`)) return
    const key = `${String(id)}:${action}`
    setActionKey(key)
    setNotice(null)
    try {
      if (action === 'ban') await api.banUser(id, !user.banned)
      else if (action === 'traffic') await api.resetTraffic(id)
      else await api.resetSecret(id)
      setNotice(action === 'secret' ? `${user.email} 的密钥已重置，旧会话和订阅凭证已撤销。` : `${user.email}：${label}已完成。`)
      await load()
    } catch (cause) {
      setError(cause)
      setPhase('error')
    } finally {
      setActionKey(null)
    }
  }

  const visibleKeys = page?.data.map((user) => userKey(user)).filter((id): id is number | string => id != null).map(String) ?? []
  const selectedUsers = page?.data.filter((user) => { const id = userKey(user); return id != null && selectedKeys.includes(String(id)) }) ?? []
  const allVisibleSelected = visibleKeys.length > 0 && visibleKeys.every((key) => selectedKeys.includes(key))

  const toggleSelected = (user: XboardUserRow) => {
    const id = userKey(user)
    if (id == null) return
    const key = String(id)
    setSelectedKeys((currentKeys) => currentKeys.includes(key) ? currentKeys.filter((currentKey) => currentKey !== key) : [...currentKeys, key])
  }

  const toggleAllVisible = () => {
    setSelectedKeys((currentKeys) => allVisibleSelected ? currentKeys.filter((key) => !visibleKeys.includes(key)) : [...new Set([...currentKeys, ...visibleKeys])])
  }

  const exportSelectedCsv = async () => {
    if (selectedUsers.length === 0 || csvBusy) return
    setCsvBusy(true)
    setNotice(null)
    try {
      const result = await api.dumpUsersCsv(selectedUsers.map((user) => userKey(user)).filter((id): id is number | string => id != null))
      const blob = typeof result === 'string' ? new Blob([result], { type: 'text/csv;charset=utf-8' }) : result
      const url = URL.createObjectURL(blob)
      const anchor = document.createElement('a')
      anchor.href = url
      anchor.download = 'users.csv'
      anchor.click()
      URL.revokeObjectURL(url)
      setNotice(`已导出 ${selectedUsers.length} 个用户。`)
    } catch (cause) {
      setError(cause)
      setPhase('error')
    } finally {
      setCsvBusy(false)
    }
  }

  const openInviteEditor = (user: XboardUserRow) => {
    setInviteEditor(user)
    setInviteEmail(user.invite_user?.email ?? '')
    setInviteError(null)
    setNotice(null)
  }

  const closeInviteEditor = () => {
    if (inviteBusy) return
    setInviteEditor(null)
    setInviteEmail('')
    setInviteError(null)
  }

  const submitInvite = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (!inviteEditor) return
    const id = userKey(inviteEditor)
    const email = inviteEmail.trim()
    if (id == null) {
      setInviteError('用户 ID 不可用。')
      return
    }
    if (email && (!email.includes('@') || email.length > 254)) {
      setInviteError('请输入有效的邀请人邮箱地址。')
      return
    }
    if (email && email.toLowerCase() === inviteEditor.email.toLowerCase()) {
      setInviteError('不能将用户自己设置为邀请人。')
      return
    }
    setInviteBusy(true)
    setInviteError(null)
    setNotice(null)
    try {
      await api.setInviteUser(id, email ? { invite_user_email: email } : { clear: true })
      setInviteEditor(null)
      setInviteEmail('')
      setNotice(email ? `${inviteEditor.email} 的邀请关系已更新。` : `${inviteEditor.email} 的邀请关系已清除。`)
      await load()
    } catch (cause) {
      setInviteError(errorText(cause))
    } finally {
      setInviteBusy(false)
    }
  }

  const loadHistory = async (user: XboardUserRow, current = 1) => {
    const id = userKey(user)
    if (id == null) return
    setHistoryUser(user)
    setHistoryCurrent(current)
    setHistoryBusy(true)
    setHistoryError(null)
    try {
      const result = await api.fetchUserHistory(id, { current, pageSize: 20 })
      setHistoryPage(result)
    } catch (cause) {
      setHistoryPage(null)
      setHistoryError(errorText(cause))
    } finally {
      setHistoryBusy(false)
    }
  }

  const closeHistory = () => {
    if (historyBusy) return
    setHistoryUser(null)
    setHistoryPage(null)
    setHistoryError(null)
    setHistoryCurrent(1)
  }

  const historyTotalPages = historyPage ? Math.max(1, Math.ceil(historyPage.total / historyPage.pageSize)) : 1

  const openGenerate = () => {
    setGenerateForm({ prefix: '', suffix: '', count: '10', planId: '' })
    setGenerateError(null)
    setGeneratedRows(null)
    setGenerateOpen(true)
    setNotice(null)
  }

  const closeGenerate = () => {
    if (generateBusy) return
    setGenerateOpen(false)
  }

  const submitGenerate = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    setGenerateBusy(true)
    setGenerateError(null)
    setGeneratedRows(null)
    try {
      const suffix = generateForm.suffix.trim()
      if (!suffix) throw new Error('请输入邮箱后缀。')
      const prefix = generateForm.prefix.trim()
      const count = generateForm.count.trim() ? Number(generateForm.count) : undefined
      if (count !== undefined && (!Number.isSafeInteger(count) || count < 1 || count > 500)) throw new Error('生成数量必须是 1 至 500 的整数。')
      if (!prefix && count === undefined) throw new Error('请填写邮箱前缀或生成数量。')
      const rows = await api.generateUsers({
        email_suffix: suffix,
        ...(prefix ? { email_prefix: prefix } : {}),
        ...(count === undefined ? {} : { generate_count: count }),
        ...(generateForm.planId.trim() ? { plan_id: numberField(generateForm.planId, '套餐 ID', { integer: true, min: 1 }) } : {}),
      })
      setGeneratedRows(rows)
      setNotice(rows.length ? `已生成 ${rows.length} 个用户，密码只在本次弹窗显示。` : '已创建 1 个用户。')
      await load()
    } catch (cause) {
      setGenerateError(cause instanceof Error && !(cause instanceof XboardApiError) ? cause.message : errorText(cause))
    } finally {
      setGenerateBusy(false)
    }
  }

  const openMail = () => {
    setMailForm({ subject: '', content: '' })
    setMailScope(selectedUsers.length > 0 ? 'selected' : search ? 'filtered' : 'all')
    setMailError(null)
    setMailOpen(true)
    setNotice(null)
  }

  const closeMail = () => {
    if (mailBusy) return
    setMailOpen(false)
  }

  const submitMail = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    setMailBusy(true)
    setMailError(null)
    try {
      const subject = mailForm.subject.trim()
      const content = mailForm.content.trim()
      if (!subject || !content) throw new Error('请填写邮件主题和正文。')
      const ids = selectedUsers.map((user) => userKey(user)).filter((id): id is number | string => id != null)
      if (mailScope === 'selected' && ids.length === 0) throw new Error('请先在列表勾选要接收邮件的用户。')
      if (mailScope === 'filtered' && !search) throw new Error('当前没有搜索条件，无法按筛选范围发送。')
      await api.sendMailToUsers({
        scope: mailScope,
        subject,
        content,
        ...(mailScope === 'selected' ? { user_ids: ids } : {}),
        ...(mailScope === 'filtered' ? { filter: [{ id: 'email', value: search }], sort: 'id', sort_type: 'DESC' } : {}),
      })
      setMailOpen(false)
      setNotice('邮件已进入待发送队列；实际投递取决于邮件服务，HTTP 成功不代表已送达。')
    } catch (cause) {
      setMailError(cause instanceof Error && !(cause instanceof XboardApiError) ? cause.message : errorText(cause))
    } finally {
      setMailBusy(false)
    }
  }

  const openDetail = async (user: XboardUserRow) => {
    const id = userKey(user)
    if (id == null) return
    setDetailState({ email: user.email, user: null, busy: true, error: null })
    try {
      const detail = await api.getUserInfoById(id)
      setDetailState({ email: user.email, user: detail, busy: false, error: null })
    } catch (cause) {
      setDetailState({ email: user.email, user: null, busy: false, error: errorText(cause) })
    }
  }

  const closeDetail = () => setDetailState(null)

  const submitDestroy = async () => {
    if (!destroyTarget) return
    const id = userKey(destroyTarget)
    if (id == null) return
    setDestroyBusy(true)
    setDestroyError(null)
    try {
      await api.destroyUser(id)
      setDestroyTarget(null)
      setNotice(`已删除用户 ${destroyTarget.email}。`)
      await load()
    } catch (cause) {
      setDestroyError(cause instanceof XboardApiError && (cause.code === 'user_has_financial_or_related_records' || cause.status === 422)
        ? '该用户存在订单、支付、流量或工单记录，已拒绝删除；请先处理相关记录。'
        : errorText(cause))
    } finally {
      setDestroyBusy(false)
    }
  }

  const openBatchEditor = () => {
    setBatchForm({ remarks: '', discount: '', banned: '' })
    setBatchError(null)
    setBatchEditor(true)
    setNotice(null)
  }

  const submitBatch = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (selectedUsers.length === 0) return
    setBatchBusy(true)
    setBatchError(null)
    setNotice(null)
    try {
      const patch: XboardUserPatch = {}
      if (batchForm.remarks.trim()) patch.remarks = batchForm.remarks.trim()
      if (batchForm.discount.trim()) patch.discount = numberField(batchForm.discount, '折扣', { integer: true, min: 0 })
      if (batchForm.banned) patch.banned = batchForm.banned === 'true'
      if (Object.keys(patch).length === 0) throw new Error('至少填写一个需要批量修改的字段。')
      await api.batchUpdateUsers(selectedUsers.map((user) => userKey(user)).filter((id): id is number | string => id != null), patch)
      setBatchEditor(false)
      setNotice(`已批量更新 ${selectedUsers.length} 个用户。`)
      await load()
    } catch (cause) {
      setBatchError(cause instanceof Error && !(cause instanceof XboardApiError) ? cause.message : errorText(cause))
    } finally {
      setBatchBusy(false)
    }
  }

  const deleteSelected = async () => {
    if (selectedUsers.length === 0) return
    if (!window.confirm(`确认删除已选择的 ${selectedUsers.length} 个用户吗？此操作不可撤销，存在财务或关联记录的用户会被拒绝删除。`)) return
    setBatchBusy(true)
    setNotice(null)
    setError(null)
    try {
      await api.batchDeleteUsers(selectedUsers.map((user) => userKey(user)).filter((id): id is number | string => id != null))
      setNotice(`已删除 ${selectedUsers.length} 个用户。`)
      await load()
    } catch (cause) {
      setError(cause)
      setPhase('error')
    } finally {
      setBatchBusy(false)
    }
  }

  const rowActions = (user: XboardUserRow) => {
    const id = userKey(user)
    const busy = id != null && actionKey?.startsWith(`${String(id)}:`)
    return <div className="xb-user-actions"><button type="button" onClick={() => openEdit(user)} disabled={Boolean(busy)}>编辑</button><button type="button" onClick={() => openInviteEditor(user)} disabled={Boolean(busy)}>邀请关系</button><button type="button" onClick={() => void loadHistory(user)} disabled={Boolean(busy)}>历史</button><button type="button" disabled={Boolean(busy)} onClick={() => void runAction(user, 'ban')}>{busy && actionKey?.endsWith(':ban') ? '处理中…' : user.banned ? '解封' : '封禁'}</button><button type="button" disabled={Boolean(busy)} onClick={() => typeof user.id === 'number' ? setResetUser(user) : void runAction(user, 'traffic')}>重置流量</button><button type="button" disabled={Boolean(busy)} onClick={() => void runAction(user, 'secret')}>重置密钥</button><button type="button" onClick={() => void openDetail(user)} disabled={Boolean(busy)}>详情</button><button type="button" className="xb-user-danger" onClick={() => { setDestroyTarget(user); setDestroyError(null) }} disabled={Boolean(busy)}>删除</button></div>
  }

  const totalPages = page ? Math.max(1, Math.ceil(page.total / page.pageSize)) : 1
  return <div className="xb-users-page">
    <div className="xb-page-title-row"><div><h2>用户管理</h2><p>管理用户状态、流量和订阅凭证；敏感凭证不会在页面展示。</p></div><div className="xb-users-head-actions"><button className="xb-user-secondary" type="button" onClick={() => setResetLogsOpen(true)}>重置日志</button><button className="xb-user-secondary" type="button" onClick={openGenerate}>批量生成</button><button className="xb-user-secondary" type="button" onClick={openMail}>群发邮件</button><button className="xb-user-secondary" type="button" onClick={openCreate}>新增用户</button><button className="xb-primary-button" type="button" onClick={() => void load()} disabled={phase === 'loading'}>{phase === 'loading' ? '加载中…' : '刷新用户'}</button></div></div>
    <section className="xb-users-toolbar">
      <form onSubmit={submitSearch} className="xb-users-search"><label htmlFor="user-search">搜索邮箱</label><input id="user-search" value={searchInput} onChange={(event) => setSearchInput(event.target.value)} placeholder="按邮箱搜索" /><button type="submit" className="xb-user-secondary">搜索</button></form>
      <span className="xb-users-total">共 {fmtNum(page?.total ?? 0)} 个用户</span>
    </section>
    {selectedUsers.length > 0 ? <div className="xb-users-batch-bar" role="region" aria-label="批量用户操作"><strong>已选择 {selectedUsers.length} 个用户</strong><span>仅对当前页已勾选用户生效</span><div><button type="button" className="xb-user-secondary" onClick={openBatchEditor} disabled={batchBusy || csvBusy}>批量编辑</button><button type="button" className="xb-user-secondary" onClick={() => void exportSelectedCsv()} disabled={batchBusy || csvBusy}>{csvBusy ? '导出中…' : '导出 CSV'}</button><button type="button" className="xb-danger-button" onClick={() => void deleteSelected()} disabled={batchBusy}>{batchBusy ? '处理中…' : '批量删除'}</button><button type="button" className="xb-user-secondary" onClick={() => setSelectedKeys([])} disabled={batchBusy}>清空选择</button></div></div> : null}
    {notice ? <div className="xb-action-notice" role="status">{notice}</div> : null}
    {phase === 'error' ? <div className="xb-users-error" role="alert"><strong>无法加载用户</strong><span>{errorText(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
    {phase === 'loading' ? <div className="xb-users-state" role="status">正在加载用户列表…</div> : null}
    {phase === 'ready' && page?.data.length === 0 ? <div className="xb-users-state"><strong>暂无用户</strong><span>{search ? '没有匹配当前搜索条件的用户。' : '当前租户还没有用户数据。'}</span></div> : null}
    {phase === 'ready' && page && page.data.length > 0 ? <section className="xb-users-table-card"><div className="xb-users-table-scroll xb-orders-desktop"><table className="xb-users-table"><thead><tr><th className="xb-select-column"><input type="checkbox" aria-label="选择当前页全部用户" checked={allVisibleSelected} onChange={toggleAllVisible} /></th><th>用户</th><th>状态</th><th>套餐</th><th>余额</th><th>流量使用 / 上限</th><th>到期时间</th><th>创建时间</th><th>操作</th></tr></thead><tbody>{page.data.map((user) => { const id = userKey(user); return <tr key={String(id ?? user.email)}><td className="xb-select-column"><input type="checkbox" aria-label={`选择 ${user.email}`} checked={id != null && selectedKeys.includes(String(id))} onChange={() => toggleSelected(user)} disabled={batchBusy} /></td><td><strong>{user.email}</strong><small>{user.id == null ? user.native_id ?? '—' : `用户 #${user.id}`}</small></td><td><span className={`xb-user-status${user.banned ? ' is-banned' : ''}`}><i />{user.banned ? '已封禁' : '正常'}</span></td><td>{user.plan?.name ?? '无订阅'}</td><td>{formatMoney(user.balance)}</td><td>{user.total_used == null || user.transfer_enable == null ? '—' : `${fmtBytes(user.total_used)} / ${fmtBytes(user.transfer_enable)}`}</td><td>{formatTime(user.expired_at)}</td><td>{formatTime(user.created_at)}</td><td>{rowActions(user)}</td></tr> })}</tbody></table></div><ul className="xb-orders-mobile xb-users-cards"><li className="xb-users-cards-select"><label><input type="checkbox" checked={allVisibleSelected} onChange={toggleAllVisible} />选择当前页全部用户</label></li>{page.data.map((user) => { const id = userKey(user); return <li key={String(id ?? user.email)}><div className="xb-order-card-head"><label className="xb-users-card-pick"><input type="checkbox" aria-label={`选择 ${user.email}`} checked={id != null && selectedKeys.includes(String(id))} onChange={() => toggleSelected(user)} disabled={batchBusy} /><span className={`xb-user-status${user.banned ? ' is-banned' : ''}`}><i />{user.banned ? '已封禁' : '正常'}</span></label><small>{user.id == null ? user.native_id ?? '—' : `用户 #${user.id}`}</small></div><div className="xb-order-card-body"><strong className="xb-users-card-email">{user.email}</strong><span>{user.plan?.name ?? '无订阅'} · 余额 {formatMoney(user.balance)}</span><span>流量 {user.total_used == null || user.transfer_enable == null ? '—' : `${fmtBytes(user.total_used)} / ${fmtBytes(user.transfer_enable)}`}</span><span>到期 {formatTime(user.expired_at)} · 创建 {formatTime(user.created_at)}</span></div>{rowActions(user)}</li> })}</ul><div className="xb-users-pager"><span>第 {page.current} / {totalPages} 页</span><button type="button" disabled={current <= 1} onClick={() => setCurrent((value) => Math.max(1, value - 1))}>上一页</button><button type="button" disabled={current >= totalPages} onClick={() => setCurrent((value) => Math.min(totalPages, value + 1))}>下一页</button></div></section> : null}
    {batchEditor ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(event) => { if (event.target === event.currentTarget && !batchBusy) setBatchEditor(false) }}><section className="xb-user-modal xb-batch-modal" role="dialog" aria-modal="true" aria-labelledby="batch-editor-title"><div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">Selected users</span><h3 id="batch-editor-title">批量编辑用户</h3><p>仅修改当前页已勾选的 {selectedUsers.length} 个用户。</p></div><button type="button" className="xb-modal-close" onClick={() => setBatchEditor(false)} disabled={batchBusy} aria-label="关闭">×</button></div><form className="xb-user-form" onSubmit={submitBatch}><div className="xb-user-form-body"><div className="xb-form-grid"><label><span>备注</span><input value={batchForm.remarks} onChange={(event) => setBatchForm((currentForm) => ({ ...currentForm, remarks: event.target.value }))} placeholder="填写后覆盖所选用户备注" /></label><label><span>折扣（%）</span><input inputMode="numeric" value={batchForm.discount} onChange={(event) => setBatchForm((currentForm) => ({ ...currentForm, discount: event.target.value }))} placeholder="填写后覆盖所选用户折扣" /></label><label><span>封禁状态</span><select value={batchForm.banned} onChange={(event) => setBatchForm((currentForm) => ({ ...currentForm, banned: event.target.value as '' | 'true' | 'false' }))}><option value="">不修改</option><option value="true">全部封禁</option><option value="false">全部解封</option></select></label></div>{batchError ? <div className="xb-editor-error" role="alert">{batchError}</div> : null}</div><div className="xb-user-form-foot"><span>套餐、余额、权限和邀请关系不在批量编辑范围内。</span><div><button type="button" className="xb-user-secondary" onClick={() => setBatchEditor(false)} disabled={batchBusy}>取消</button><button type="submit" className="xb-primary-button" disabled={batchBusy}>{batchBusy ? '保存中…' : '保存批量修改'}</button></div></div></form></section></div> : null}
    {inviteEditor ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(event) => { if (event.target === event.currentTarget) closeInviteEditor() }}><section className="xb-user-modal xb-invite-modal" role="dialog" aria-modal="true" aria-labelledby="invite-editor-title"><div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">Invite relationship</span><h3 id="invite-editor-title">邀请关系</h3><p>为 {inviteEditor.email} 设置邀请人；留空并保存即可清除。</p></div><button type="button" className="xb-modal-close" onClick={closeInviteEditor} disabled={inviteBusy} aria-label="关闭">×</button></div><form className="xb-user-form" onSubmit={submitInvite}><div className="xb-user-form-body"><div className="xb-form-grid"><label className="xb-form-wide"><span>邀请人邮箱</span><input type="email" value={inviteEmail} onChange={(event) => { setInviteEmail(event.target.value); setInviteError(null) }} placeholder="例如 inviter@example.test" autoComplete="off" /></label></div>{inviteEditor.invite_user?.email || inviteEditor.invite_user?.id != null ? <div className="xb-invite-current">当前邀请人：{inviteEditor.invite_user.email ?? inviteEditor.invite_user.id}</div> : <div className="xb-invite-current">当前未设置邀请人。</div>}{inviteError ? <div className="xb-editor-error" role="alert">{inviteError}</div> : null}</div><div className="xb-user-form-foot"><span>邀请关系由后端按租户和权限校验。</span><div><button type="button" className="xb-user-secondary" onClick={closeInviteEditor} disabled={inviteBusy}>取消</button><button type="submit" className="xb-primary-button" disabled={inviteBusy}>{inviteBusy ? '保存中…' : '保存邀请关系'}</button></div></div></form></section></div> : null}
    {generateOpen ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(event) => { if (event.target === event.currentTarget) closeGenerate() }}><section className="xb-user-modal xb-batch-modal" role="dialog" aria-modal="true" aria-labelledby="generate-title"><div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">Bulk accounts</span><h3 id="generate-title">批量生成用户</h3><p>按统一邮箱后缀批量创建账号；密码默认等于邮箱，只在生成结果中显示一次。</p></div><button type="button" className="xb-modal-close" onClick={closeGenerate} disabled={generateBusy} aria-label="关闭">×</button></div><form className="xb-user-form" onSubmit={submitGenerate}><div className="xb-user-form-body"><div className="xb-form-grid"><label><span>邮箱前缀</span><input value={generateForm.prefix} onChange={(event) => setGenerateForm((currentForm) => ({ ...currentForm, prefix: event.target.value }))} placeholder="例如 promo" autoComplete="off" /></label><label><span>邮箱后缀 <b>*</b></span><input value={generateForm.suffix} onChange={(event) => setGenerateForm((currentForm) => ({ ...currentForm, suffix: event.target.value }))} placeholder="例如 example.com" autoComplete="off" required /></label><label><span>生成数量</span><input inputMode="numeric" value={generateForm.count} onChange={(event) => setGenerateForm((currentForm) => ({ ...currentForm, count: event.target.value }))} placeholder="1 至 500，留空表示单个" /></label><label><span>套餐 ID</span><input inputMode="numeric" value={generateForm.planId} onChange={(event) => setGenerateForm((currentForm) => ({ ...currentForm, planId: event.target.value }))} placeholder="留空表示不指定" /></label></div>{generatedRows && generatedRows.length > 0 ? <div><p className="xb-generated-note">以下密码只显示这一次，关闭弹窗后无法再次获取，请立即复制保存。</p><div className="xb-users-table-scroll"><table className="xb-generated-table"><thead><tr><th>账号</th><th>密码</th><th>过期时间</th><th>订阅地址</th></tr></thead><tbody>{generatedRows.map((row) => <tr key={row.email}><td><code>{row.email}</code></td><td><code>{row.password}</code></td><td>{row.expired_at}</td><td><code>{row.subscribe_url}</code></td></tr>)}</tbody></table></div></div> : null}{generateError ? <div className="xb-editor-error" role="alert">{generateError}</div> : null}</div><div className="xb-user-form-foot"><span>前缀与数量都留空时不会生成任何账号；单前缀生成只返回成功状态。</span><div><button type="button" className="xb-user-secondary" onClick={closeGenerate} disabled={generateBusy}>关闭</button><button type="submit" className="xb-primary-button" disabled={generateBusy}>{generateBusy ? '生成中…' : '开始生成'}</button></div></div></form></section></div> : null}
    {mailOpen ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(event) => { if (event.target === event.currentTarget) closeMail() }}><section className="xb-user-modal xb-batch-modal" role="dialog" aria-modal="true" aria-labelledby="mail-title"><div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">Bulk mail</span><h3 id="mail-title">群发邮件</h3><p>邮件只会写入待发送队列，实际投递取决于邮件服务配置。</p></div><button type="button" className="xb-modal-close" onClick={closeMail} disabled={mailBusy} aria-label="关闭">×</button></div><form className="xb-user-form" onSubmit={submitMail}><div className="xb-user-form-body"><div className="xb-form-grid"><label><span>发送范围</span><select value={mailScope} onChange={(event) => setMailScope(event.target.value as 'selected' | 'filtered' | 'all')}><option value="selected" disabled={selectedUsers.length === 0}>已勾选 {selectedUsers.length} 个用户</option><option value="filtered" disabled={!search}>当前搜索结果（{search || '未设置'}）</option><option value="all">全部用户</option></select></label><label><span>邮件主题 <b>*</b></span><input value={mailForm.subject} onChange={(event) => setMailForm((currentForm) => ({ ...currentForm, subject: event.target.value }))} maxLength={160} required /></label></div><label className="xb-form-wide"><span>正文 <b>*</b></span><textarea value={mailForm.content} onChange={(event) => setMailForm((currentForm) => ({ ...currentForm, content: event.target.value }))} rows={6} required /></label>{mailScope === 'all' ? <div className="xb-plain-warning" role="note">将向当前租户全部用户入队，请确认无误。</div> : null}{mailError ? <div className="xb-editor-error" role="alert">{mailError}</div> : null}</div><div className="xb-user-form-foot"><span>接口成功只代表已入队，不代表已送达。</span><div><button type="button" className="xb-user-secondary" onClick={closeMail} disabled={mailBusy}>取消</button><button type="submit" className="xb-primary-button" disabled={mailBusy}>{mailBusy ? '提交中…' : '加入发送队列'}</button></div></div></form></section></div> : null}
    {detailState ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(event) => { if (event.target === event.currentTarget) closeDetail() }}><section className="xb-user-modal xb-history-modal" role="dialog" aria-modal="true" aria-labelledby="user-detail-title"><div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">User detail</span><h3 id="user-detail-title">用户详情</h3><p>{detailState.email} 的账户投影；不含密码散列。</p></div><button type="button" className="xb-modal-close" onClick={closeDetail} aria-label="关闭">×</button></div><div className="xb-user-form-body">{detailState.busy ? <div className="xb-users-state" role="status">正在加载用户详情…</div> : detailState.error ? <div className="xb-users-error" role="alert"><strong>无法加载详情</strong><span>{detailState.error}</span></div> : detailState.user ? <div className="xb-detail-grid"><div><span>用户编号</span><strong>#{detailState.user.id ?? '—'}</strong></div><div><span>邮箱</span><strong>{detailState.user.email}</strong></div><div><span>状态</span><strong>{detailState.user.banned ? '已封禁' : '正常'}</strong></div><div><span>套餐</span><strong>{detailState.user.plan?.name ?? '无订阅'}</strong></div><div><span>余额</span><strong>{formatMoney(detailState.user.balance)}</strong></div><div><span>推广佣金</span><strong>{formatMoney(detailState.user.commission_balance)}</strong></div><div><span>流量上限</span><strong>{detailState.user.transfer_enable == null ? '—' : fmtBytes(detailState.user.transfer_enable)}</strong></div><div><span>已用流量</span><strong>{detailState.user.total_used == null ? '—' : fmtBytes(detailState.user.total_used)}</strong></div><div><span>到期时间</span><strong>{formatTime(detailState.user.expired_at)}</strong></div><div><span>创建时间</span><strong>{formatTime(detailState.user.created_at)}</strong></div><div><span>邀请人</span><strong>{detailState.user.invite_user ? `${detailState.user.invite_user.email ?? detailState.user.invite_user.id}` : '未设置'}</strong></div><div><span>设备数 / 速率</span><strong>{detailState.user.device_limit ?? '—'} / {detailState.user.speed_limit ?? '—'}</strong></div></div> : null}</div><div className="xb-user-form-foot"><span>详情只读，修改请使用编辑。</span><div><button type="button" className="xb-primary-button" onClick={closeDetail}>关闭</button></div></div></section></div> : null}
    {destroyTarget ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(event) => { if (event.target === event.currentTarget && !destroyBusy) setDestroyTarget(null) }}><section className="xb-user-modal xb-batch-modal" role="dialog" aria-modal="true" aria-labelledby="destroy-title"><div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">Destructive</span><h3 id="destroy-title">删除用户</h3><p>将删除 {destroyTarget.email} 及其账号级数据；存在订单、支付、流量或工单记录时会被拒绝。</p></div><button type="button" className="xb-modal-close" onClick={() => { if (!destroyBusy) setDestroyTarget(null) }} disabled={destroyBusy} aria-label="关闭">×</button></div><div className="xb-user-form-body"><div className="xb-plain-warning" role="note">此操作不可撤销。财务与业务记录不会被级联删除。</div>{destroyError ? <div className="xb-editor-error" role="alert">{destroyError}</div> : null}</div><div className="xb-user-form-foot"><span>如需保留账号，请改用封禁。</span><div><button type="button" className="xb-user-secondary" onClick={() => setDestroyTarget(null)} disabled={destroyBusy}>取消</button><button type="button" className="xb-danger-button" onClick={() => void submitDestroy()} disabled={destroyBusy}>{destroyBusy ? '删除中…' : '确认删除'}</button></div></div></section></div> : null}
    {resetLogsOpen ? <TrafficResetLogsModal api={api} onClose={() => setResetLogsOpen(false)} /> : null}
    {resetUser && typeof resetUser.id === 'number' ? <UserTrafficResetModal api={api} userId={resetUser.id} email={resetUser.email} onClose={() => setResetUser(null)} onDone={(text) => { setNotice(text); void load() }} /> : null}
    {historyUser ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(event) => { if (event.target === event.currentTarget) closeHistory() }}><section className="xb-user-modal xb-history-modal" role="dialog" aria-modal="true" aria-labelledby="user-history-title"><div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">Audit history</span><h3 id="user-history-title">用户历史</h3><p>{historyUser.email} 的管理操作记录。</p></div><button type="button" className="xb-modal-close" onClick={closeHistory} disabled={historyBusy} aria-label="关闭">×</button></div><div className="xb-user-form-body xb-history-body">{historyBusy ? <div className="xb-users-state" role="status">正在加载历史记录…</div> : historyError ? <div className="xb-users-error" role="alert"><strong>无法加载历史</strong><span>{historyError}</span><button type="button" className="xb-user-secondary" onClick={() => void loadHistory(historyUser, historyCurrent)}>重试</button></div> : historyPage && historyPage.data.length > 0 ? <div className="xb-history-list">{historyPage.data.map((entry) => <article className="xb-history-item" key={String(entry.id ?? `${entry.action}-${entry.created_at}`)}><div><strong>{entry.action ?? '未知操作'}</strong><span>{entry.outcome ?? '—'} · 管理员 #{entry.actor_admin_id ?? '—'}</span></div><time>{formatTime(entry.created_at)}</time></article>)}</div> : <div className="xb-users-state"><strong>暂无历史记录</strong><span>当前用户还没有可展示的管理操作。</span></div>}</div><div className="xb-user-form-foot"><span>{historyPage ? `第 ${historyPage.current} / ${historyTotalPages} 页，共 ${historyPage.total} 条` : '仅按需加载当前用户历史。'}</span><div><button type="button" className="xb-user-secondary" onClick={() => void loadHistory(historyUser, Math.max(1, historyCurrent - 1))} disabled={historyBusy || historyCurrent <= 1}>上一页</button><button type="button" className="xb-user-secondary" onClick={() => void loadHistory(historyUser, Math.min(historyTotalPages, historyCurrent + 1))} disabled={historyBusy || historyCurrent >= historyTotalPages}>下一页</button><button type="button" className="xb-primary-button" onClick={closeHistory} disabled={historyBusy}>关闭</button></div></div></section></div> : null}
    {editor ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(event) => { if (event.target === event.currentTarget) closeEditor() }}><section className="xb-user-modal" role="dialog" aria-modal="true" aria-labelledby="user-editor-title"><div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">User workspace</span><h3 id="user-editor-title">{editor.mode === 'create' ? '新增用户' : '编辑用户'}</h3><p>{editor.mode === 'create' ? '创建后将生成新的订阅凭证。' : '只修改需要变更的字段，密码不会回填。'}</p></div><button type="button" className="xb-modal-close" onClick={closeEditor} disabled={editorBusy} aria-label="关闭">×</button></div><form className="xb-user-form" onSubmit={submitEditor}><div className="xb-user-form-body"><div className="xb-form-grid"><label><span>邮箱地址 <b>*</b></span><input type="email" value={form.email} onChange={(event) => updateForm('email', event.target.value)} autoComplete="off" required /></label><label><span>{editor.mode === 'create' ? '初始密码' : '重置密码'}</span><input type="password" value={form.password} onChange={(event) => updateForm('password', event.target.value)} autoComplete="new-password" placeholder={editor.mode === 'create' ? '至少 8 个字符' : '留空表示不修改'} required={editor.mode === 'create'} /></label><label><span>套餐 ID</span><input inputMode="numeric" value={form.planId} onChange={(event) => updateForm('planId', event.target.value)} placeholder="留空表示不指定" /></label><label><span>到期日期</span><input type="date" value={form.expiredAt} onChange={(event) => updateForm('expiredAt', event.target.value)} /></label><label><span>折扣（%）</span><input inputMode="numeric" value={form.discount} onChange={(event) => updateForm('discount', event.target.value)} placeholder="例如 95" /></label><label><span>设备数上限</span><input inputMode="numeric" value={form.deviceLimit} onChange={(event) => updateForm('deviceLimit', event.target.value)} placeholder="留空表示默认" /></label><label><span>速率（Mbps）</span><input inputMode="numeric" value={form.speedLimit} onChange={(event) => updateForm('speedLimit', event.target.value)} placeholder="0 表示不限速" /></label><label><span>流量上限（GiB）</span><input inputMode="decimal" value={form.trafficLimitGib} onChange={(event) => updateForm('trafficLimitGib', event.target.value)} placeholder="例如 100" /></label></div><label className="xb-form-wide"><span>备注</span><textarea value={form.remarks} onChange={(event) => updateForm('remarks', event.target.value)} rows={3} maxLength={500} placeholder="仅管理员可见的备注" /></label><label className="xb-checkbox"><input type="checkbox" checked={form.banned} onChange={(event) => updateForm('banned', event.target.checked)} /><span>创建后立即封禁</span></label>{editorError ? <div className="xb-editor-error" role="alert">{editorError}</div> : null}</div><div className="xb-user-form-foot"><span>金额、管理员权限和邀请关系暂不在此表单修改。</span><div><button type="button" className="xb-user-secondary" onClick={closeEditor} disabled={editorBusy}>取消</button><button type="submit" className="xb-primary-button" disabled={editorBusy}>{editorBusy ? '保存中…' : editor.mode === 'create' ? '创建用户' : '保存修改'}</button></div></div></form></section></div> : null}
  </div>
}
