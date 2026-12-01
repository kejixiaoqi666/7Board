// XBoard 系统状态与队列 SDK（V2/Admin/SystemController）。7Board 无 Horizon：数据来自
// PostgreSQL 的 job_runs/mail_outbox，processes 恒为 0；update/* 服务端明确拒绝，SDK 不提供。
import { XboardApiError, type XboardAdminApi } from './xboard.ts'

export interface XboardSystemStatus {
  schedule: boolean; horizon: boolean; schedule_last_runtime: number | null; database: boolean
  schema_version: number | null; expected_schema_version: number | null; build_id: string; started_at: number | null; uptime_seconds: number | null
}
export interface XboardQueueStats {
  failedJobs: number; jobsPerMinute: number; pausedMasters: number; processes: number; recentJobs: number; status: boolean
  queueWithMaxRuntime: string | null; queueWithMaxThroughput: string | null; wait: Record<string, number>
  periods: { failedJobs: number; recentJobs: number }
}
export interface XboardQueueWorkload { name: string; length: number; wait: number; processes: number }
export interface XboardQueueMaster { name: string; pid: number; status: string; build_id: string; started_at: number | null }
export interface XboardFailedJob { id: string; name: string; queue: string; connection: string; attempts: number; exception: string; failed_at: number }
export interface XboardFailedJobPage { data: XboardFailedJob[]; total: number; current: number; pageSize: number }

export interface XboardQueueApi {
  systemStatus(signal?: AbortSignal): Promise<XboardSystemStatus>
  queueStats(signal?: AbortSignal): Promise<XboardQueueStats>
  queueWorkload(signal?: AbortSignal): Promise<XboardQueueWorkload[]>
  queueMasters(signal?: AbortSignal): Promise<XboardQueueMaster[]>
  failedJobs(current?: number, pageSize?: number, signal?: AbortSignal): Promise<XboardFailedJobPage>
}

const invalid = (code: string) => new XboardApiError('invalid_response', 200, code)
const obj = (v: unknown, code: string): Record<string, unknown> => {
  if (!v || typeof v !== 'object' || Array.isArray(v)) throw invalid(code)
  return v as Record<string, unknown>
}
const num = (v: unknown, fallback = 0) => (typeof v === 'number' && Number.isFinite(v) ? v : fallback)
const optNum = (v: unknown) => (typeof v === 'number' && Number.isFinite(v) ? v : null)
const optStr = (v: unknown) => (typeof v === 'string' ? v.slice(0, 200) : null)
const arr = (v: unknown, code: string): unknown[] => { if (!Array.isArray(v)) throw invalid(code); return v.slice(0, 500) }

export function parseSystemStatus(value: unknown): XboardSystemStatus {
  const r = obj(value, 'invalid_system_status')
  if (typeof r.schedule !== 'boolean') throw invalid('invalid_system_status')
  return {
    schedule: r.schedule, horizon: r.horizon === true, schedule_last_runtime: optNum(r.schedule_last_runtime), database: r.database === true,
    schema_version: optNum(r.schema_version), expected_schema_version: optNum(r.expected_schema_version), build_id: optStr(r.build_id) ?? '',
    started_at: optNum(r.started_at), uptime_seconds: optNum(r.uptime_seconds),
  }
}

export function parseQueueStats(value: unknown): XboardQueueStats {
  const r = obj(value, 'invalid_queue_stats')
  if (typeof r.failedJobs !== 'number') throw invalid('invalid_queue_stats')
  const wait: Record<string, number> = {}
  if (r.wait && typeof r.wait === 'object' && !Array.isArray(r.wait)) for (const [k, v] of Object.entries(r.wait).slice(0, 50)) if (typeof v === 'number') wait[k] = v
  const periods = r.periods && typeof r.periods === 'object' ? r.periods as Record<string, unknown> : {}
  return {
    failedJobs: num(r.failedJobs), jobsPerMinute: num(r.jobsPerMinute), pausedMasters: num(r.pausedMasters), processes: num(r.processes), recentJobs: num(r.recentJobs),
    status: r.status === true, queueWithMaxRuntime: optStr(r.queueWithMaxRuntime), queueWithMaxThroughput: optStr(r.queueWithMaxThroughput), wait,
    periods: { failedJobs: num(periods.failedJobs), recentJobs: num(periods.recentJobs) },
  }
}

export function parseFailedJobPage(value: unknown): XboardFailedJobPage {
  const r = obj(value, 'invalid_failed_jobs')
  if (typeof r.total !== 'number') throw invalid('invalid_failed_jobs')
  return {
    total: r.total, current: num(r.current, 1), pageSize: num(r.page_size, 20),
    data: arr(r.data, 'invalid_failed_jobs').map((v) => {
      const j = obj(v, 'invalid_failed_jobs')
      if (typeof j.id !== 'string') throw invalid('invalid_failed_jobs')
      return { id: j.id, name: optStr(j.name) ?? '', queue: optStr(j.queue) ?? '', connection: optStr(j.connection) ?? '', attempts: num(j.attempts), exception: typeof j.exception === 'string' ? j.exception.slice(0, 2000) : '', failed_at: num(j.failed_at) }
    }),
  }
}

export function createXboardQueueApi(base: Pick<XboardAdminApi, 'requestJson'>): XboardQueueApi {
  return {
    systemStatus: async (signal) => parseSystemStatus(await base.requestJson('system/getSystemStatus', { signal })),
    queueStats: async (signal) => parseQueueStats(await base.requestJson('system/getQueueStats', { signal })),
    queueWorkload: async (signal) => arr(await base.requestJson('system/getQueueWorkload', { signal }), 'invalid_workload').map((v) => {
      const r = obj(v, 'invalid_workload')
      if (typeof r.name !== 'string') throw invalid('invalid_workload')
      return { name: r.name.slice(0, 100), length: num(r.length), wait: num(r.wait), processes: num(r.processes) }
    }),
    queueMasters: async (signal) => arr(await base.requestJson('system/getQueueMasters', { signal }), 'invalid_masters').map((v) => {
      const r = obj(v, 'invalid_masters')
      return { name: optStr(r.name) ?? '', pid: num(r.pid), status: optStr(r.status) ?? '', build_id: optStr(r.build_id) ?? '', started_at: optNum(r.started_at) }
    }),
    failedJobs: async (current = 1, pageSize = 20, signal) => {
      const c = Math.max(1, Math.min(100000, Math.trunc(current))); const s = Math.max(10, Math.min(100, Math.trunc(pageSize)))
      return parseFailedJobPage(await base.requestJson('system/getHorizonFailedJobs', { params: { current: c, page_size: s }, signal }))
    },
  }
}
