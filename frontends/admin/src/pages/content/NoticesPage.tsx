import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react'
import { createXboardContentApi, type XboardAdminApi, type XboardNotice } from '@sevenboard/admin-api'
import { apiErrorText, moved, unixTime } from '../shared'

type Draft = { id?: number; title: string; content: string; img_url: string; tags: string; show: boolean }
const blank: Draft = { title: '', content: '', img_url: '', tags: '', show: true }
const err = (e: unknown) => apiErrorText(e, '公告', 'content.manage')

export function NoticesPage({ api }: { api: XboardAdminApi }) {
  const content = useMemo(() => createXboardContentApi(api), [api])
  const [rows, setRows] = useState<XboardNotice[] | null>(null)
  const [phase, setPhase] = useState<'loading' | 'ready' | 'error'>('loading')
  const [error, setError] = useState<unknown>(null)
  const [notice, setNotice] = useState<{ tone: 'ok' | 'error'; text: string } | null>(null)
  const [busy, setBusy] = useState<number | 'sort' | 'save' | null>(null)
  const [draft, setDraft] = useState<Draft | null>(null)
  const [formError, setFormError] = useState<string | null>(null)
  const [order, setOrder] = useState<XboardNotice[] | null>(null)

  const load = useCallback(async () => {
    setPhase('loading'); setError(null)
    try { setRows(await content.fetchNotices()); setPhase('ready') } catch (cause) { setError(cause); setPhase('error') }
  }, [content])
  useEffect(() => { void load() }, [load])

  const act = async (row: XboardNotice, kind: 'show' | 'drop') => {
    if (kind === 'drop' && !window.confirm(`确认删除公告「${row.title}」？删除后用户端不再显示，且无法恢复。`)) return
    setBusy(row.id); setNotice(null)
    try {
      if (kind === 'drop') await content.dropNotice(row.id); else await content.toggleNotice(row.id)
      setNotice({ tone: 'ok', text: kind === 'drop' ? `公告「${row.title}」已删除。` : `公告「${row.title}」已${row.show ? '隐藏' : '显示'}。` })
      await load()
    } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!draft) return
    if (!draft.title.trim() || !draft.content.trim()) { setFormError('标题和内容不能为空。'); return }
    if (draft.img_url.trim() && !/^https?:\/\/\S+$/i.test(draft.img_url.trim())) { setFormError('背景图片必须是 http(s) 绝对地址。'); return }
    setBusy('save'); setFormError(null)
    try {
      await content.saveNotice({ id: draft.id, title: draft.title, content: draft.content, img_url: draft.img_url.trim() || null, tags: draft.tags.split(/[,，]/), show: draft.show })
      setDraft(null); setNotice({ tone: 'ok', text: draft.id ? '公告已更新。' : '公告已创建。' }); await load()
    } catch (cause) { setFormError(err(cause)) } finally { setBusy(null) }
  }
  const saveOrder = async () => {
    if (!order) return
    setBusy('sort'); setNotice(null)
    try { await content.sortNotices(order.map((row) => row.id)); setOrder(null); setNotice({ tone: 'ok', text: '公告排序已保存。' }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const list = order ?? rows ?? []

  return <div className="xb-content-page">
    <div className="xb-page-title-row"><div><h2>公告管理</h2><p>发布与维护用户端公告；仅「显示」状态的公告会出现在用户首页，按排序升序展示。</p></div><div className="xb-users-head-actions"><span className="xb-permission-badge">content.manage</span>
      {order ? <><button type="button" className="xb-user-secondary" onClick={() => setOrder(null)} disabled={busy === 'sort'}>取消排序</button><button type="button" className="xb-primary-button" onClick={() => void saveOrder()} disabled={busy === 'sort'}>{busy === 'sort' ? '保存中…' : '保存排序'}</button></>
        : <><button type="button" className="xb-user-secondary" onClick={() => rows && setOrder(rows)} disabled={!rows || rows.length < 2}>调整排序</button><button type="button" className="xb-primary-button" onClick={() => { setFormError(null); setDraft(blank) }}>新建公告</button></>}
    </div></div>
    {notice ? <div className={notice.tone === 'ok' ? 'xb-action-notice' : 'xb-editor-error'} role={notice.tone === 'ok' ? 'status' : 'alert'}>{notice.text}</div> : null}
    {phase === 'error' ? <div className="xb-users-error" role="alert"><strong>无法加载公告</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
    {phase === 'loading' && !rows ? <div className="xb-users-state" role="status">正在加载公告…</div> : null}
    {phase !== 'error' && rows && rows.length === 0 ? <div className="xb-users-state"><strong>暂无公告</strong><span>点击「新建公告」发布第一条公告。</span></div> : null}
    {phase !== 'error' && list.length > 0 ? <section className="xb-users-table-card"><ul className="xb-content-list">
      {list.map((row, index) => <li key={row.id}>
        <div className="xb-content-main"><div className="xb-content-title"><span className={`xb-content-dot ${row.show ? 'is-on' : ''}`} aria-hidden="true" /><strong>{row.title}</strong>{row.tags.map((tag) => <span className="xb-content-tag" key={tag}>{tag}</span>)}</div>
          <p>{row.content.length > 140 ? `${row.content.slice(0, 140)}…` : row.content}</p>
          <small>#{row.id} · 排序 {row.sort} · {row.show ? '显示中' : '已隐藏'} · 更新于 {unixTime(row.updated_at)}</small></div>
        <div className="xb-user-actions">{order ? <><button type="button" onClick={() => setOrder(moved(order, index, -1))} disabled={index === 0} aria-label="上移">上移</button><button type="button" onClick={() => setOrder(moved(order, index, 1))} disabled={index === order.length - 1} aria-label="下移">下移</button></>
          : <><button type="button" onClick={() => { setFormError(null); setDraft({ id: row.id, title: row.title, content: row.content, img_url: row.img_url ?? '', tags: row.tags.join(', '), show: row.show }) }}>编辑</button><button type="button" onClick={() => void act(row, 'show')} disabled={busy === row.id}>{row.show ? '隐藏' : '显示'}</button><button type="button" onClick={() => void act(row, 'drop')} disabled={busy === row.id}>删除</button></>}</div>
      </li>)}
    </ul></section> : null}
    {draft ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(e) => { if (e.target === e.currentTarget && busy !== 'save') setDraft(null) }}><section className="xb-user-modal" role="dialog" aria-modal="true" aria-labelledby="notice-editor-title">
      <div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">{draft.id ? `公告 #${draft.id}` : '新公告'}</span><h3 id="notice-editor-title">{draft.id ? '编辑公告' : '新建公告'}</h3></div><button type="button" className="xb-modal-close" onClick={() => setDraft(null)} aria-label="关闭" disabled={busy === 'save'}>×</button></div>
      <form className="xb-user-form" onSubmit={(e) => void submit(e)}><div className="xb-user-form-body">
        <label><span>标题 <b>*</b></span><input value={draft.title} maxLength={255} onChange={(e) => setDraft({ ...draft, title: e.target.value })} required /></label>
        <label className="xb-form-wide"><span>内容 <b>*</b>（支持 Markdown）</span><textarea rows={8} value={draft.content} onChange={(e) => setDraft({ ...draft, content: e.target.value })} required /></label>
        <div className="xb-form-grid xb-form-wide"><label><span>背景图片 URL</span><input value={draft.img_url} maxLength={2048} placeholder="https://…" onChange={(e) => setDraft({ ...draft, img_url: e.target.value })} /></label><label><span>标签（逗号分隔）</span><input value={draft.tags} onChange={(e) => setDraft({ ...draft, tags: e.target.value })} /></label></div>
        <label className="xb-checkbox"><input type="checkbox" checked={draft.show} onChange={(e) => setDraft({ ...draft, show: e.target.checked })} />在用户端显示</label>
        {formError ? <div className="xb-editor-error" role="alert">{formError}</div> : null}
      </div><div className="xb-user-form-foot"><span>保存写入审计日志。</span><div><button type="button" className="xb-user-secondary" onClick={() => setDraft(null)} disabled={busy === 'save'}>取消</button><button type="submit" className="xb-primary-button" disabled={busy === 'save'}>{busy === 'save' ? '保存中…' : '保存'}</button></div></div></form>
    </section></div> : null}
  </div>
}
