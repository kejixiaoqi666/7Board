# XBoard 用户主题资产说明 (WP-THEME-ASSETS-1)

> 2026-12-01 更新：官方 XBoard 用户主题已从产品中移除（`web/xboard/`、CSP 派生 bundle、图标子集及相关路由都已删除），默认且唯一的内置用户主题是 ez-theme（见第 9 节）。第 1–8 节保留为历史记录，描述的是移除前的状态。

本文说明 7Board 复用 Xboard 官方**用户端主题**资产的来源、许可、哈希与边界。仅涉及静态用户主题资产，不涉及托管代码、路由或管理端。

## 1. 范围与结论

- 状态：DONE。上游根 `LICENSE` 为 MIT（permissive），用户端主题可合法再分发，条件为保留版权与许可声明。
- 固定来源：`xboard-reference-r35`，commit `4f48e61a2cbc6db5338872b6bdb45ef954ec1256`（读取时工作区干净）。
- 落地位置：`web/xboard/`（`assets/umi.js`、`assets/images/background.svg`、`LICENSE`、`NOTICE.md`）。
- 权威清单：`tools/contracts/theme_asset_manifest.json`（含源 commit、每个相对 path/size/sha256）。
- 未做：未修改 bundle（逐字节 `cmp` 校验一致）；未改路由/Cargo/src/账本；未做浏览器验收。

## 2. 为什么是最少资产集

对 minified bundle 用脚本匹配静态资源路径（未将 bundle 载入模型上下文）：

- bundle 内唯一磁盘静态引用为 `/images/background.svg`（相对 `window.settings.assets_path` 解析）。
- 多语言 `./lang/*.json|js` 解析为内联 promise（`Promise.resolve().then(() => module)`），未发现 `import()` / `new URL()` / 预加载 chunk URL，无需额外 lang 文件。
- 无 `.css`、字体（woff/ttf/otf/eot）或其它图片 URL 被产出；其余 `url(...)` 来自运行时配置（`background_url`、`img_url`）或内联 `data:` URI。
- 运行时脚本中引用的 recaptcha/telegram/cloudflare 为第三方 CDN，非随包资产。

因此随包最小集为 `assets/umi.js` + `assets/images/background.svg`。

## 3. 已复制资产（原样，逐字节一致）

| 相对路径（web/xboard 下） | 源相对路径 | 字节 | sha256 |
|---|---|---|---|
| `assets/umi.js` | `theme/Xboard/assets/umi.js` | 1420665 | `0cd89b2dd490ac02752ec759e812fdc96dac650d5ddba80a35d23c02b0db7155` |
| `assets/images/background.svg` | `theme/Xboard/assets/images/background.svg` | 1563 | `e4ad0c10f5d50b8264d02afcb1f6f7786e09b514b688fdb73c63303c66ee6796` |
| `LICENSE` | `LICENSE` | 1086 | `1e8dcaad691abd5415fd5a134911b6482fcaa3ec2591a9e81e2d8b8b57a80855` |

## 4. 检查过但未复制

| 源相对路径 | 字节 | sha256 | 原因 |
|---|---|---|---|
| `theme/Xboard/dashboard.blade.php` | 980 | `c9e4bf4ed00e19928c8e7ef6fa2b8512a5dec970c8a316d3d47ccc560a9934be` | Laravel 服务端模板，注入 `window.settings` 并加载 bundle；属托管/集成，应由 Rust 重新实现，非静态资产 |
| `theme/Xboard/config.json` | 815 | `8bb481d13c3816701b68e1bb56f1f9e0a6d5f212caba47a08f52ef7b9a15314b` | 后端主题描述符（主题列表 + `theme_color`/`background_url`/`custom_html` 选项），非静态 web 资产 |
| `theme/Xboard/index.html` | 342 | `1cbb599f02b2b4e5da7fc88ec31930b29789c570fcf75953bce2ca2d152a7aa4` | 独立开发/预览入口，非后端托管主题的一部分 |
| `theme/Xboard/env.js` | 395 | `3c582ed039d73965e8a39624d80bed4e5a00056b8f767f4e58bc37207fb0de11` | 本地 `window.settings` 覆盖，仅配合独立入口 |
| `theme/Xboard/env.example.js` | 410 | `b13a1a4cdb5fc11dcbc484268accfabe333ef32f0d53607ba958e939c27ed26f` | 示例文件，非运行时资产 |

