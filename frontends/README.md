# 7Board Frontends（独立前端）

> 日期：2026-10-15。本文档只描述 `frontends/` 现状与使用方式；页面级 UI 验收状态见 `docs/REBUILD_UI_PAGE_INVENTORY.md`，唯一状态账本为 `.Codex/project-ops/state.json`。

## 1. 现状与范围（先说清楚交付边界）

- **已有实现（但未 UI 验收）**：独立的 Vue3 + TS 用户端（npm workspaces 单仓库），当前有四个页面——三个公开页 `login`/`register`/`forgetpassword`（hash 路由 `#/login`、`#/register`、`#/forgetpassword`）与登录后 `#/dashboard`（本轮起为真实实现，见下）。实现已具备，但没有通过 `REBUILD_UI_ACCEPTANCE.md` 的 UI 验收，不得称为已过验收。第三轮（round03）修复集中在 `AuthPage.vue`/`style.css`：邀请链接 query 保留 `?` 及 `&`（只预填 `code`、锁定对应输入）、提交校验顺序与提示等级对齐上游（login 用 `loginRequired` warning，注册/重置用 email→password→confirm 顺序）、删除不属于上游的客户端格式/长度限制（如 8 位密码、6 位验证码格式提示；服务器侧校验不因前端改动而变化，非空/一致等基础校验保留）、Enter 提交范围限定在上游字段与模式、重置成功 500ms 后回跳登录并在卸载时清理 timer、注册/重置/发送拼接邮箱后缀、但提交/发送前按原始邮箱输入判空（suffix-only 不绕过空邮箱检查）。样式：浅色背景 `#f2f2f2`、邮箱后缀 `min-width:auto`、主色 `hover #316c72e3` / `pressed #2b4c59`。
- **dashboard（本轮起不再占位，仍不是完整首页）**：`#/dashboard` 已由占位边界改为真实登录后页（`DashboardPage.vue`）：经账户 SDK 读取订阅/账户/公告（`getDashboardSubscription`/`getUserInfo`/`getNotices`）、全导航布局（仪表盘/使用文档/财务/订阅/用户）、4 个捷径（查看教程/一键订阅/续费订阅/遇到问题）、订阅链接复制与二维码弹窗、服务端退出与会话竞态防护（单飞、session 替换/过期竞态）。但目标业务路由 `plan`/`order`/`ticket`/`profile`/`traffic`/`knowledge`/`invite`/`node` 仍未交付，点击仅提示"该业务页面尚未交付，当前不会发送业务请求"；客户端导入/协议选项只有入口与阻断提示。**不得称完整首页/全站**。
- **未交付**：
  - 登录后业务路由与客户端导入/协议对齐；管理端 React 尚不存在（本仓库没有 React workspace，也没有管理端业务路由）。
  - 浅色主题、8 语言全量、各交互状态、captcha、Telegram 授权、真实渠道均未完成；zhCN 首包其他语言明确未译（dashboard 非 zh-CN 显示"多语言尚未交付"警告）；公告为纯文本（`<pre>`），非 markdown 完整渲染。详情见 `docs/REBUILD_UI_PAGE_INVENTORY.md`。
- 独立实现：不搬运 XBoard 的 UI 产物（上游 `theme/Xboard` 仅作只读参照；内嵌的 `web/xboard/` 已移除），遵循 `docs/REBUILD_UI_ACCEPTANCE.md` 逐页一比一复刻纪律，不擅自设计改版。

## 2. 结构

```
frontends/
├── package.json          # workspace 根（sevenboard-frontends）
├── package-lock.json
├── user/                 # @sevenboard/user — Vue3 用户端（vite + naive-ui）
│   └── src/
│       ├── main.ts       # 入口
│       ├── App.vue       # hash 路由、深/浅色、locale、登录后 dashboard 切换（html lang 固定 zh-CN）
│       ├── DashboardPage.vue # 登录后外壳：导航/订阅/公告/捷径/复制/二维码/退出/会话竞态
│       ├── PlanPage.vue # 套餐列表/详情、周期、优惠码校验、订单创建
│       ├── OrderPage.vue # 订单列表/详情、轮询、取消与支付隔离阻断
│       ├── commerce.css # 套餐/订单页面共享样式
│       ├── dashboard.css # dashboard 布局样式
│       ├── AuthPage.vue  # login/register/forgetpassword 单卡片复用
│       ├── i18n.ts       # 8 语言文案表（31 项固定上游字典提取；login/loginRequired 保持原文回退）
│       ├── env.d.ts      # window.settings / window.routerBase 声明
│       └── style.css
└── packages/
    └── api/              # @sevenboard/api — 仅源码的账户 SDK（exports ./src/index.ts）
        └── src/index.ts  # 23 方法客户端（账户、dashboard、套餐/订单/优惠码/checkout；供 workspace 直接导入 TS 源码）
```

