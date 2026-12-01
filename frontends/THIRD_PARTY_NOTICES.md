# 第三方声明（Third-Party Notices）

本文件记录 7Board `frontends/` 前端在构建与分发时涉及第三方内容的许可信息，供发布与合规参考。

重要边界：本文件**不是**对所有 npm 依赖许可证的完整审计，也不构成对生产/管理（admin）资产再分发的放行依据。

## 1. XBoard 用户主题资产 —— MIT License

数据文件与 i18n 文案来源（已固定的上游参考版本，对应 `xboard-reference-r35`）：

- 源 commit：`4f48e61a2cbc6db5338872b6bdb45ef954ec1256`
- 源 bundle SHA-256：`0cd89b2dd490ac02752ec759e812fdc96dac650d5ddba80a35d23c02b0db7155`
- 本轮从该固定主题选择**公开账户页** 31 个 i18n 键，覆盖 8 个 locale（en-US、fa-IR、ja-JP、ko-KR、ru-RU、vi-VN、zh-CN、zh-TW），保存为 `frontends/user/src/upstream-account-copy.json`。“登录页”与“请输入用户名和密码”两个词条在全部 8 个 locale 中缺失并显式保存为 null，不计为已提取译文；其余每种语言有 29 个原文值。页面侧对该两个缺失词条保留上游原文回退（`login` 保持「登录页」、`loginRequired` 保持「请输入用户名和密码」），不自行造译。
- 本轮前端界面为独立实现的 Vue 代码，并非搬运原 bundle；仅数据文件与 i18n 文案源自上述上游主题。

上游根 LICENSE 为 MIT License，`Copyright (c) 2019 Tokumeikoi`。许可原文已原样复制至 `frontends/LICENSES/XBoard-MIT.txt`（与上游主题包 LICENSE 逐字节一致；内嵌的 `web/xboard/` 已于 2026-12-01 移除）。

**MIT 通知随分发保留**：以任何形式再分发本主题资产（原始或派生）时，须在所有副本或实质性部分中包含上述版权声明与许可声明，并随分发保留本文件与 `LICENSES/XBoard-MIT.txt`。

## 2. 图标依赖

### @vicons/carbon v0.13.0 —— Apache License 2.0（依赖声明）

- `frontends/user/package.json` 声明依赖 `@vicons/carbon@0.13.0`；该依赖的 package.json 声明为 **Apache License 2.0**。
- 本前端使用其中的 `Login` 源图形，与上游主题对应图形同形。
- 分发时若以二进制/打包形式包含该依赖，须随分发保留其 Apache License 2.0 许可文本与 NOTICE。
- 以上仅记录该依赖自身的许可**声明**，未逐一审计其全部源文件。

### @vicons/ionicons5 v0.13.0 —— 保留原图标

- 原 Ionicons `Globe` 图标**保留**使用，未被替换；其许可以该依赖自身声明为准。

## 3. 其余 npm 依赖

`vue`、`naive-ui` 等其余依赖的许可证以各自声明（package.json / 仓库许可）为准，本文件未逐一审计，不构成完整许可清单。如需发布生产/管理资产，请另行执行完整的依赖许可证审计后再作放行。