## 5. 许可判定

- 上游根 `LICENSE` 为 MIT License，`Copyright (c) 2019 Tokumeikoi`。
- MIT 明确授予使用、复制、修改、发布、分发、再许可、销售的权利，义务为保留版权与许可声明。
- 已保留：`web/xboard/LICENSE`（原样）+ `web/xboard/NOTICE.md`（来源与保留声明）。
- 结论：用户端主题公共分发**允许**（VERIFIED，依据固定 commit 的 LICENSE 原文）。

## 6. 用户主题 vs 私有管理端（明确边界）

- 用户主题：`theme/Xboard` → `web/xboard`，MIT，可分发。
- 私有管理端：参考仓库 `public/assets/admin/**`（Xboard 管理端 dist）是独立目录；固定 commit 处为空（0 文件），其再分发许可上游 LICENSE **未声明**。
- 因此：**禁止复制管理端资产**。本工作包未读取/复制/再分发任何管理端资产；管理端许可问题保持 BLOCKED，不得据此推断允许公共分发。

## 7. CSP 安全派生适配

Linux 真实浏览器暴露了原 bundle 的 vue-i18n `new Function` 与严格 CSP 的冲突。原 `umi.js` 和上表源哈希保持不变；`tools/theme/build_csp_theme.mjs` 生成 `web/xboard/assets/umi.csp.js`，仅将消息编译改为 bundle 已有的官方 AST 解释路径。所有其它字节必须保持一致；输入哈希、唯一锚点、输出哈希与生成器哈希由 `tools/contracts/theme_csp_manifest.json` 固定。

Rust 托管使用派生 bundle，CSP 不添加 `unsafe-eval`。结构测试、真实浏览器流程和整体 XBoard 功能验收分别记证据，不能相互替代。MIT 版权及 LICENSE 同时覆盖原始和派生资产。

## 8. 边界与后续

- 本工作包只准备资产与可复核许可/哈希，不写托管代码；后端渲染 `dashboard.blade.php` 等价 HTML、静态路由与缓存策略为后续工作包。
- 主题运行接口读取的 `window.settings` 键（`title`、`description`、`assets_path`、`theme.color`、`background_url`、`logo`、`version`、`i18n`、`custom_html`）见 `dashboard.blade.php` 与 `config.json`（见第 4 节哈希）。


## 9. ez-theme 主包、归属及许可边界（步骤2 / 步骤3，2026-11-26）

以下只针对用户提供的 ez-theme，**不覆盖、更不撤销第1—8节官方 Xboard MIT 声明**。

- 唯一输入为本地主包 `ez-theme-1.0.0.zip`，2,109,493 字节，SHA-256 `506f2db14cac47544df2560d4f44bc9664d2cd294e26567644d9c089cdf470bb`。未使用其它 ZIP、私有配置或管理端资产，未联网取件。
- 用户于 **2026-11-25 声明 ez-theme 归属用户**。这是用户提供的归属声明，不等于独立第三方权利核验。主包无 LICENSE 文件，不能自动套用官方 Xboard 的 MIT。
- 7Board 的 **MPL-2.0 分发适用性及 ez-theme 的再分发授权仍待定**。本地集成/安全派生不构成公共发布许可；不得据此自我放行分发。bundle 中第三方库的既有版权/许可字符串保持。
- `web/ez-theme/` 对应主包 **99个文件**：51 JS、30 CSS、14 static/img、2 images、config.json、dashboard.blade.php。步骤3新增其余96个文件；81个和主包逐字节一致、15个作下述限定补丁、3个保持步骤2既定派生字节。未改文件名/hash后缀，也未整体格式化或重序列化 bundle。
- 主包 `config.json` 只是主题描述符（name/description/version/images/configs），不是运行时配置。`dashboard.blade.php` 保留原包参考字节，不是可直接执行的 Rust 模板；它的固定 base、脚本路径、标题、版本及字体行为由后端等价入口负责。