## 3. 账户 SDK（`packages/api/src/index.ts`）

公开 5 + 鉴权 5 + dashboard 读取 4 + commerce 9 账户 API 客户端（共 23 方法；commerce 与后端 `src/native_app.rs` / `src/native/{xboard_plans,xboard_orders,xboard_coupon}.rs` 对齐），仅使用 JS 标准 API（fetch / AbortController / TextDecoder），支持注入 `fetchImpl` 供测试；不打印秘密、不写 localStorage、不改变导航、无副作用。

公开 5 方法（无头请求：绝不附带 `Authorization` 头，也不调用 `getAuthData`）：

| 方法 | 路径 | 返回 |
|---|---|---|
| GET | `/api/v1/guest/comm/config` | `GuestConfig` |
| POST | `/api/v1/passport/auth/login` | `AuthSession`（token / auth_data / is_admin） |
| POST | `/api/v1/passport/auth/register` | `AuthSession` |
| POST | `/api/v1/passport/auth/forget` | `true` |
| POST | `/api/v1/passport/comm/sendEmailVerify` | `true` |

鉴权 5 方法（每次请求经 `getAuthData` 读取一次完整 Bearer 值；`DashboardPage.vue` 已接入）：

| 方法 | 路径 | 返回 |
|---|---|---|
| GET | `/api/v1/user/info` | passport 成功信封 → `UserInfo`（显式挑选字段） |
| GET | `/api/v1/auth/me` | 裸 JSON → `AccountSummary`（不透传 metadata） |
| GET | `/api/v1/user/subscription/link` | 裸 JSON → `SubscriptionLink`（token / subscription_url） |
| GET | `/api/v1/user/stat/getTrafficLog` | passport 成功信封 → `TrafficLogEntry[]`（按日明细） |
| POST | `/api/v1/auth/logout` | 裸 JSON `{ revoked: true }` → `true` |

commerce 9 方法（均鉴权；交易成功信封与 checkout 裸 JSON 不混用）：

| 方法 | 路径 | 返回 |
|---|---|---|
| `getPlans` | GET `/api/v1/user/plan/fetch` | 计划数组或单个计划（`?id=`） |
| `createOrder` | POST `/api/v1/user/order/save` | `trade_no` 字符串；幂等键仅发 `idempotency-key` 头 |
| `getOrders` / `getOrderDetail` | GET `/api/v1/user/order/fetch` / `detail` | 订单数组 / 单订单 |
| `cancelOrder` / `checkOrder` | POST `cancel` / GET `check` | `true` / 0..4 状态整数 |
| `getPaymentMethods` | GET `/api/v1/user/order/getPaymentMethod` | 支付方式数组（页面当前不调用） |
| `checkCoupon` | POST `/api/v1/user/coupon/check` | 显式挑选优惠券对象 |
| `checkout` | POST `/api/v1/user/order/checkout` | 裸 `{type,data}`；SDK 不外联、不跳转 |

`PlanPage.vue` 与 `OrderPage.vue` 已接入 `DashboardPage` 登录后外壳，支持 `/plan`、`/plan/:id`、`/order`、`/order/:trade_no`；优惠码可独立校验，创建订单会再次随单提交。订单 status 0/1 使用 1500ms 轮询，待支付取消需要确认。真实支付入口保留为隔离阻断：页面不读取支付方式、不调用 checkout、不打开外部 URL、不声称支付成功。

dashboard 读取 4 方法（**本轮新增**，均经 `getAuthData`；页面目前使用 `getDashboardSubscription`、`getNotices`，并结合既有 `getUserInfo` 读取）：

