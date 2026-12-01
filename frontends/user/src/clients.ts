// 一键订阅：上游 Xboard 主题的客户端导入链接与协议选择（types 参数）。
export type Platform = 'windows' | 'mac' | 'ios' | 'android' | 'unknown'

export const PROTOCOL_OPTIONS = [
  { label: '自动', value: 'auto' },
  { label: '全部', value: 'all' },
  { label: 'Anytls', value: 'anytls' },
  { label: 'Vless', value: 'vless' },
  { label: 'Hy1', value: 'hysteria' },
  { label: 'Hy2', value: 'hysteria2' },
  { label: 'Shadowsocks', value: 'shadowsocks' },
  { label: 'Vmess', value: 'vmess' },
  { label: 'Trojan', value: 'trojan' },
  { label: 'Mieru', value: 'mieru' },
] as const

export function detectPlatform(userAgent: string): Platform {
  const agent = userAgent.toLowerCase()
  if (agent.includes('windows')) return 'windows'
  if (agent.includes('iphone') || agent.includes('ipad')) return 'ios'
  if (agent.includes('macintosh')) return 'mac'
  if (agent.includes('android')) return 'android'
  return 'unknown'
}

/** auto/空 → 原链接；all → types=all；其余 → types=a,b。仅处理 http(s) 链接，其他输入原样返回空串。 */
export function withTypes(subscribeUrl: string, protocols: readonly string[]): string {
  if (!subscribeUrl) return ''
  let url: URL
  try { url = new URL(subscribeUrl) } catch { return '' }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') return ''
  const types = protocols.includes('all') ? 'all' : protocols.filter(item => item !== 'auto').join(',')
  if (types) url.searchParams.set('types', types)
  else url.searchParams.delete('types')
  return url.toString()
}

function base64Url(text: string): string {
  const bytes = new TextEncoder().encode(text)
  let binary = ''
  for (const byte of bytes) binary += String.fromCharCode(byte)
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')
}

/** 与上游主题相同的客户端清单与 URL 模板；按平台过滤（未知平台显示全部）。 */
export function buildClientLinks(subscribeUrl: string, title: string, platform: Platform): { name: string; url: string }[] {
  if (!subscribeUrl) return []
  const name = encodeURIComponent(title || '')
  const url = encodeURIComponent(subscribeUrl)
  const clients: { name: string; platforms: Platform[]; url: string }[] = [
    { name: 'Clash', platforms: ['windows'], url: `clash://install-config?url=${url}&name=${name}` },
    { name: 'Clash Meta', platforms: ['mac', 'android'], url: `clash://install-config?url=${url}&name=${name}` },
    { name: 'Hiddify', platforms: ['mac', 'android', 'windows', 'ios'], url: `hiddify://import/${subscribeUrl}#${name}` },
    { name: 'SingBox', platforms: ['android', 'mac', 'ios'], url: `sing-box://import-remote-profile?url=${url}#${name}` },
    { name: 'Shadowrocket', platforms: ['mac', 'ios'], url: `shadowrocket://add/sub://${base64Url(subscribeUrl)}?remark=${name}` },
    { name: 'QuantumultX', platforms: ['mac', 'ios'], url: `quantumult-x:///update-configuration?remote-resource=${encodeURIComponent(JSON.stringify({ server_remote: [`${subscribeUrl}, tag=${title || '订阅'}`] }))}` },
    { name: 'Surge', platforms: ['mac', 'ios'], url: `surge:///install-config?url=${url}&name=${name}` },
    { name: 'Stash', platforms: ['mac', 'ios'], url: `stash://install-config?url=${url}&name=${name}` },
    { name: 'NekoBox', platforms: ['android'], url: `clash://install-config?url=${url}&name=${name}` },
    { name: 'Surfboard', platforms: ['android'], url: `surfboard:///install-config?url=${url}&name=${name}` },
  ]
  return clients.filter(client => platform === 'unknown' || client.platforms.includes(platform)).map(({ name: label, url: link }) => ({ name: label, url: link }))
}
