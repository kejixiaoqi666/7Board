// XBoard 公告 / 知识库管理端 SDK（V2/Admin/NoticeController、KnowledgeController）。
// 所有响应都经有界解析：未知字段丢弃，类型不符抛 invalid_response，不把服务器对象原样透传给页面。
import { XboardApiError, type XboardAdminApi } from './xboard.ts'

export interface XboardNotice {
  id: number
  title: string
  content: string
  img_url: string | null
  tags: string[]
  show: boolean
  sort: number
  created_at: number
  updated_at: number
}
export interface XboardNoticeInput {
  id?: number
  title: string
  content: string
  img_url?: string | null
  tags?: string[]
  show?: boolean
}
export interface XboardKnowledgeRow { id: number; title: string; category: string; show: boolean; updated_at: number }
export interface XboardKnowledge extends XboardKnowledgeRow { language: string; body: string; sort: number; created_at: number }
export interface XboardKnowledgeInput { id?: number; language: string; category: string; title: string; body: string; show?: boolean }

export interface XboardContentApi {
  fetchNotices(signal?: AbortSignal): Promise<XboardNotice[]>
  saveNotice(input: XboardNoticeInput, signal?: AbortSignal): Promise<true>
  dropNotice(id: number, signal?: AbortSignal): Promise<true>
  toggleNotice(id: number, signal?: AbortSignal): Promise<true>
  sortNotices(ids: number[], signal?: AbortSignal): Promise<true>
  fetchKnowledge(signal?: AbortSignal): Promise<XboardKnowledgeRow[]>
  knowledgeDetail(id: number, signal?: AbortSignal): Promise<XboardKnowledge>
  knowledgeCategories(signal?: AbortSignal): Promise<string[]>
  saveKnowledge(input: XboardKnowledgeInput, signal?: AbortSignal): Promise<true>
  dropKnowledge(id: number, signal?: AbortSignal): Promise<true>
  toggleKnowledge(id: number, signal?: AbortSignal): Promise<true>
  sortKnowledge(ids: number[], signal?: AbortSignal): Promise<true>
}

const invalid = (code: string) => new XboardApiError('invalid_response', 200, code)
const record = (value: unknown, code: string): Record<string, unknown> => {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw invalid(code)
  return value as Record<string, unknown>
}
const int = (value: unknown, code: string): number => {
  if (typeof value !== 'number' || !Number.isSafeInteger(value)) throw invalid(code)
  return value
}
const str = (value: unknown, code: string): string => {
  if (typeof value !== 'string') throw invalid(code)
  return value
}
const list = (value: unknown, code: string): unknown[] => {
  if (!Array.isArray(value)) throw invalid(code)
  return value
}

export function parseNotice(value: unknown): XboardNotice {
  const r = record(value, 'invalid_notice')
  return {
    id: int(r.id, 'invalid_notice'), title: str(r.title, 'invalid_notice'), content: str(r.content, 'invalid_notice'),
    img_url: typeof r.img_url === 'string' && r.img_url ? r.img_url : null,
    tags: Array.isArray(r.tags) ? r.tags.filter((tag): tag is string => typeof tag === 'string').slice(0, 50) : [],
    show: r.show === true, sort: typeof r.sort === 'number' ? r.sort : 0,
    created_at: typeof r.created_at === 'number' ? r.created_at : 0, updated_at: typeof r.updated_at === 'number' ? r.updated_at : 0,
  }
}
export function parseKnowledgeRow(value: unknown): XboardKnowledgeRow {
  const r = record(value, 'invalid_knowledge')
  return { id: int(r.id, 'invalid_knowledge'), title: str(r.title, 'invalid_knowledge'), category: str(r.category, 'invalid_knowledge'), show: r.show === true, updated_at: typeof r.updated_at === 'number' ? r.updated_at : 0 }
}
export function parseKnowledge(value: unknown): XboardKnowledge {
  const r = record(value, 'invalid_knowledge')
  return { ...parseKnowledgeRow(r), language: str(r.language, 'invalid_knowledge'), body: str(r.body, 'invalid_knowledge'), sort: typeof r.sort === 'number' ? r.sort : 0, created_at: typeof r.created_at === 'number' ? r.created_at : 0 }
}

