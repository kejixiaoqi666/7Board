import type { XboardAdminApi, XboardPlan, XboardPlanPatch } from '@sevenboard/admin-api'

export type PlanForm = { name: string; tags: string; content: string; transfer: string; speed: string; device: string; capacity: string; month: string; quarter: string; halfYear: string; year: string; show: boolean; sell: boolean; renew: boolean; forceUpdate: boolean }
export const emptyForm = (): PlanForm => ({ name: '', tags: '', content: '', transfer: '', speed: '', device: '', capacity: '', month: '', quarter: '', halfYear: '', year: '', show: true, sell: true, renew: true, forceUpdate: false })

export function formFor(plan?: XboardPlan): PlanForm {
  return plan ? {
    name: plan.name, tags: plan.tags.join(', '), content: plan.content,
    transfer: String(plan.transfer_enable), speed: plan.speed_limit == null ? '' : String(plan.speed_limit),
    device: plan.device_limit == null ? '' : String(plan.device_limit), capacity: plan.capacity_limit == null ? '' : String(plan.capacity_limit),
    month: plan.month_price == null ? '' : String(plan.month_price / 100), quarter: plan.quarter_price == null ? '' : String(plan.quarter_price / 100),
    halfYear: plan.half_year_price == null ? '' : String(plan.half_year_price / 100), year: plan.year_price == null ? '' : String(plan.year_price / 100),
    show: plan.show, sell: plan.sell, renew: plan.renew, forceUpdate: false,
  } : emptyForm()
}

function integerValue(value: string, label: string, max: number): number | null {
  const text = value.trim()
  if (!text) return null
  if (!/^\d+$/.test(text)) throw new Error(`${label}必须是非负整数。`)
  const parsed = Number(text)
  if (!Number.isSafeInteger(parsed) || parsed > max) throw new Error(`${label}超出允许范围。`)
  return parsed
}

function priceMinor(value: string, label: string): number | null {
  const text = value.trim()
  if (!text) return null
  if (!/^\d+(?:\.\d{1,2})?$/.test(text)) throw new Error(`${label}必须是最多两位小数的非负金额。`)
  const [whole, fraction = ''] = text.split('.')
  const minor = BigInt(whole) * 100n + BigInt(fraction.padEnd(2, '0'))
  if (minor > 1_000_000_000_000n) throw new Error(`${label}超出允许范围。`)
  return Number(minor)
}

export function patchFor(form: PlanForm): XboardPlanPatch {
  const name = form.name.trim()
  if (!name || name.length > 128) throw new Error('请输入有效的套餐名称。')
  const transfer = integerValue(form.transfer, '流量上限', 8_589_934_591)
  if (transfer === null || transfer < 1) throw new Error('流量上限必须是大于 0 的整数 GiB。')
  return {
    name, content: form.content.trim(), tags: form.tags.split(',').map((tag) => tag.trim()).filter(Boolean),
    transfer_enable: transfer, speed_limit: integerValue(form.speed, '速率', 73_786_976_294_838),
    device_limit: integerValue(form.device, '设备数', 2_147_483_647), capacity_limit: integerValue(form.capacity, '容量上限', 2_147_483_647),
    month_price: priceMinor(form.month, '月价格'), quarter_price: priceMinor(form.quarter, '季价格'),
    half_year_price: priceMinor(form.halfYear, '半年价格'), year_price: priceMinor(form.year, '年价格'),
    show: form.show, sell: form.sell, renew: form.renew,
    ...(form.forceUpdate ? { force_update: true } : {}),
  }
}

export async function savePlanForm(api: Pick<XboardAdminApi, 'savePlan'>, form: PlanForm, plan?: XboardPlan): Promise<void> {
  const patch = patchFor(form)
  // plan/save 在同一事务中保存基础字段、价格和销售状态，避免双请求部分成功。
  await api.savePlan(plan ? { ...patch, id: plan.id } : patch)
}