### 9.1 步骤2四处安全派生（本步骤保留路径和输出字节）

权威清单仍为 `tools/contracts/ez_csp_manifest.json`，原ZIP字节偏移从0开始。三个文件路径原样保留，未写入重构版 bundle。

| 文件（web/ez-theme下） | 原包偏移 | 限定差异 | 固定输出 SHA-256 |
|---|---:|---|---|
| static/js/5678.db485585.js | 532485 | registerMap字符串只用JSON.parse，删除动态Function fallback | bce573dd3f140037150cae74eb2eccd13edd5fa92c7a5cb04ba48e1fdfeac82b |
| static/js/6432.db485585.js | 222386 | vue-i18n改用既有官方JIT AST解释路径；保留缓存/错误与编译器接线 | f4ec89fb2344ccd8dc21d1e37a4fb0e31c01d1f394fd8a2ae7a6aff8248697c6 |
| static/js/6432.db485585.js | 315064 | 仅删除Node条件分支59字节动态require fallback（只支持现代浏览器） | 同上 |
| static/js/index.db485585.js | 2813 | 显式globalThis/self/window，不再动态Function找全局对象 | 6290efe89e30111816a2213124da4a707ac7e3f136ccb36f63d71f296289349a |

### 9.2 配置优先级、真正消费者及后端固定契约

1. index先加载chunk 4642、执行模块34642，`window.EZ_CONFIG`被配置对象s重置；再按 `t.config || t.default || t` 赋值，然后加载6432/6882。仅提前注入EZ_CONFIG会被覆盖；ez bundle**不读window.settings**。6882模块80394读取EZ_CONFIG并合并其默认对象，API中间件优先级高于API_CONFIG，静态数组优先于auto；请求拦截器每次调用getApiBaseUrl重设Axios baseURL。
2. 因此4642仅合入预先注入的 `window.__EZ_THEME_BRIDGE__={title,description,logo,version,theme_color}`，并修改同一个s后再赋EZ_CONFIG。**不接受任意对象合并、API_CONFIG、API_BASE_URLS、middleware、静态基址或原包配置对象覆盖**。
3. 映射为title→SITE_CONFIG.siteName、description→siteDescription、logo→SITE_CONFIG.logo（所有实际logo src、错误fallback及预加载消费者一起读取；缺省`/theme/ez-theme/images/logo.png`）、version→SITE_CONFIG.version、theme_color→DEFAULT_CONFIG.primaryColor。只读取字符串；logo仅允许以单个`/`开头、无反斜杠/空白/控制字符的同源绝对路径；theme_color只接受`#RRGGBB`。title/description是文本，不注入HTML。version是公开元数据；入口可视版本角标由后端渲染，不把原模板v0.3.8误当桥接消费者。
4. Webpack publicPath `r.p=""`，JS/CSS动态chunk及编译图片路径是相对路径。后端入口须有固定 `<base href="/theme/ez-theme/">`；API根固定`/api/v1`，不能误相对到theme路径。不得新增全站`/images`别名。后端应以安全JSON序列化在defer脚本前注入五字段，并继续维持严格CSP及闭集资产路径。
5. 无本地既有端点证据的附属能力不造代理、不编造可用路径：geo跳过网络并返回country:null/unavailable；工单IP返回`--`和空location/unavailable；两类图床上传流程明确拒绝；微信二维码明确提示不可用并保留已有复制邀请链接。没有给订阅URL/工单图片/邀请URL增添第三方数据通道，也没有伪造IP/国家或二维码成功结果。

