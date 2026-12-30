## 0.5.4（适配 OpenIDEA API 1.26）

- **OpenAI / 兼容引擎支持可选 `temperature` 与 `reasoning_effort` 参数（#8）**：
  - 新增 `openaiSendTemperature` 开关（默认开启以保持向后兼容）：开启时发送设定的 `temperature`（支持显式 `0.0`），关闭时完全省略该字段，以兼容拒绝采样参数的推理模型（如 `gpt-6-luna`）。
  - 新增可选 `openaiReasoningEffort` 配置（支持「默认（省略）」、`none`、`minimal`、`low`、`medium`、`high`、`xhigh`、`max` 及「自定义」`openaiReasoningEffortCustom`），默认不发送该参数。
  - 统一 OpenAI Chat Completions 请求体构建，流式翻译、非流式翻译、结构化词典、文档翻译与连接测试保持一致行为。

## 0.5.3（适配 OpenIDEA API 1.26）

- **对所有未绑定密钥强制显式确认来源（含官方默认端点）**：
  - 移除 `inspect_endpoint_secret` / `resolve_endpoint_secret` 中对官方默认来源的自动绑定分支：从旧版本升级后已存在但尚未绑定来源的密钥（`openai-api-key`、`openai-tts-api-key`、`deepl-api-key`、`microsoft-api-key`），即使目标为官方默认端点（如 `https://api.openai.com`、DeepL 或 Azure）也不会被静默绑定或发送，必须经用户通过 **「翻译：将 API 密钥绑定到当前端点」**（`bind-endpoint-key`，`host::confirm`）显式确认后方可发送。
  - 所有交互式翻译/朗读命令遇到未绑定或来源不匹配的密钥时，均弹出包含 **绑定密钥...** 快捷按钮的提醒通知。
  - 保留本机回环端点（`http://localhost`、`http://127.0.0.1`、`http://[::1]` 及未绑定 HTTPS 回环）免密钥可用且绝不附带密钥。

## 0.5.2（适配 OpenIDEA API 1.26）

- **API 密钥来源绑定与 HTTPS 强制安全加固**：
  - 将已保存的端点密钥（`openai-api-key`、`openai-tts-api-key`、`deepl-api-key`、`microsoft-api-key`）绑定到精确规范化 HTTPS 来源（`scheme://host[:port]`）。切换 `openaiBaseUrl`、`openaiTtsBaseUrl`、`deeplCustomUrl` 或 `microsoftCustomEndpoint` 到其他服务商或自定义地址时，常规请求、SSE 流式请求与 OpenAI TTS 回退请求均拒绝发送旧来源或未绑定来源的密钥。
  - 新增显式确认命令 **「翻译：将 API 密钥绑定到当前端点」**（`bind-endpoint-key`，可从 *Tools* 菜单、设置页操作按钮、状态栏菜单及提示通知触发），必须经用户弹窗确认（`host::confirm`）后才绑定或重新绑定到目标 HTTPS 来源。
  - 保留本机回环 OpenAI / OpenAI TTS 端点（`http://localhost`、`http://127.0.0.1`、`http://[::1]` 以及未绑定的 HTTPS 回环地址）免密钥可用，且绝不附带已保存的 API 密钥请求头。
  - 对所有携带凭据的请求强制要求 HTTPS，并从 `plugin.toml` 移除 `net.http:setting:*` 明文 HTTP 能力声明。

## 0.5.1（适配 OpenIDEA API 1.26）

- 在 **设置 › 翻译 › 常规设置 › 浮动译文弹窗** 新增弹窗尺寸与位置配置项（#7）：
  - `popupPosition`：支持默认 `auto`（自动避开选区）、`near-selection`（靠近选中行上方/下方）以及全部 9 个固定锚点（`center`、`top-center` 等）。
  - `popupWidth`（240–800 px）与 `popupHeight`（160–800 px）。
  - `popupAdaptiveHeight`：开启时按译文内容自适应高度并在超出最大高度时内部滚动，关闭时按固定高度显示并滚动。
