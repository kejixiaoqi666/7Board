import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react'
import { createXboardContentApi, type XboardAdminApi, type XboardKnowledgeRow } from '@sevenboard/admin-api'
import { apiErrorText, moved, unixTime } from '../shared'

type Draft = { id?: number; language: string; category: string; title: string; body: string; show: boolean }
const blank: Draft = { language: 'zh-CN', category: '', title: '', body: '', show: true }
const LANGUAGES = [['zh-CN', '简体中文'], ['zh-TW', '繁體中文'], ['en-US', 'English'], ['ja-JP', '日本語'], ['vi-VN', 'Tiếng Việt'], ['ko-KR', '한국어'], ['fa-IR', 'فارسی'], ['ru-RU', 'Русский']] as const
const err = (e: unknown) => apiErrorText(e, '知识库', 'content.manage')

export function KnowledgePage({ api }: { api: XboardAdminApi }) {
  const content = useMemo(() => createXboardContentApi(api), [api])
  const [rows, setRows] = useState<XboardKnowledgeRow[] | null>(null)
  const [categories, setCategories] = useState<string[]>([])
  const [phase, setPhase] = useState<'loading' | 'ready' | 'error'>('loading')
  const [error, setError] = useState<unknown>(null)
  const [notice, setNotice] = useState<{ tone: 'ok' | 'error'; text: string } | null>(null)
  const [busy, setBusy] = useState<number | 'sort' | 'save' | 'open' | null>(null)
  const [draft, setDraft] = useState<Draft | null>(null)
  const [formError, setFormError] = useState<string | null>(null)
  const [order, setOrder] = useState<XboardKnowledgeRow[] | null>(null)

  const load = useCallback(async () => {
    setPhase('loading'); setError(null)
    try {
      const [list, cats] = await Promise.all([content.fetchKnowledge(), content.knowledgeCategories()])
      setRows(list); setCategories(cats); setPhase('ready')
    } catch (cause) { setError(cause); setPhase('error') }
  }, [content])
  useEffect(() => { void load() }, [load])

  const open = async (row: XboardKnowledgeRow) => {
    setBusy('open'); setNotice(null)
    try {
      const d = await content.knowledgeDetail(row.id)
      setFormError(null); setDraft({ id: d.id, language: d.language, category: d.category, title: d.title, body: d.body, show: d.show })
    } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const act = async (row: XboardKnowledgeRow, kind: 'show' | 'drop') => {
    if (kind === 'drop' && !window.confirm(`确认删除文章「${row.title}」？删除后无法恢复。`)) return
    setBusy(row.id); setNotice(null)
    try {
      if (kind === 'drop') await content.dropKnowledge(row.id); else await content.toggleKnowledge(row.id)
      setNotice({ tone: 'ok', text: kind === 'drop' ? `文章「${row.title}」已删除。` : `文章「${row.title}」已${row.show ? '隐藏' : '显示'}。` })
      await load()
    } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!draft) return
    if (!draft.title.trim() || !draft.body.trim() || !draft.category.trim()) { setFormError('标题、分类和正文不能为空。'); return }
    setBusy('save'); setFormError(null)
    try {
      await content.saveKnowledge({ id: draft.id, language: draft.language, category: draft.category.trim(), title: draft.title, body: draft.body, show: draft.show })
      setDraft(null); setNotice({ tone: 'ok', text: draft.id ? '文章已更新。' : '文章已创建。' }); await load()
    } catch (cause) { setFormError(err(cause)) } finally { setBusy(null) }
  }
  const saveOrder = async () => {
    if (!order) return
    setBusy('sort'); setNotice(null)
    try { await content.sortKnowledge(order.map((row) => row.id)); setOrder(null); setNotice({ tone: 'ok', text: '文章排序已保存。' }); await load() } catch (cause) { setNotice({ tone: 'error', text: err(cause) }) } finally { setBusy(null) }
  }
  const list = order ?? rows ?? []

  return <div className="xb-content-page">
    <div className="xb-page-title-row"><div><h2>知识库管理</h2><p>维护用户端帮助文档；按分类分组，仅「显示」状态的文章对用户可见。正文支持 Markdown。</p></div><div className="xb-users-head-actions"><span className="xb-permission-badge">content.manage</span>
      {order ? <><button type="button" className="xb-user-secondary" onClick={() => setOrder(null)} disabled={busy === 'sort'}>取消排序</button><button type="button" className="xb-primary-button" onClick={() => void saveOrder()} disabled={busy === 'sort'}>{busy === 'sort' ? '保存中…' : '保存排序'}</button></>
        : <><button type="button" className="xb-user-secondary" onClick={() => rows && setOrder(rows)} disabled={!rows || rows.length < 2}>调整排序</button><button type="button" className="xb-primary-button" onClick={() => { setFormError(null); setDraft(blank) }}>新建文章</button></>}
    </div></div>
    {notice ? <div className={notice.tone === 'ok' ? 'xb-action-notice' : 'xb-editor-error'} role={notice.tone === 'ok' ? 'status' : 'alert'}>{notice.text}</div> : null}
    {phase === 'error' ? <div className="xb-users-error" role="alert"><strong>无法加载知识库</strong><span>{err(error)}</span><button type="button" className="xb-user-secondary" onClick={() => void load()}>重试</button></div> : null}
    {phase === 'loading' && !rows ? <div className="xb-users-state" role="status">正在加载知识库…</div> : null}
    {phase !== 'error' && rows && rows.length === 0 ? <div className="xb-users-state"><strong>暂无文章</strong><span>点击「新建文章」编写第一篇帮助文档。</span></div> : null}
    {phase !== 'error' && list.length > 0 ? <section className="xb-users-table-card"><ul className="xb-content-list">
      {list.map((row, index) => <li key={row.id}>
        <div className="xb-content-main"><div className="xb-content-title"><span className={`xb-content-dot ${row.show ? 'is-on' : ''}`} aria-hidden="true" /><strong>{row.title}</strong><span className="xb-content-tag">{row.category}</span></div>
          <small>#{row.id} · {row.show ? '显示中' : '已隐藏'} · 更新于 {unixTime(row.updated_at)}</small></div>
        <div className="xb-user-actions">{order ? <><button type="button" onClick={() => setOrder(moved(order, index, -1))} disabled={index === 0}>上移</button><button type="button" onClick={() => setOrder(moved(order, index, 1))} disabled={index === order.length - 1}>下移</button></>
          : <><button type="button" onClick={() => void open(row)} disabled={busy === 'open'}>编辑</button><button type="button" onClick={() => void act(row, 'show')} disabled={busy === row.id}>{row.show ? '隐藏' : '显示'}</button><button type="button" onClick={() => void act(row, 'drop')} disabled={busy === row.id}>删除</button></>}</div>
      </li>)}
    </ul></section> : null}
    {draft ? <div className="xb-modal-backdrop" role="presentation" onMouseDown={(e) => { if (e.target === e.currentTarget && busy !== 'save') setDraft(null) }}><section className="xb-user-modal" role="dialog" aria-modal="true" aria-labelledby="knowledge-editor-title">
      <div className="xb-user-modal-head"><div><span className="xb-placeholder-kicker">{draft.id ? `文章 #${draft.id}` : '新文章'}</span><h3 id="knowledge-editor-title">{draft.id ? '编辑文章' : '新建文章'}</h3></div><button type="button" className="xb-modal-close" onClick={() => setDraft(null)} aria-label="关闭" disabled={busy === 'save'}>×</button></div>
      <form className="xb-user-form" onSubmit={(e) => void submit(e)}><div className="xb-user-form-body">
        <label><span>标题 <b>*</b></span><input value={draft.title} maxLength={255} onChange={(e) => setDraft({ ...draft, title: e.target.value })} required /></label>
        <div className="xb-form-grid xb-form-wide"><label><span>分类 <b>*</b></span><input value={draft.category} maxLength={160} list="knowledge-categories" onChange={(e) => setDraft({ ...draft, category: e.target.value })} required /><datalist id="knowledge-categories">{categories.map((c) => <option key={c} value={c} />)}</datalist></label>
          <label><span>语言</span><select value={draft.language} onChange={(e) => setDraft({ ...draft, language: e.target.value })}>{LANGUAGES.some(([v]) => v === draft.language) ? null : <option value={draft.language}>{draft.language}</option>}{LANGUAGES.map(([v, l]) => <option key={v} value={v}>{l}</option>)}</select></label></div>
        <label className="xb-form-wide"><span>正文 <b>*</b>（Markdown）</span><textarea rows={12} value={draft.body} onChange={(e) => setDraft({ ...draft, body: e.target.value })} required /></label>
        <label className="xb-checkbox"><input type="checkbox" checked={draft.show} onChange={(e) => setDraft({ ...draft, show: e.target.checked })} />在用户端显示</label>
        {formError ? <div className="xb-editor-error" role="alert">{formError}</div> : null}
      </div><div className="xb-user-form-foot"><span>保存写入审计日志。</span><div><button type="button" className="xb-user-secondary" onClick={() => setDraft(null)} disabled={busy === 'save'}>取消</button><button type="submit" className="xb-primary-button" disabled={busy === 'save'}>{busy === 'save' ? '保存中…' : '保存'}</button></div></div></form>
    </section></div> : null}
  </div>
}