### 9.3 同源映射与不可用策略

| 原包引用/行为 | 最终路径或行为 | 证据/边界 |
|---|---|---|
| https://panel.example.com/api/v1 | `/api/v1` | 4642 API_CONFIG.staticBaseUrl唯一元素；无外站fallback |
| https://www.loliapi.com/acg | `/theme/ez-theme/images/background.jpg` | 随主包背景，split布局条件读取 |
| /images/logo.png、./images/logo.png | 本主题默认logo；可用桥接同源logo | 6882/1488/1742/2999/3016/4376/5034/9197/965的实际消费者 |
| api.country.is | 1488/8062 Promise.resolve不可用，不发请求 | 不依赖虚构geo端点 |
| myip.ipip.net/json | 6882可选IP Promise.resolve不可用 | 不经过会携带Authorization的Axios外站请求 |
| api.imgbb.com/1/upload | 2067/4197清空旧基址，4个上传请求位置明确Promise.reject | UI原isImageHosting:false不变；不嵌入任何图床密钥 |
| api.qrserver.com/v1/create-qr-code | 9206微信分享提示QR不可用、用Copy Link | 删除该分支document.write与外站URL拼接；其余导航按钮原样 |
| Google/Cloudflare siteverify | 4642/6882 verifyUrl空串 | 原包只赋状态未实际请求；不造本地验证服务，不绕过captcha |
| theajack.github.io/disable-devtool/404.html?h= | `/theme/ez-theme/?devtools=` | 保留原detector流程，仅阻止条件跳转携站点host去外站 |

captcha SDK与Crisp等外部SDK**保留原外链条件引用，由现有CSP阻止**，没有映射成不存在的本地vendor目录，也没有增加CSP白名单。若后端要求外部captcha，严格CSP下相应注册/重置流程可能无法完成；不得宣称本地验证已实现。

### 9.4 原包配置字段的安全使用边界

- PANEL_TYPE保留QiqiyunTheme；API_CONFIG仅固定同源`/api/v1`。API_MIDDLEWARE_ENABLED=false、URL/KEY空，不启用加密中间件或公开浏览器密钥。AUTHORIZED_DOMAINS是原包测试域，enableFrontendDomainCheck=false，不作为服务端授权。
- CUSTOM_HEADERS.enabled=false；headers不得注入Authorization、cookie或秘密。CUSTOMER_SERVICE_CONFIG.enabled=false、customHtml空；不得把任意HTML/远端脚本或Crisp凭据送入桥接。MORE_PAGE_CONFIG.enableCustomCards=false，原GitHub/Telegram示例不是已配置服务。
- TICKET_CONFIG.isImageHosting=false且imgbbApiKey空；真正上传流程也拒绝，不能通过打开配置把图片发第三方。includeUserInfoInTicket原值保留，但IP地理信息不可用且不发外部查询。
- SITE_CONFIG、DEFAULT_CONFIG、AUTH_CONFIG、AUTH_LAYOUT_CONFIG、SHOP_CONFIG、ORDER_CONFIG、DASHBOARD_CONFIG、CLIENT_CONFIG、PROFILE_CONFIG、SECURITY_CONFIG、CAPTCHA_CONFIG、PAYMENT_CONFIG、WALLET_CONFIG、INVITE_CONFIG、BROWSER_RESTRICT_CONFIG、TICKET_CONFIG、TRAFFICLOG_CONFIG、NODES_CONFIG、CUSTOMER_SERVICE_CONFIG、NAVIGATION_CONFIG、MORE_PAGE_CONFIG除下表补丁外保留原值。弹窗content/customLandingPage/customHtml/svgIcon等可能进入HTML上下文，**不允许服务端未审查的任意配置覆盖**。
- CLIENT_CONFIG.clientLinks仍含xxx占位导航，不等于可用下载地址；运行时/client/app/getVersion可返回真实下载URL，属于后端配置输入，须自行验证。INVITE_CONFIG.linkMode=auto，example.com是未启用customDomain；原支付URL、Telegram链接、知识库/公告/Markdown/图片链接来自API或用户内容，属于动态输入，不是固定外站清单所能穷尽；后端须限制安全协议/可信业务域。
- 8062的clash/stash/surge/surfboard/quantumult-x/shadowrocket/v2rayng/sing-box/hiddify/loon导入协议是**本机客户端导航**，包含用户订阅地址，未改成HTTP远端转换服务。不得在日志、第三方QR/代理/分析服务中输出订阅地址。

