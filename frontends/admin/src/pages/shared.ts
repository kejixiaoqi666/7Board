import { XboardApiError } from '@sevenboard/admin-api'

/** 统一的中文错误提示；不回显服务端原文，避免泄露内部信息。 */
export function apiErrorText(error: unknown, area: string, permission: string): string {
  if (error instanceof XboardApiError) {
    if (error.kind === 'unauthorized') return '管理员会话已失效，请重新登录。'
    if (error.kind === 'forbidden') return `当前账号没有${area}权限（${permission}）。`
    if (error.kind === 'unavailable') return `${area}服务暂不可用，请稍后重试。`
    if (error.kind === 'network') return `无法连接${area}服务，请检查控制面。`
    if (error.status === 0) return '输入不符合要求，请检查后重试。'
    if (error.kind === 'bad_request') return '请求被拒绝：数据不符合要求或状态已变化，请刷新后重试。'
    return `${area}服务请求失败（${error.code}）。`
  }
  return `${area}服务返回了无法识别的错误。`
}

export function unixTime(epoch: number | null | undefined): string {
  if (!epoch) return '—'
  const d = new Date(epoch * 1000)
  const p = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`
}

/** 将数组中下标 index 的元素与相邻元素交换，返回新数组。 */
export function moved<T>(items: T[], index: number, delta: -1 | 1): T[] {
  const target = index + delta
  if (target < 0 || target >= items.length) return items
  const next = items.slice()
  ;[next[index], next[target]] = [next[target], next[index]]
  return next
}
