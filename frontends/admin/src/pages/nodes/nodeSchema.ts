import type { XboardNodeType } from '@sevenboard/admin-api'

/** Per-type protocol_settings field schema mirroring upstream ServerSave rules. */
export type Field = { path: string; label: string; kind: 'text' | 'number' | 'bool' | 'select' | 'json' | 'list'; options?: Array<[string | number, string]>; required?: boolean; showIf?: (ps: Record<string, unknown>) => boolean; placeholder?: string }

const NETWORKS: Array<[string, string]> = [['tcp', 'TCP'], ['ws', 'WebSocket'], ['grpc', 'gRPC'], ['h2', 'HTTP/2'], ['httpupgrade', 'HTTPUpgrade'], ['xhttp', 'XHTTP']]
const tlsSettings = (when: (ps: Record<string, unknown>) => boolean): Field[] => [
  { path: 'tls_settings.server_name', label: 'TLS SNI', kind: 'text', showIf: when },
  { path: 'tls_settings.allow_insecure', label: '允许不安全证书', kind: 'bool', showIf: when },
  { path: 'tls_settings.ech.enabled', label: '启用 ECH', kind: 'bool', showIf: when },
  { path: 'tls_settings.ech.config', label: 'ECH Config', kind: 'text', showIf: (ps) => when(ps) && get(ps, 'tls_settings.ech.enabled') === true },
  { path: 'tls_settings.ech.key', label: 'ECH Key', kind: 'text', showIf: (ps) => when(ps) && get(ps, 'tls_settings.ech.enabled') === true },
]
const tlsObject: Field[] = [
  { path: 'tls.server_name', label: 'TLS SNI', kind: 'text' },
  { path: 'tls.allow_insecure', label: '允许不安全证书', kind: 'bool' },
  { path: 'tls.ech.enabled', label: '启用 ECH', kind: 'bool' },
  { path: 'tls.ech.config', label: 'ECH Config', kind: 'text', showIf: (ps) => get(ps, 'tls.ech.enabled') === true },
  { path: 'tls.ech.key', label: 'ECH Key', kind: 'text', showIf: (ps) => get(ps, 'tls.ech.enabled') === true },
]
const reality = (when: (ps: Record<string, unknown>) => boolean): Field[] => [
  { path: 'reality_settings.server_name', label: 'Reality 目标 SNI', kind: 'text', showIf: when },
  { path: 'reality_settings.server_port', label: 'Reality 目标端口', kind: 'number', showIf: when },
  { path: 'reality_settings.public_key', label: 'Reality 公钥', kind: 'text', showIf: when },
  { path: 'reality_settings.private_key', label: 'Reality 私钥', kind: 'text', showIf: when },
  { path: 'reality_settings.short_id', label: 'Short ID', kind: 'text', showIf: when },
  { path: 'reality_settings.allow_insecure', label: 'Reality 允许不安全', kind: 'bool', showIf: when },
]
const multiplex: Field[] = [
  { path: 'multiplex.enabled', label: '多路复用', kind: 'bool' },
  { path: 'multiplex.protocol', label: '复用协议', kind: 'select', options: [['yamux', 'yamux'], ['h2mux', 'h2mux'], ['smux', 'smux']], showIf: (ps) => get(ps, 'multiplex.enabled') === true },
  { path: 'multiplex.max_connections', label: '最大连接数', kind: 'number', showIf: (ps) => get(ps, 'multiplex.enabled') === true },
  { path: 'multiplex.padding', label: '复用填充', kind: 'bool', showIf: (ps) => get(ps, 'multiplex.enabled') === true },
]
const utls: Field[] = [
  { path: 'utls.enabled', label: 'uTLS', kind: 'bool' },
  { path: 'utls.fingerprint', label: 'uTLS 指纹', kind: 'select', options: [['chrome', 'chrome'], ['firefox', 'firefox'], ['safari', 'safari'], ['ios', 'ios'], ['edge', 'edge'], ['random', 'random']], showIf: (ps) => get(ps, 'utls.enabled') === true },
]
const transport: Field[] = [
  { path: 'network', label: '传输协议', kind: 'select', options: NETWORKS, required: true },
  { path: 'network_settings', label: '传输配置（JSON）', kind: 'json', placeholder: '{"path":"/ws","headers":{"Host":"cdn.example.com"}}' },
]
const tlsOn = (ps: Record<string, unknown>) => Number(ps.tls) === 1
const realityOn = (ps: Record<string, unknown>) => Number(ps.tls) === 2