- 修改弹窗设置后可即时应用到已打开的译文弹窗，并在调整宽度重新换行后自动重测自适应高度。

## 0.5.0（适配 OpenIDEA API 1.26）

- 升级适配 OpenIDEA API 1.26（`engines.openidea = "^1.26"`）。
- 已渲染文档注释与批量注释翻译升级为分离后台任务与调用预算分片调度，并支持 `task-cancelled` 取消事件，避免大文件批量翻译触发调用预算上限并支持干净中断。
- 行内注释翻译标注接入斜体 UI 字体装饰（`set_font_decorations`）与主题感知默认配色（`appearance`）。

## 0.4.3（适配 OpenIDEA API 1.25）

- 修复已渲染文档注释翻译 `protect_html`（`src/rendered_doc.rs`）在遇到以中文等多字节字符开头的文本段时按字节切片导致的 UTF-8 边界崩溃（#6）。
- 为 `openaiBaseUrl`、`deeplCustomUrl`、`microsoftCustomEndpoint`、`openaiTtsBaseUrl` 补充声明可选 `net.http:setting:<key>` 能力，支持自定义 AI / 翻译 / TTS 端点使用明文 HTTP（首次连接需经用户确认）（#5）。

## 0.4.2（适配 OpenIDEA API 1.25）

- 已渲染文档注释翻译改为可取消的后台任务，慢速网络请求不会再撞 5 秒命令超时导致“点了没反应”。
- 翻译失败（含格式占位符丢失或刷新失败）会原地显示错误而不是静默保持原文；占位符还原兼容空格与全角括号。

## 0.4.1（适配 OpenIDEA API 1.25）

- 修复已渲染文档注释右键菜单中 **「翻译文档」/「显示原文档」** 显示为灰色不可用的问题：将 `when` 条件从命令移到 `renderedDoc.context` 菜单项（`editorRenderedDoc`、`editorRenderedDocTranslated` 是菜单局部上下文键）。

## 0.4.0（适配 OpenIDEA API 1.25）

- 新增已渲染文档注释上的 **「翻译文档」/「显示原文档」** 切换：右键已渲染的文档注释即可原地翻译渲染后的 HTML（保留 `<code>`/`<pre>`、链接与格式的译文，不修改源码），再次点击可切回原文。基于 `rendered-doc` provider、`renderedDoc.context` 菜单与 `Project::refresh_rendered_docs`（API 1.25）；按注释缓存译文，引擎/语言未变时重新开启无需重新翻译，失败时原地显示错误信息。
- 包含全部 0.3.2 修复。

## 0.3.2（适配 OpenIDEA v0.1.61 / API 1.24）

- 修复行尾注释扫描 `find_trailing_comment_start`（`src/text_proc.rs`）在遇到全角 `＊` 或中文等多字节字符时按字节切片导致的 UTF-8 边界崩溃（感谢 `@shihuili1218` 贡献 #3）。
- 完整包含 `0.3.1` 的 API 1.24 非模态弹窗、文档翻译 WebTab 状态徽章与定时每日一词提醒改进。

## 0.3.1（适配 OpenIDEA v0.1.61 / API 1.24）

- 将「快捷翻译」（`quick-translate`）与「每日一词」（`word-of-the-day`）弹窗切换为非模态窗口（`modeless = true`）。
- 为文档翻译标签页（`translation-doc-tab`）接入 WebTab 状态徽章（翻译中 `Accent`、完成显示目标语种绿标、失败 `Danger`、`ProjectClosed` 时清除），并规范 128 字节 tooltip 截断。
- 新增可配置的后台定时**每日一词**提醒（`wordOfTheDayIntervalMinutes`）及简体中文设置译文，绑定活动窗口并在无关设置变更时不误重置倒计时。

## 0.3.0（适配 OpenIDEA v0.1.61 / API 1.24）

