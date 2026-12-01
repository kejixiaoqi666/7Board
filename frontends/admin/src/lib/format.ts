const nf = new Intl.NumberFormat('zh-CN')

export function fmtNum(n: number): string {
  return nf.format(n)
}

export function fmtBytes(n: number): string {
  if (!Number.isFinite(n) || n < 0) return '—'
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB']
  let v = n
  let i = 0
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024
    i++
  }
  return `${i === 0 ? v : v.toFixed(2)} ${units[i]}`
}

export function fmtTime(s: string | null): string {
  if (!s) return '—'
  // PostgreSQL timestamptz::text uses a space separator and a +00 offset.
  // Normalize that wire form before handing it to browser Date parsing.
  const normalized = s.replace(
    /^(\d{4}-\d{2}-\d{2}) (\d{2}:\d{2}:\d{2}(?:\.\d+)?) ([+-]\d{2})(\d{2})$/,
    '$1T$2$3:$4',
  )
  const d = new Date(normalized)
  return Number.isNaN(d.getTime()) ? s : d.toLocaleString('zh-CN', { hour12: false })
}