export const SCHEMA: Record<XboardNodeType, Field[]> = {
  vless: [{ path: 'tls', label: '安全', kind: 'select', options: [[0, '无'], [1, 'TLS'], [2, 'Reality']], required: true }, ...transport, { path: 'flow', label: '流控', kind: 'select', options: [['', '无'], ['xtls-rprx-vision', 'xtls-rprx-vision']] },
    ...tlsSettings(tlsOn), ...reality(realityOn), { path: 'encryption.enabled', label: 'VLESS Encryption', kind: 'bool' }, { path: 'encryption.encryption', label: 'encryption', kind: 'text', showIf: (ps) => get(ps, 'encryption.enabled') === true }, { path: 'encryption.decryption', label: 'decryption', kind: 'text', showIf: (ps) => get(ps, 'encryption.enabled') === true }, ...multiplex, ...utls],
  vmess: [{ path: 'tls', label: 'TLS', kind: 'select', options: [[0, '关闭'], [1, '开启']], required: true }, ...transport, ...tlsSettings(tlsOn), ...multiplex, ...utls],
  trojan: [{ path: 'tls', label: '安全', kind: 'select', options: [[1, 'TLS'], [2, 'Reality']] }, ...transport, { path: 'server_name', label: 'SNI', kind: 'text' }, { path: 'allow_insecure', label: '允许不安全证书', kind: 'bool' }, ...reality(realityOn), ...multiplex, ...utls],
  shadowsocks: [{ path: 'cipher', label: '加密方式', kind: 'select', required: true, options: ['aes-128-gcm', 'aes-192-gcm', 'aes-256-gcm', 'chacha20-ietf-poly1305', '2022-blake3-aes-128-gcm', '2022-blake3-aes-256-gcm', '2022-blake3-chacha20-poly1305'].map((c) => [c, c]) },
    { path: 'obfs', label: '混淆', kind: 'select', options: [['', '无'], ['http', 'HTTP']] }, { path: 'obfs_settings.path', label: '混淆路径', kind: 'text', showIf: (ps) => ps.obfs === 'http' }, { path: 'obfs_settings.host', label: '混淆 Host', kind: 'text', showIf: (ps) => ps.obfs === 'http' },
    { path: 'plugin', label: '插件', kind: 'text', placeholder: 'obfs-local / v2ray-plugin' }, { path: 'plugin_opts', label: '插件参数', kind: 'text' }],
  hysteria: [{ path: 'version', label: '协议版本', kind: 'select', options: [[2, 'Hysteria2'], [1, 'Hysteria1']], required: true }, { path: 'alpn', label: 'ALPN', kind: 'text' },
    { path: 'obfs.open', label: '混淆', kind: 'bool' }, { path: 'obfs.type', label: '混淆类型', kind: 'select', options: [['salamander', 'salamander']], showIf: (ps) => get(ps, 'obfs.open') === true }, { path: 'obfs.password', label: '混淆密码', kind: 'text', showIf: (ps) => get(ps, 'obfs.open') === true },
    { path: 'bandwidth.up', label: '上行带宽 Mbps', kind: 'number' }, { path: 'bandwidth.down', label: '下行带宽 Mbps', kind: 'number' }, { path: 'hop_interval', label: '端口跳跃间隔（秒）', kind: 'number' }, ...tlsObject],
  tuic: [{ path: 'version', label: '协议版本', kind: 'select', options: [[5, 'v5'], [4, 'v4']] }, { path: 'congestion_control', label: '拥塞控制', kind: 'select', options: [['bbr', 'bbr'], ['cubic', 'cubic'], ['new_reno', 'new_reno']] },
    { path: 'alpn', label: 'ALPN（每行一个）', kind: 'list' }, { path: 'udp_relay_mode', label: 'UDP 转发', kind: 'select', options: [['native', 'native'], ['quic', 'quic']] }, ...tlsObject],
  anytls: [...tlsObject, { path: 'alpn', label: 'ALPN', kind: 'text' }, { path: 'padding_scheme', label: '填充方案（每行一条）', kind: 'list' }],
  socks: [{ path: 'tls', label: 'TLS', kind: 'select', options: [[0, '关闭'], [1, '开启']] }, ...tlsSettings(tlsOn)],
  naive: [{ path: 'tls', label: 'TLS', kind: 'select', options: [[0, '关闭'], [1, '开启']], required: true }, { path: 'tls_settings', label: 'TLS 设置（JSON）', kind: 'json' }],
  http: [{ path: 'tls', label: 'TLS', kind: 'select', options: [[0, '关闭'], [1, '开启']], required: true }, ...tlsSettings(tlsOn)],
  mieru: [{ path: 'transport', label: '传输方式', kind: 'select', options: [['TCP', 'TCP'], ['UDP', 'UDP']], required: true }, { path: 'traffic_pattern', label: 'Traffic Pattern', kind: 'text' }, ...multiplex],
}

export const DEFAULTS: Record<XboardNodeType, Record<string, unknown>> = {
  vless: { tls: 0, network: 'tcp' }, vmess: { tls: 0, network: 'tcp' }, trojan: { tls: 1, network: 'tcp' }, shadowsocks: { cipher: 'aes-128-gcm' },
  hysteria: { version: 2, tls: {} }, tuic: { version: 5, congestion_control: 'bbr', tls: {} }, anytls: { tls: {} }, socks: { tls: 0 }, naive: { tls: 1 }, http: { tls: 0 }, mieru: { transport: 'TCP' },
}

export function get(obj: Record<string, unknown>, path: string): unknown {
  return path.split('.').reduce<unknown>((cur, key) => (cur && typeof cur === 'object' ? (cur as Record<string, unknown>)[key] : undefined), obj)
}
export function set(obj: Record<string, unknown>, path: string, value: unknown): Record<string, unknown> {
  const keys = path.split('.')
  const root: Record<string, unknown> = { ...obj }
  let cur = root
  keys.forEach((key, i) => {
    if (i === keys.length - 1) { if (value === undefined || value === '') delete cur[key]; else cur[key] = value; return }
    const next = cur[key] && typeof cur[key] === 'object' && !Array.isArray(cur[key]) ? { ...(cur[key] as Record<string, unknown>) } : {}
    cur[key] = next; cur = next
  })
  return root
}