| 方法 | 路径 | 返回 |
|---|---|---|
| `getDashboardSubscription` | GET `/api/v1/user/getSubscribe` | 信封解包 → `DashboardSubscription`（显式挑选字段，plan 只取 name，无 metadata） |
| `getDashboardStat` | GET `/api/v1/user/getStat` | 信封 → `[待支付订单数, 未关闭工单数, 邀请用户数]` |
| `getNotices` | GET `/api/v1/user/notice/fetch` | 裸 JSON → `NoticeList`（`data: Notice[]` / `total`，content 保持纯字符串数据） |
| `getServers` | GET `/api/v1/user/server/fetch` | 信封数组 → `DashboardServer[]`（九字段，无 protocol 策略/host/password） |

- 信封形态：`/user/info`、`/user/stat/getTrafficLog` 走成功信封，`/auth/me`、`/user/subscription/link`、`/auth/logout` 返回裸 JSON。
- 登录 `AuthSession`：`token` 是订阅凭据，`auth_data`（形如 `"Bearer <token>"`）是会话。鉴权方法每次请求经 `AccountApiOptions.getAuthData` **读取一次完整 `Authorization` 值**（每次重读、不缓存、不写 storage、无导航副作用）：缺失或返回 null → `AUTH_REQUIRED`（发请求前失败）、值不含法 → `INVALID_AUTH_DATA`、回调抛异常固定映射为 `INVALID_AUTH_DATA`（不暴露原异常）。
- 失败按 `AccountApiError`（code / status）抛出：业务错误消息短截断并脱敏；鉴权错误连完整 `Authorization` 头及其 token 一并脱敏，只保留 status，不暴露错误体/error 字段。
- 默认 `baseUrl="/api/v1"`、单请求超时 12s、响应体上限 1 MiB、`credentials: "same-origin"`、`cache: "no-store"`、不自动重试。
- `DashboardPage.vue` 实际接入 `getDashboardSubscription`、`getUserInfo`、`getNotices`、`logout`；`PlanPage.vue` / `OrderPage.vue` 实际接入套餐、优惠码、订单保存/读取/取消/状态检查，支付相关调用仍保持隔离阻断。未交付路由仍包括 `ticket`/`profile`/`traffic`/`knowledge`/`invite`/`node`，客户端导入/协议选项仅入口+阻断，不得视为完整首页/全站。
- 单元测试：`packages/api/tests/{account,hardening,authenticated,dashboard,commerce}.test.ts`（node:test，无外部框架）；本轮 commerce 17 项，用户端 commerce 静态回归 11 项。

## 4. 环境与脚本

- **Node >= 22.12**（workspace 根 `engines.node` 声明）。首次进入目录执行 `npm ci`（根锁文件）。
- 根脚本（在 `frontends/` 下执行）：
  - `npm run dev:user` — 起 Vite 开发服务器（`127.0.0.1`，默认端口 5173）。
  - `npm run build:user` — `vue-tsc --noEmit && vite build`，产物在 `user/dist/`。
  - `npm run typecheck` — `vue-tsc --noEmit`（用户端严格类型检查）。
  - `npm run test:api` — `node --experimental-strip-types --test packages/api/tests/*.test.ts`（账户 SDK 测试，无构建步骤）。
  - `npm run test:user` — `node --test user/tests/*.test.mjs`：40 项真实源码回归（公开页、dashboard/会话和 commerce 页面静态/生命周期边界）；不代替浏览器测试。