### 9.5 完整步骤3差异清单

每个文件的源/目标大小和SHA-256、替换规则/次数/源锚点偏移见本地 `.git/ez-b3/assets-manifest.json`。以下为全部15个改动文件；其它81个主包文件逐字节一致。对派生后新增锚点，其source_byte_offsets为空，以前序规则和精确before/after复核；未借格式化改动其它字节。

| 文件（web/ez-theme下） | 补丁类别 | 输出字节 | 输出SHA-256 |
|---|---|---:|---|
| static/js/1488.db485585.js | bridge-logo-consumer, optional-geo-no-network, theme-local-logo-default | 10854 | 63aefbcdbc2efd7c63b6480153a0751868cfffdcc786e1cf99db5a1ace316d9e |
| static/js/1742.db485585.js | bridge-logo-consumer, theme-local-logo-default | 29223 | 8dde10220655d1902da24839b6ed29e497920d10c194b95c3c461f429535d7e2 |
| static/js/2067.db485585.js | image-hosting-explicit-reject, image-hosting-unavailable-base | 29111 | d7766a15be4d2b18dad1cdf87afb02d941c96842822eb54d30cddba63f53b990 |
| static/js/2999.db485585.js | bridge-logo-consumer, theme-local-logo-default | 22931 | a87156b4447da9088b17ec4cf71e26700f4821772cec42c47b927fa3f82c6f47 |
| static/js/3016.db485585.js | bridge-logo-consumer, theme-local-logo-default | 20324 | f9bb7b65e8b50c35880d75700119e34ee3f0460a6f1e56fc4011bea6becfa05b |
| static/js/4197.db485585.js | image-hosting-explicit-reject, image-hosting-unavailable-base | 33325 | 4db7d12c595a7baf91a0b3b8f1a2ce72c431acad4db9ab1ebb7c74fec7addce7 |
| static/js/4376.db485585.js | bridge-logo-consumer, theme-local-logo-default | 4687 | 42ee0954a46b6adcb2c8a93d7982a92282c4c4ab72122d6f665d8ab4ca9e900f |
| static/js/4642.db485585.js | bundled-background, fixed-public-bridge-allowlist, panel-api-same-origin, unused-browser-verification-url-disabled | 8444 | 375e83b91f22371147cf926e383f32b2035307589ef6246e1b5473ee33f56760 |
| static/js/5034.db485585.js | bridge-logo-consumer, theme-local-logo-default | 7632 | 7fc7b3a86f882c9c446870c90ac48c63902a00e0b2fd290c57f801b194d85e8f |
| static/js/6882.db485585.js | bridge-logo-consumer, optional-ip-no-network, theme-local-logo-default, unused-browser-verification-url-disabled | 108954 | 2847f366739124fd332bf463d939fd33c0605cf2d3ead0adfa9afa6d6061fe1a |
| static/js/8062.db485585.js | optional-geo-no-network | 122981 | 919d49fc7de821d6f7cee304d8e303d4becf7c41d0454143443389bdb11cbbd2 |
| static/js/9197.db485585.js | bridge-logo-consumer, theme-local-logo-default | 31441 | c350b7d558002210061357e891be1ad97133b7fc61963d3801aa1dff2a6300ba |
| static/js/9206.db485585.js | qr-unavailable-no-network-no-document-write | 44896 | e2e6acf24a32af19ee54abcdbbb32bf7291a1978b6d732a7a7a944fe2a9dfe75 |
| static/js/965.db485585.js | bridge-logo-consumer, theme-local-logo-default | 13257 | ff242cc152567c335ffd7c841455f19c25e3b4a7c436455b9a140885707cbfea |
| static/js/chunk-vendors.db485585.js | devtool-navigation-same-origin | 69556 | 5b01dfbd6a0be3087b577e68ee5871964d47e1fb7cba84b4310c2f6d4f92fef0 |