- 新增原生悬停文档自动翻译（`hover-append`，感谢 `@tutourenshi` 贡献 #2）：在**常规设置**开启「悬停时自动翻译文档」（`translateNativeHoverDocs`，默认关闭）并授予可选「代码语义」（`code.semantics`）权限后，悬停符号时会在原生浮窗底部异步追加 JDK、第三方依赖及项目符号文档译文。
- 使用 `pulldown-cmark` 保护代码块、行内代码、链接与 Javadoc 内联标签并容错占位符空格；自动跳过纯签名提示与同语种非拉丁文档（减少无效请求）；禁用流式推送且不写入翻译历史。
- 完整保留 `0.2.4` 源码注释悬停翻译与「翻译此注释」悬浮按钮修复。

## 0.2.4（适配 OpenIDEA v0.1.60 / API 1.23）

- 新增源码注释悬停翻译（`HoverProvider::hover`）：悬停在注释块内时零网络延迟展示译文卡片，并在注释前代码区域准确避让不误触。
- 新增 `editor-focused` 与 `file-saved` 单批后台预翻译（新增设置项 `hoverCommentTranslation`，默认 `auto-free` 仅对免费引擎自动预翻译，另可选 `auto-all` / `cached-only` / `off`），实现首次悬停源码外语注释即可直接查看译文。
- 修复 `translate-doc` 忽略 `hover-actions`「翻译此注释」及行内标注传入参数的问题：即使光标不在注释内也能正常翻译、弹出浮动译文卡片并写入干净缓存。
- 扩展 `extract_all_comments` 与 `extract_comment_block_strictly_at`，补充支持行尾注释（`//`、`#`、`--`）、HTML `<!-- -->` 注释与 Python 三引号文档注释。

## 0.2.3（适配 OpenIDEA v0.1.60 / API 1.23）

- 为右键翻译弹窗（`translation-popup`）新增基于 `editor.visible_lines()` 与选区行列的九宫格动态避让定位，自动避开当前选中文本与左侧边栏。
- 在 `web/popup.html` 与 `web/popup.mjs` 中接入 `window.openidea.overlay.place({ anchor, height })`（`96px–460px`），随译文及流式增量结果自适应调整高度与位置。

## 0.2.2（适配 OpenIDEA v0.1.60 / API 1.23）

- 基于 OpenIDEA `v0.1.60`（`engines.openidea = "^1.23"`）构建。
- 新增编辑器标签页 `translation-doc-tab`（`open-in-tab`），支持完整面板交互与异步 `window.openidea.tab.get()` 页签路由，并修复文档翻译重复打开页签问题。
- 为快捷翻译与每日一词弹窗配置 `popup = true`，接入原生 `onFileDrop`（含二进制与大小校验）、`host::pick_at`、`host::message` 连通性测试提示及生词本导入角标刷新。
- 为内部上下文命令标记 `hidden = true`，并适配 `#9865` 控件主题令牌。

## 0.2.1（适配 OpenIDEA v0.1.58 / API 1.21）

- 基于 OpenIDEA `v0.1.58`（`engines.openidea = "^1.21"`）构建。
- 将行内注释翻译标注升级为 `host::set_actionable_decorations`，在 Markdown 悬停卡片中直接提供「打开面板」「重译文档注释」「隐藏行内标注」交互按钮。

## 0.2.0（适配 OpenIDEA API 1.21）

- 升级插件清单与 SDK 至 OpenIDEA API 1.21（`engines.openidea = "^1.21"`）。
- 新增悬浮翻译气泡覆盖层（`translation-popup`，支持 `Escape` 与光标移动自动关闭）及 **快捷翻译** / **每日一词** 原生弹窗。
- 为 OpenAI / 兼容大模型新增 SSE 流式翻译支持（`host::fetch_stream` + `sse::EventStream`）。
- 使用 `host::set_styled_decorations` 重构行内注释译文标注，消除原始 `**` Markdown 字符泄漏并支持自定义颜色。
- 新增文档注释 `HoverActions`、Run Anything（`tr`）、状态栏“需配置密钥”跳转设置、原生文件选择器导入生词本，以及新版分段/滑块/颜色设置控件。