- 第三轮（round03）最终在锁文件干净安装 72 个包后：**user 21 项、SDK 20 项、ui-matrix fixture 7 项全部通过**；`vue-tsc` 严格类型检查与生产构建 exit 0。最终日志：`.Codex/project-ops/rebuild-ui-round03-full-{user,api,build}.log`（full 一轮；安装日志为 `rebuild-ui-round03-install.log`，72 包）与 `rebuild-ui-round03-fixture-green.log`（fixture 7 项 OK）；主 Agent clean install 复验日志为 `rebuild-ui-round03-clean-{install,user,api,build,fixture}.log`（install 72 包 / user 21 / api 20 / fixture 7 OK / build exit 0，JS 507.21 kB）。生产构建仍有 **507.21 kB** chunk 体积警告，未提高阈值掩盖警告；不以跨轮计数相加。
- 当前 `rebuild-account-read-security-green`（账户只读/鉴权轮，独立于第三轮；不以跨轮计数相加）：锁文件干净安装后 **SDK 39 项、user 21 项全部通过**（SDK 自第三轮 20 项新增鉴权/账户只读测试 19 项，即 authenticated 新增 19；user 维持 21 项）；`vue-tsc` 严格类型检查与生产构建 exit 0。生产构建仍有 **512.07 kB** chunk 体积警告（`dist/assets/index-DBqkWUet.js`，gzip 152.90 kB），未提高阈值掩盖警告。精确日志：`.Codex/project-ops/rebuild-account-read-security-green-{api,user,build}.log`（api 39/39、user 21/21 通过，build exit 0）。
- 当前 `rebuild-dashboard-final`（dashboard 轮，独立于第三轮与账户只读轮；不以跨轮计数相加）：SDK 由 10 方法增至 **14 方法**（新增 4 个 dashboard 读取方法），dashboard 相关测试 **11 项**；锁文件干净安装后 **API 51 项、user 29 项全部通过**（user 自账户轮 21 项新增 dashboard/会话 8 项）；`vue-tsc` 严格类型检查与生产构建 exit 0。生产构建仍有 **640.03 kB** chunk 体积警告（`dist/assets/index-BcUfw2a2.js`，gzip 185.01 kB），未提高阈值掩盖警告。精确日志：`.Codex/project-ops/rebuild-dashboard-final-{api,user,build,fixture}.log`（api 51/51、user 29/29、fixture 7 OK、build exit 0）。
- 用户端依赖：Vue 3.5.44、naive-ui 2.45.3、@vicons/ionicons5 0.13.0、@vicons/carbon 0.13.0、Vite 8.3.4、vue-tsc 3.3.13、TypeScript 6.0.3（根显式固定）。主按钮使用 Carbon `Login`，语言按钮保留 Ionicons `GlobeOutline`。来源与许可范围见 `THIRD_PARTY_NOTICES.md`，这不是全部 npm 依赖的许可审计。

## 5. 开发环境变量

- `VITE_API_PROXY`：设置后 Vite dev server 把 `/api` 代理到该目标（`changeOrigin: true`），见 `user/vite.config.ts`。注意 `loadEnv` 的 `process.cwd()` 在 npm workspace 脚本下是 `user/`，因此 **`frontends/.env` 不会生效**，应放在 `frontends/user/.env` 或直接由 shell 环境传入。
- `VITE_API_BASE_URL`：覆盖 SDK 的 `baseUrl`。未设置时 SDK 基址为 `${window.routerBase || '/'}/api/v1`（去尾部 `/` 后拼接），见 `AuthPage.vue`。实际按 `import.meta.env.VITE_API_BASE_URL || …` 取值。
- `.env*` 已被各层 gitignore；本地开发把代理/基址放在 `frontends/user/.env`（或 shell 环境变量），不提交。

## 6. 运行期注入点

- `window.settings`（可选）：`title`、`description`、`logo`、`background_url`、`theme`，由服务端模板注入；缺失时用默认值 `Xboard`。
- `window.routerBase`（可选）：静态资源/SDK 基址前缀。

## 7. 本机验收 fixture（不连接真实面板）

两个 Python fixture 都只绑定 `127.0.0.1`、只用标准库，用 `uv run python` 启动。含义要精确：**fixture 服务器不主动连接真实面板/账号/邮箱/秘密配置**，不代表浏览器渲染页面时完全无外联（页面 CSP 允许访问公共图标源 `api.iconify.design`、`api.simplesvg.com` 等）。