function positiveId(id: unknown, code: string): number {
  if (typeof id !== 'number' || !Number.isSafeInteger(id) || id <= 0) throw new XboardApiError('bad_request', 0, code)
  return id
}
function sortIds(ids: number[], code: string): number[] {
  if (!Array.isArray(ids) || ids.length === 0 || ids.length > 500) throw new XboardApiError('bad_request', 0, code)
  const clean = ids.map((id) => positiveId(id, code))
  if (new Set(clean).size !== clean.length) throw new XboardApiError('bad_request', 0, code)
  return clean
}
function text(value: unknown, max: number, code: string, allowEmpty = false): string {
  if (typeof value !== 'string') throw new XboardApiError('bad_request', 0, code)
  if ((!allowEmpty && !value.trim()) || value.length > max) throw new XboardApiError('bad_request', 0, code)
  return value
}

export function createXboardContentApi(base: Pick<XboardAdminApi, 'requestJson'>): XboardContentApi {
  const post = async (path: string, body: Record<string, unknown>, signal?: AbortSignal): Promise<true> => {
    await base.requestJson(path, { method: 'POST', body, signal })
    return true
  }
  return {
    fetchNotices: async (signal) => list(await base.requestJson('notice/fetch', { signal }), 'invalid_notice_list').map(parseNotice),
    saveNotice: async (input, signal) => {
      const body: Record<string, unknown> = { title: text(input.title, 255, 'notice_title_invalid'), content: text(input.content, 262_144, 'notice_content_invalid') }
      if (input.id !== undefined) body.id = positiveId(input.id, 'notice_id_invalid')
      if (input.img_url !== undefined) body.img_url = input.img_url ? text(input.img_url.trim(), 2048, 'notice_img_invalid') : null
      if (input.tags !== undefined) body.tags = input.tags.map((tag) => tag.trim()).filter(Boolean).slice(0, 50)
      if (input.show !== undefined) body.show = input.show
      return post('notice/save', body, signal)
    },
    dropNotice: async (id, signal) => post('notice/drop', { id: positiveId(id, 'notice_id_invalid') }, signal),
    toggleNotice: async (id, signal) => post('notice/show', { id: positiveId(id, 'notice_id_invalid') }, signal),
    sortNotices: async (ids, signal) => post('notice/sort', { ids: sortIds(ids, 'notice_sort_invalid') }, signal),
    fetchKnowledge: async (signal) => list(await base.requestJson('knowledge/fetch', { signal }), 'invalid_knowledge_list').map(parseKnowledgeRow),
    knowledgeDetail: async (id, signal) => parseKnowledge(await base.requestJson('knowledge/fetch', { params: { id: positiveId(id, 'knowledge_id_invalid') }, signal })),
    knowledgeCategories: async (signal) => list(await base.requestJson('knowledge/getCategory', { signal }), 'invalid_category_list').filter((item): item is string => typeof item === 'string'),
    saveKnowledge: async (input, signal) => {
      const body: Record<string, unknown> = {
        language: text(input.language, 10, 'knowledge_language_invalid'), category: text(input.category, 160, 'knowledge_category_invalid'),
        title: text(input.title, 255, 'knowledge_title_invalid'), body: text(input.body, 262_144, 'knowledge_body_invalid'),
      }
      if (input.id !== undefined) body.id = positiveId(input.id, 'knowledge_id_invalid')
      if (input.show !== undefined) body.show = input.show
      return post('knowledge/save', body, signal)
    },
    dropKnowledge: async (id, signal) => post('knowledge/drop', { id: positiveId(id, 'knowledge_id_invalid') }, signal),
    toggleKnowledge: async (id, signal) => post('knowledge/show', { id: positiveId(id, 'knowledge_id_invalid') }, signal),
    sortKnowledge: async (ids, signal) => post('knowledge/sort', { ids: sortIds(ids, 'knowledge_sort_invalid') }, signal),
  }
}
