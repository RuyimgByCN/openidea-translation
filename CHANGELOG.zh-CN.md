## 0.2.0（适配 OpenIDEA API 1.21）

- 升级插件清单与 SDK 至 OpenIDEA API 1.21（`engines.openidea = "^1.21"`）。
- 新增悬浮翻译气泡覆盖层（`translation-popup`，支持 `Escape` 与光标移动自动关闭）及 **快捷翻译** / **每日一词** 原生弹窗。
- 为 OpenAI / 兼容大模型新增 SSE 流式翻译支持（`host::fetch_stream` + `sse::EventStream`）。
- 使用 `host::set_styled_decorations` 重构行内注释译文标注，消除原始 `**` Markdown 字符泄漏并支持自定义颜色。
- 新增文档注释 `HoverActions`、Run Anything（`tr`）、状态栏“需配置密钥”跳转设置、原生文件选择器导入生词本，以及新版分段/滑块/颜色设置控件。