- `tools/acceptance/ui_reference_server.py` — 只读的 XBoard 上游视觉参照（服务固定参考 checkout `xboard-reference-r35` 的 `theme/Xboard`，固定 commit `4f48e61a2cbc6db5338872b6bdb45ef954ec1256` 的本地副本）。路由行为精确如下：`GET /api/v1/guest/comm/config` 返回 **200** 模拟成功；**其余 `GET /api/*` 一律 401**；**业务 `POST` 一律 405**（不读取、不记录、不转发任何提交）；可选 `--terms` 时 `tos_url` 改为同源 `/fixture-terms`（条款页不实际打开、无外联）；仅本机控制端点 `POST /__fixture_stop` 用于关闭服务器。`uv run python tools/acceptance/ui_reference_server.py --port 0`
- `tools/acceptance/ui_account_fixture.py` — 7Board 公开账户 API 的环回 mock（上面公开 5 端点，成功/失败信封一致；`--port 0` 随机端口，`/__fixture_stats` 仅返回计次、`/__fixture_stop` 关停；只接受 `@example.test` 虚构邮箱，`reject@example.test` 恒 422；同样支持 `--terms`：`tos_url=/fixture-terms`，同源且不打开条款页/不外联）。`uv run python tools/acceptance/ui_account_fixture.py --port 0`
- `tools/acceptance/ui_commerce_fixture.py` — 交易隔离夹具，只绑定 `127.0.0.1`，覆盖计划、优惠码、幂等建单、订单详情/状态/取消、支付方式形状和 checkout 阻断；CORS 只允许 `http://127.0.0.1:<port>`，不保存 body、query、Authorization 或幂等键。`uv run python -m unittest tools/acceptance/test_ui_commerce.py -v`
- `tools/acceptance/ui_matrix_server.py` — **第三轮新增**的同一脚本双侧矩阵 fixture（`--side reference|candidate`）：单开关切换上游只读参照或 7Board 候选构建（`frontends/user/dist/index.html` 与 `dist/assets/*`，仅 JS/CSS/HTML、拒绝符号链接、不做目录列表），两服务套接字/guest-config 开关**同条件**。开关：`--port`、`--color-scheme light|dark`、`--email-verify`、`--invite-force`、`--suffixes`（仅接受虚构域 `example.test`/`alt.example.test`，拒任意网络地址）、`--terms`（同源 `/fixture-terms`）。**浅色注入边界**：`--color-scheme` 只在服务出的 HTML head 插入一个独立 `<script>`，仅覆盖独立 `(prefers-color-scheme: light|dark)` 查询——不是系统浅色验证、不模拟系统动态 `change`；复合/否定媒体查询与原生 matchMedia 一律不动。reference 侧保持只读（业务 POST 405）；candidate 侧服务 dist + 账户 mock。`test_ui_matrix.py` 7 项回归覆盖媒体语义/注入位置/路径边界/**reference 真实 junction 拒绝**（仅 reference 侧用真实 `mklink /J` 验证，candidate 边界用临时目录模拟，不夸大为两侧都测真实 junction）/stop 抗写失败/信封与统计。

开发时把 `VITE_API_PROXY` 指向账户 fixture 即可在不触达后端的情况下核对公开页交互。加 `--terms` 可观察注册页同源条款复选框；该条件与六张历史截图（`tos_url=null`）不同，属本轮单独观察（见 `docs/REBUILD_UI_PAGE_INVENTORY.md` 第 2、6 节）。

## 8. 生产形态（既定方向，尚未落地）

- 用户端为纯静态 SPA，**hash 路由**（`#/login` 等），无需服务端路由重写。
- `/api` 由生产反代转发到 7Board 后端。现场 nginx 配置（不在仓库内）已把 `/` 反代到本机后端（`127.0.0.1:18120`），但 **frontends 尚未接入任何 deploy 配置/静态托管**；接入是后续工作包的职责。
- `#/dashboard` 已由占位改为真实登录后页，但目标业务路由、客户端导入/协议选项与管理端完成前不得宣称完整首页/全站完成。

## 9. 相关文档

- `docs/REBUILD_UI_ACCEPTANCE.md` — UI 一比一复刻验收门禁（PASS 前置条件）。
- `docs/REBUILD_UI_PAGE_INVENTORY.md` — 三公开页截图与状态（REVIEW，不给 UI PASS）。
- `docs/XBOARD_THEME_NOTICE.md` — 用户主题资产来源/许可/哈希；管理端资产许可未知（BLOCKED）。
- `docs/REBUILD_MASTER_PLAN.md` 批次 3 — 独立前端与 Rust 全业务的计划与未完成口径。
