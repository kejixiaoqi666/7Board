# 后台原皮来源

来源：XBoard 管理端构建产物 `public/assets/admin`。来源版本/许可未确认。

原件按字节复制。`index.html` 仅用于溯源，不通过 HTTP 提供。

| 相对路径 | 字节数 | SHA-256 |
|---|---:|---|
| `index.html` | 1075 | `c97af5cdc6ecfd4e015c88a6c35b85109c47ae9e3bd4b1b3ac1d15fb97673e4c` |
| `assets/index.js` | 554427 | `fbd293611a4c32782821c5360bce912ad07fd5258627746a84eb0ecb55d65188` |
| `assets/vendor.js` | 5546283 | `a55996e41d4ac46de0d55c4650c48ec69186fee79b786b2ec473c9751d4d7326` |
| `assets/index.css` | 109529 | `bd46867077c1d41e98501115293f517233fa7b9ff8a0213615b2158d0fd46a1b` |
| `assets/vendor.css` | 169994 | `708f10c69919576efa97df81b6ed10dc9aa03b07569352c63342005cdc6d307d` |
| `assets/codicon.ttf` | 80340 | `0f1d5219934e96e83b8db162d60b4d8c09b5de1e7d38031cbafe4a3c0f2889c9` |
| `locales/en-US.js` | 106754 | `dd2d06e333da700b31c2bbbba5639358e7c04e6c91898c26ce3477b4c11ee00f` |
| `locales/zh-CN.js` | 100527 | `3c9bf313359f70d9887f47d6b49e4e3ca7a933fd8a2e028ba7d8d6d7e95f8503` |
| `locales/ko-KR.js` | 79785 | `4579818f8ad49b72bb1327018a1e7a8c926e3e4c1dc74f603b68e487e219d407` |

## 派生壳与独立适配脚本

实际 HTTP 入口由 `src/native/admin_skin.rs` 的固定模板生成，而不是下载原件
`index.html`。保留挂载点、三份语言包及原入口模块/CSS 的相对链接，省略未随包提供的
favicon；安全 settings 由服务端生成，并使用每响应 nonce 和独立 JSON/HTML 转义。

派生壳在 settings 之后、原皮 `assets/index.js` 模块之前同步加载
`<script src="./adapter.js"></script>`。这是没有 async/defer 的经典同源外部脚本，
不增加内联脚本，不改变 CSP。它只加在 `/{admin_path}/skin-preview/`，默认后台和
Xboard/ez-theme 用户主题入口不加载它。

`adapter.js` 是我们独立维护的预览认证与图标适配代码，不属于上表九个原件，也不修改原件。
来源文件为 `../admin-skin-adapter/adapter.js`，通过 `include_bytes!` 编译期嵌入，
仅在预览专属精确白名单路径 `/{admin_path}/skin-preview/adapter.js` 提供；MIME 为
`text/javascript; charset=utf-8`，带 `nosniff`、按字节计算的强 ETag 和条件请求支持。
它不是任意目录或文件系统服务，不改公共 passport/user API 契约或默认后台入口。

Adapter SHA-256: `754a09f069ec2de852e9899cdefaf415169ec3379785518134ef283841d77fa5`

哈希在适配脚本负责方交付最终字节后固定，并由
`src/native_admin_skin_tests.rs` 中的硬编码 SHA-256 断言和路由响应断言共同检查；
上表九个原件仍单独逐一核对，不把派生文件冒充原件。

## C-1b 本地图标派生数据（2026-11-26）

另行生成的 `../admin-skin-adapter/icons.json` 不属于上表九个原件。其来源为已下载并在本次离线复验的
`@iconify-json/ion@1.2.8`（图标集 8.1.1）、`@iconify-json/ph@1.2.2`（2.1.1）和
`@iconify-json/tabler@1.2.47`（3.52.0）；仅收录 ion 4 名、ph 3 名、tabler 1 名。
包取得日期及本次整理日期：2026-11-26。数据包来源 URL、上游 LICENSE URL、完整名称/尺寸、
tgz 和 LICENSE 的 SHA-256 见 [ICONS.md](../admin-skin-adapter/ICONS.md)。三份许可证均为 MIT；
完整原文（含版权行）按字节复制到 `../admin-skin-adapter/licenses/`，并保留于 JSON 顶层 `_licenses`。

**ph 特别说明：** LICENSE 取自 https://github.com/phosphor-icons/core/blob/main/LICENSE ，
不是固定的 2.1.1 标签；主管说明无 `v2.1.1` 标签，未按 2.1.1 逐版核对。
ion LICENSE 固定至 https://github.com/ionic-team/ionicons/blob/v8.1.1/LICENSE ；
tabler LICENSE 固定至 https://github.com/tabler/tabler-icons/blob/v3.52.0/LICENSE 。

分发 `icons.json`：6689 字节，SHA-256 `17059f730a88c7d43ab296bea9a9dcfbb6b791c5d215169f73420250b3762f00`。
消费端只读取三个集合；`_licenses` 不是图标集合。二进制独立分发时也必须嵌入整个 JSON、
保留 `_licenses` 三份 MIT 全文，不得只保留 SVG。`src/native/admin_skin.rs` 以 `include_bytes!` 将完整 JSON 嵌入，仅在预览目录的精确路径 `icons.json` 以 `application/json` 提供。

图标的 MIT notices 不代表原皮整体版本/许可已经确认。

### C-1b 输入与 LICENSE 的直接哈希

以下均为 SHA-256；LICENSE 为随分发原文的哈希，tgz 为本地图标输入包的哈希。

- **ion**（npm 1.2.8 / 图标集 8.1.1，MIT）
  - LICENSE URL：https://github.com/ionic-team/ionicons/blob/v8.1.1/LICENSE
  - LICENSE SHA-256：`c89dabc60b2e4e1a04b33bd7010b5a56bb4725ffe8c00d793a5ae009fbbfebd8`。
  - tgz URL：https://registry.npmjs.org/@iconify-json/ion/-/ion-1.2.8.tgz
  - tgz SHA-256：`b37b72cba54d59665e168f878028430d26ab8906e923552af697b192d70d1e3b`。

- **ph**（npm 1.2.2 / 图标集 2.1.1，MIT）
  - LICENSE URL：https://github.com/phosphor-icons/core/blob/main/LICENSE
  - LICENSE SHA-256：`b5b1f1da112d18ea2147decfd48ddc1bf2b5aeb6c265381579340e95b15a2bb2`。
  - tgz URL：https://registry.npmjs.org/@iconify-json/ph/-/ph-1.2.2.tgz
  - tgz SHA-256：`e3a582a047d9829fc7e8842c660d8065e598d1b68bb58cb68e75a1f1e5a614cc`。

- **tabler**（npm 1.2.47 / 图标集 3.52.0，MIT）
  - LICENSE URL：https://github.com/tabler/tabler-icons/blob/v3.52.0/LICENSE
  - LICENSE SHA-256：`b740a1d46122672da62833e97f7e7c8a13fa85cbc7445b584b297cc00dde93db`。
  - tgz URL：https://registry.npmjs.org/@iconify-json/tabler/-/tabler-1.2.47.tgz
  - tgz SHA-256：`56db8ccedb18aad31dce3ed660c5330a0b6d6ae886adc3e4794d732a5f576047`。

ph 的 LICENSE URL 是 main 分支，并非 2.1.1 固定标签；仍未按 2.1.1 逐版核对。