### 9.6 全部可识别固定外部引用（最终输出）

本表按URL去重；精确文件、次数、0起始字节偏移、原包/最终阶段分别见本地 `.git/ez-b3/external-references.json`。字符串扫描不等于浏览器网络证明；协议相对正则、data图片、SVG path不是URL，命名空间不产生网络请求。实际运行时用户/API返回链接另见9.4。

| 分类 | 固定引用 | 文件（缩写去掉.db485585.js） |
|---|---|---|
| conditional-devtools-static-fixed-step2 | `https://vuejs.org/images/icons/favicon-96x96.png` | 6432 |
| conditional-external-captcha-sdk | `https://challenges.cloudflare.com/turnstile/v0/api.js?onload=captchaScriptLoaded&render=explicit` | 1742, 2999, 3016, 9197 |
| conditional-external-captcha-sdk | `https://www.recaptcha.net` | 1742, 2999, 3016, 9197 |
| conditional-external-sdk-fixed-step2 | `https://client.crisp.chat/l.js` | 6432 |
| library-docs-or-license-not-auto-fetch | `https://github.com/zloirock/core-js` | chunk-vendors |
| library-docs-or-license-not-auto-fetch | `https://github.com/zloirock/core-js/blob/v3.50.0/LICENSE` | chunk-vendors |
| library-docs-or-license-not-auto-fetch | `https://next.vuex.vuejs.org/` | 6432 |
| library-docs-or-license-not-auto-fetch | `https://vuejs.org/error-reference/#runtime-${n}` | 6432 |
| library-markdown-generated-link | `http://${t.url}` | 3101 |
| library-url-probe-or-fallback-not-auto-fetch | `http://localhost` | 6432 |
| library-url-probe-or-fallback-not-auto-fetch | `https://a` | 6432 |
| library-url-probe-or-fallback-not-auto-fetch | `https://a#` | 6432 |
| library-url-probe-or-fallback-not-auto-fetch | `https://a/c%20d?a=1&c=3` | 6432 |
| library-url-probe-or-fallback-not-auto-fetch | `https://a@b` | 6432 |
| library-url-probe-or-fallback-not-auto-fetch | `https://x` | 6432 |
| namespace-not-fetch | `http://www.w3.org/1998/Math/MathML` | 2816, 6432 |
| namespace-not-fetch | `http://www.w3.org/1999/xhtml` | 2816 |
| namespace-not-fetch | `http://www.w3.org/1999/xlink` | 5678, 6432, static/img/HK.15528c7b.svg, static/img/IR.588d8d18.svg, static/img/KR.0b581cf6.svg |
| namespace-not-fetch | `http://www.w3.org/2000/svg` | 1095, 1671, 1828, 2335, 2525, 2816, 4197, 4376, 444, 4642, 5034, 5678, 6432, 6882, 8105, static/img/CN.f8a94f6c.svg, static/img/GB.38a1cd9c.svg, static/img/HK.15528c7b.svg, static/img/IR.588d8d18.svg, static/img/JP.a123fd50.svg, static/img/KR.0b581cf6.svg, static/img/RU.0a9f4dad.svg, static/img/VN.b43e7880.svg |
| namespace-not-fetch | `http://www.w3.org/2000/xmlns/` | 5678 |
| namespace-not-fetch | `http://www.w3.org/XML/1998/namespace` | 5678 |
| navigation-or-config-placeholder | `https://apps.apple.com/app/xxx` | 4642, 6882 |
| navigation-or-config-placeholder | `https://connect.qq.com/widget/shareqq/index.html?url=` | 9206 |
| navigation-or-config-placeholder | `https://example.com` | 4642, 6882 |
| navigation-or-config-placeholder | `https://github.com` | 4642 |
| navigation-or-config-placeholder | `https://github.com/xxx/releases/latest` | 4642, 6882 |
| navigation-or-config-placeholder | `https://play.google.com/store/apps/xxx` | 4642, 6882 |
| navigation-or-config-placeholder | `https://t.me/` | 4 |
| navigation-or-config-placeholder | `https://t.me/share/url?url=` | 9206 |
| navigation-or-config-placeholder | `https://t.me/your_group` | 4642 |
| navigation-or-config-placeholder | `https://twitter.com/intent/tweet?text=` | 9206 |
| navigation-or-config-placeholder | `https://www.google.cn/chrome/` | 4642, 6882 |
| navigation-or-config-placeholder | `https://www.microsoft.com/edge` | 4642 |
| navigation-or-config-placeholder | `https://www.microsoft.com/zh-cn/edge` | 6882 |
| static-font-css-or-preconnect | `https://fonts.googleapis.com` | dashboard.blade.php |
| static-font-css-or-preconnect | `https://fonts.googleapis.com/css2?family=Inter:wght@300;400;500;600;700&display=swap` | dashboard.blade.php |
| static-font-css-or-preconnect | `https://fonts.gstatic.com` | dashboard.blade.php |

