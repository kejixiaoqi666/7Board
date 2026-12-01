// 公告/知识库正文渲染：先整体 HTML 转义，再套用受限 Markdown 语法，因此输出里只会出现本文件生成的标签。
// 链接只允许 http(s) 与客户端导入协议；图片只允许 http(s)。原文中的 HTML 标签按纯文本显示（有意差异：上游 markdown-it html:true）。
const ESCAPES: Record<string, string> = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }
const escapeHtml = (text: string) => text.replace(/[&<>"']/g, ch => ESCAPES[ch])
const unescapeHtml = (text: string) => text.replace(/&(amp|lt|gt|quot|#39);/g, (_, name: string) => ({ amp: '&', lt: '<', gt: '>', quot: '"', '#39': "'" } as Record<string, string>)[name])
const LINK_SCHEMES = ['http:', 'https:', 'clash:', 'shadowrocket:', 'sing-box:', 'stash:', 'surge:', 'quantumult-x:', 'hiddify:', 'surfboard:']

export function safeHref(raw: string, images = false): string {
  try {
    const url = new URL(raw, window.location.origin)
    const allowed = images ? ['http:', 'https:'] : LINK_SCHEMES
    return allowed.includes(url.protocol) && !url.username && !url.password ? url.href : ''
  } catch { return '' }
}

function inline(escaped: string): string {
  return escaped
    .replace(/`([^`]+)`/g, '<code>$1</code>')
    .replace(/!\[([^\]]*)\]\(([^)\s]+)\)/g, (_, alt: string, src: string) => {
      const href = safeHref(unescapeHtml(src), true)
      return href ? `<img alt="${alt}" src="${escapeHtml(href)}" loading="lazy">` : alt
    })
    .replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, (_, label: string, target: string) => {
      const href = safeHref(unescapeHtml(target))
      return href ? `<a href="${escapeHtml(href)}" target="_blank" rel="noopener noreferrer">${label}</a>` : label
    })
    .replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>')
    .replace(/(^|[^*])\*([^*\s][^*]*)\*/g, '$1<em>$2</em>')
}

export function renderMarkdown(source: string): string {
  const lines = escapeHtml(source.replace(/\r\n?/g, '\n')).split('\n')
  const out: string[] = []
  let paragraph: string[] = []
  let list: { ordered: boolean; items: string[] } | null = null
  const flushParagraph = () => { if (paragraph.length) { out.push(`<p>${paragraph.map(inline).join('<br>')}</p>`); paragraph = [] } }
  const flushList = () => {
    if (list) { const tag = list.ordered ? 'ol' : 'ul'; out.push(`<${tag}>${list.items.map(item => `<li>${inline(item)}</li>`).join('')}</${tag}>`); list = null }
  }
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]
    if (/^```/.test(line)) {
      flushParagraph(); flushList()
      const code: string[] = []
      while (++i < lines.length && !/^```/.test(lines[i])) code.push(lines[i])
      out.push(`<pre><code>${code.join('\n')}</code></pre>`)
      continue
    }
    const heading = /^(#{1,6})\s+(.*)$/.exec(line)
    if (heading) { flushParagraph(); flushList(); out.push(`<h${heading[1].length}>${inline(heading[2])}</h${heading[1].length}>`); continue }
    const item = /^\s*(?:([-*+])|(\d+)[.)])\s+(.*)$/.exec(line)
    if (item) {
      flushParagraph()
      const ordered = Boolean(item[2])
      if (!list || list.ordered !== ordered) { flushList(); list = { ordered, items: [] } }
      list.items.push(item[3])
      continue
    }
    const quote = /^&gt;\s?(.*)$/.exec(line)
    if (quote) { flushParagraph(); flushList(); out.push(`<blockquote>${inline(quote[1])}</blockquote>`); continue }
    if (/^\s*(-{3,}|\*{3,})\s*$/.test(line)) { flushParagraph(); flushList(); out.push('<hr>'); continue }
    if (!line.trim()) { flushParagraph(); flushList(); continue }
    flushList()
    paragraph.push(line)
  }
  flushParagraph(); flushList()
  return out.join('')
}
