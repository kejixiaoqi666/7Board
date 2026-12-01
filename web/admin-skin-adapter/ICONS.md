# 本地 Iconify 图标数据与许可

整理日期：2026-11-26。图标包与 LICENSE 由本地任务输入提供；本次只做离线生成和校验，未联网。
图标包取得日期为 2026-11-26（旧普查 checkpoint）；LICENSE 为主管于同日提供的本地副本，来源 URL 见下表。

## 分发格式与范围

`icons.json` 顶层为 `ion`、`ph`、`tabler` 三个集合及 `_licenses`。每个集合仅含
`prefix`、`width`、`height`、`icons`；集合尺寸及选中图标记录与 npm 包完全一致，未改写 SVG body。
仅收录旧普查 RESULT-C1b.md 确认的 8 个直接图标，不包含 aliases、整库或其他名称。
`_licenses` 是以集合前缀为键的三份 MIT 全文字符串（含版权行），UTF-8 编码后与对应 LICENSE 原字节一致。
它不是图标集合；消费端只选择三个显式集合，不把 `_licenses` 作为集合传给 Iconify。

**仅分发二进制时也必须保留 notices：** 主 Agent 应将整个 `icons.json`（包括 `_licenses`）
编译期嵌入，不能只提取 SVG 或剥离 `_licenses`。这样独立二进制内也保留三份 MIT notices；
源码/资源分发还应携带本目录的 `licenses/*.LICENSE` 和本文。资产工作包不负责路由或二进制构建，
实际 `include_bytes!`、HTTP 响应、二进制保留及最终运行行为由集成与验收工作包验证。

| 集合 | npm 包版本 | 图标集版本 | 视口 width × height | 名称 | SPDX |
|---|---|---|---|---|---|
| `ion` | `@iconify-json/ion@1.2.8` | `8.1.1` | 512 × 512 | `add`, `key-outline`, `refresh-outline`, `trash-outline` | MIT |
| `ph` | `@iconify-json/ph@1.2.2` | `2.1.1` | 256 × 256 | `info`, `info-light`, `lock-simple` | MIT |
| `tabler` | `@iconify-json/tabler@1.2.47` | `3.52.0` | 24 × 24 | `arrows-right` | MIT |

## 来源 URL 与已知边界

Iconify 转换数据来源项目：https://github.com/iconify/icon-sets 。下面 URL 仅记录来源，本次没有访问。

### ion

- npm 数据包：https://registry.npmjs.org/@iconify-json/ion/-/ion-1.2.8.tgz
- 图标项目：https://github.com/ionic-team/ionicons
- LICENSE：https://github.com/ionic-team/ionicons/blob/v8.1.1/LICENSE
- 原文文件：`licenses/ion.LICENSE`（1099 字节，按原字节复制）。

### ph

- npm 数据包：https://registry.npmjs.org/@iconify-json/ph/-/ph-1.2.2.tgz
- 图标项目：https://github.com/phosphor-icons/core
- LICENSE：https://github.com/phosphor-icons/core/blob/main/LICENSE
- 原文文件：`licenses/ph.LICENSE`（1071 字节，按原字节复制）。

### tabler

- npm 数据包：https://registry.npmjs.org/@iconify-json/tabler/-/tabler-1.2.47.tgz
- 图标项目：https://github.com/tabler/tabler-icons
- LICENSE：https://github.com/tabler/tabler-icons/blob/v3.52.0/LICENSE
- 原文文件：`licenses/tabler.LICENSE`（1073 字节，按原字节复制）。

**ph 许可版本边界：** `ph.LICENSE` 取自 `phosphor-icons/core` 的 `main` 分支；主管说明该仓库没有
`v2.1.1` 标签，**未按图标集 2.1.1 逐版核对**。不能把 main 的 LICENSE 说成已固定到 2.1.1；
本次根据主管已确认的 MIT 全文与版权行输入生成，未自行补造、联网核实或提升确认范围。

## SHA-256 与分发大小

tgz 校验还与本地 npm metadata 的 SHA-512 SRI、SHA-1 一致；不表示本次验证了发布签名。

| 文件 | 字节数 | SHA-256 |
|---|---:|---|
| `icons.json`（含三份 notices） | 6689 | `17059f730a88c7d43ab296bea9a9dcfbb6b791c5d215169f73420250b3762f00` |
| 输入 `ion-1.2.8.tgz` | 428302 | `b37b72cba54d59665e168f878028430d26ab8906e923552af697b192d70d1e3b` |
| 分发 `licenses/ion.LICENSE` | 1099 | `c89dabc60b2e4e1a04b33bd7010b5a56bb4725ffe8c00d793a5ae009fbbfebd8` |
| 输入 `ph-1.2.2.tgz` | 945517 | `e3a582a047d9829fc7e8842c660d8065e598d1b68bb58cb68e75a1f1e5a614cc` |
| 分发 `licenses/ph.LICENSE` | 1071 | `b5b1f1da112d18ea2147decfd48ddc1bf2b5aeb6c265381579340e95b15a2bb2` |
| 输入 `tabler-1.2.47.tgz` | 353549 | `56db8ccedb18aad31dce3ed660c5330a0b6d6ae886adc3e4794d732a5f576047` |
| 分发 `licenses/tabler.LICENSE` | 1073 | `b740a1d46122672da62833e97f7e7c8a13fa85cbc7445b584b297cc00dde93db` |

上述 JSON 字节数是独立数据大小，不是二进制增量。未构建二进制，未做浏览器、传输适配或 CSP 验收。
原皮九个文件不变；原皮整体来源版本/许可未确认的事实不因本图标 MIT notices 而改变。
`adapter.js` 最终哈希由主 Agent 在集成最终字节后更新 SOURCE.md 和相应测试；本工作包不修改适配器。