- 静态字体：dashboard参考模板Google Fonts的CSS/预连接；无本地字体文件可供复制。严格CSP会阻止，字体回落到CSS系统字体，字宽/换行可能与上游有差异；不得放宽CSP或宣称字体一致。
- 条件SDK：1742/2999/3016/9197的Google reCAPTCHA和Cloudflare Turnstile；6432的Crisp（固定步骤2字节）及Vuex devtools favicon。Crisp默认关闭，captcha由guest配置触发；均不可因本地托管而自动获准外网。
- 条件导航：客户端下载、浏览器推荐、Telegram机器人/讨论组、GitHub/Telegram自定义卡片、Twitter/Telegram/QQ分享。分享是用户主动将**邀请链接**交第三方，不是订阅导出；如业务禁止应由后续授权策略决定，不能误写成自动API。
- 库/纯文案：Vue错误说明/Vuex主页、core-js版权许可URL；URL解析器的https://a、https://x、localhost等探针；W3C命名空间；Markdown linkify生成http链接。它们不等于自动发起业务API。固定6432不能因清理字符串而改动步骤2输出。

### 9.7 本地验证与未覆盖项

- 离线静态检查：99项逐文件SHA、3个步骤2输出固定SHA、完整补丁重放、全部51 JS语法、4642模块实际执行/导出与EZ_CONFIG同对象、固定五字段映射、恶意API覆盖忽略、非法/外站logo与颜色拒绝、可选geo/IP无请求、图床双路径拒绝、QR不外发。结果与命令见 `.git/ez-b3/assets-check.log`、`assets-verify.log`。
- Windows已装Node v22.22.3通过WSL调用并以UNC路径读取本工作树；未安装依赖。WSL无原生node，路径定位/旧验证断言的失败日志保留，最终检查另列，不掩盖先前失败。
- 本步骤不修改Rust/测试/原CSP工具或manifest，不提交，不联网，不运行服务；未做浏览器/HTTP/真实支付/邮件/客户端导入验收，附属外部能力不宣称可用。整体集成与发布许可由主Agent独立验收。
