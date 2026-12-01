import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

// 静态 / 行为源码断言：只读取源码做断言，不编译、不执行组件、不发起请求。
const read = (name) => readFileSync(new URL(`../src/${name}`, import.meta.url), 'utf8')
const plan = read('PlanPage.vue')
const order = read('OrderPage.vue')
const dashboard = read('DashboardPage.vue')
const css = read('commerce.css')

const PROPS = 'defineProps<{ route: string; locale: Locale; title: string; dark: boolean }>()'
const EMITS = 'defineEmits<{ expired: []; locale: [value: string]; theme: [] }>()'

test('commercial pages expose the same mount contract as DashboardPage', () => {
  for (const source of [plan, order, dashboard]) {
    assert.ok(source.includes(PROPS), `${source} 缺少与 Dashboard 一致的 props 契约`)
    assert.ok(source.includes(EMITS), `${source} 缺少与 Dashboard 一致的 emits 契约`)
  }
  for (const source of [plan, order]) {
    assert.ok(source.includes("import type { Locale } from './i18n'"))
  }
})

test('commercial pages read sessionStorage auth_data through @sevenboard/api', () => {
  for (const source of [plan, order]) {
    assert.ok(source.includes('@sevenboard/api'))
    assert.ok(source.includes('getAuthData: () => sessionStorage.getItem(\'auth_data\')'), '必须经 getAuthData 每次读取 sessionStorage.auth_data')
    assert.equal(source.includes('localStorage'), false, '商业页不读写 localStorage，只依赖会话内 auth_data')
    assert.ok(source.includes("error.code === 'AUTH_REQUIRED' || error.status === 401"), '鉴权失效判定存在')
    assert.ok(source.includes("emit('expired')"), '鉴权失效时通知主壳退出')
  }
})

test('commercial pages share commerce.css and keep Dashboard styling untouched', () => {
  for (const source of [plan, order]) {
    assert.ok(source.includes("import './commerce.css'"))
  }
  assert.ok(css.length > 200, 'commerce.css 不应为空')
})

test('PlanPage 支持列表与详情两个路由段', () => {
  assert.ok(plan.includes("const routeSegments = computed(() => props.route.split('/').filter(Boolean))"))
  assert.ok(plan.includes('const isDetail = computed(() => routeSegments.value.length > 1)'), '详情段判定存在')
  assert.ok(plan.includes('api.getPlans(requestedPlanId)'), '详情通过 api.getPlans(id) 读取')
  assert.ok(plan.includes('const data = await api.getPlans() as Plan[]'), '列表通过 api.getPlans() 读取')
  assert.match(plan, /window\.location\.hash = `#\/plan\/\$\{id\}`/)
  assert.ok(plan.includes("window.location.hash = '#/plan'"), '返回列表使用 hash 路由')
})

test('PlanPage 创建订单：防抖、优惠码随单提交、哈希跳转到订单详情', () => {
  assert.ok(plan.includes('if (creating.value) return'), '重复点击在函数入口直接拦截')
  assert.ok(plan.includes(':loading="creating"') && /:disabled="creating(?:\s*\|\|\s*!period)?"/.test(plan), '创建期间按钮加载并禁用，二次防抖')
  assert.ok(plan.includes('period: selectedPeriod'), '已选周期随订单提交')
  assert.ok(plan.includes('coupon_code: coupon_code || undefined'), '优惠码随创建订单一并提交后端校验')
  assert.ok(!plan.includes('validateCoupon') && !plan.includes('coupon/check'), 'SDK 无独立优惠码校验端点，页面不冒名发起单独校验')
  assert.ok(plan.includes('优惠码将在创建订单时随订单提交校验'))
  assert.match(plan, /window\.location\.hash = `#\/order\/\$\{tradeNo\}`/, '下单成功后进入 order/<trade_no> 详情')
})

test('PlanPage 具备加载 / 错误 / 空态', () => {
  assert.ok(plan.includes('NSkeleton') && plan.includes('<NSkeleton text :repeat'), '加载态骨架屏')
  assert.ok(plan.includes('NAlert') && plan.includes('重试'), '错误态含重试入口')
  assert.ok(plan.includes('NEmpty') && plan.includes('暂无在售套餐'), '空态提示')
})

test('OrderPage 状态文案与金额格式覆盖 0/1/2/3/4', () => {
  assert.ok(order.includes("{ 0: '待支付', 1: '支付确认中', 2: '已取消', 3: '已支付', 4: '已退款' }"), '五个状态文案齐全，不把 status 1 声称已支付')
  assert.ok(order.includes('(cents / 100).toFixed(2)'), '金额按整数分转元')
  assert.ok(order.includes('yuan(order.total_amount)'), '只显示订单金额')
})

test('OrderPage 仅在 status 0/1 轮询，约 1500ms，卸载清理', () => {
  assert.ok(order.includes('const POLL_INTERVAL_MS = 1500'), '轮询间隔 1500ms')
  assert.ok(order.includes('(status !== 0 && status !== 1)'), '轮询启动前先断言仅 0/1 才轮询')
  assert.ok(order.includes('window.setInterval'), '使用 window.setInterval 发起轮询')
  assert.ok(order.includes('api.checkOrder(requestedTradeNo)'), '轮询通过 checkOrder 读取状态')
  assert.ok(order.includes('pollBusy.value'), '轮询带 in-flight 防重叠')
  assert.ok(order.includes('window.clearInterval(pollTimer)'), 'stopPolling 清理定时器')
  assert.ok(order.includes('stopPolling()\n  disposed = true'), '卸载时先停止轮询再标记销毁')
  assert.ok(order.includes('watch(() => props.route'), '路由变化时停止轮询并重载')
})

test('OrderPage 待支付取消需确认', () => {
  assert.ok(order.includes("window.confirm('确认取消该订单？取消后无法恢复。')"), '取消订单先弹确认')
  assert.ok(order.includes('api.cancelOrder(requestedTradeNo)'), '确认后才调用 cancelOrder')
  assert.ok(order.includes('message.success(\'订单已取消\')'))
  assert.ok(order.includes('await loadOrder(true)'), '取消失败后恢复订单读取与轮询')
})

test('OrderPage 收银台：读取支付方式、仅向 http(s) 收银台跳转、不以 v-html 渲染支付指令', () => {
  assert.ok(order.includes('api.getPaymentMethods()'), '待支付订单读取支付方式')
  assert.ok(order.includes('api.checkout({ trade_no: requestedTradeNo'), '结账调用 checkout')
  assert.ok(order.includes('safeHref(result.data, true)'), '跳转地址先经 http(s) 白名单')
  assert.equal(order.includes('v-html'), false, '支付指令不以 HTML 渲染')
  assert.equal(order.includes('window.open'), false, '不打开新窗口')
  assert.equal(plan.includes('支付成功'), false, 'PlanPage 不声称支付成功')
})

test('入口未被删除：Dashboard 菜单仍登记 plan 与 order 两个业务入口', () => {
  assert.ok(dashboard.includes("key: 'order'"), '我的订单入口仍在')
  assert.ok(dashboard.includes("key: 'plan'"), '购买订阅入口仍在')
})