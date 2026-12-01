/** 占位符语法与后端/渲染器一致：`{{var}}` 或带默认值的 `{{var|默认}}`，花括号内允许空白。 */
export function usesPlaceholder(content: string, name: string): boolean {
  return new RegExp(`\\{\\{\\s*${name}\\s*(\\|[^}]*)?\\}\\}`).test(content)
}

/** 返回缺失的必需占位符；只有变量确实不存在时才算缺失。 */
export function missingPlaceholders(content: string, required: readonly string[]): string[] {
  return required.filter((name) => !usesPlaceholder(content, name))
}
