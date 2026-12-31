## 0.5.5 (OpenIDEA API 1.26)

- **Prevent host secret placeholder expansion in request bodies & headers**:
  - Added `serialize_json_body_safe` across all JSON POST paths (Google Cloud v2, Microsoft Edge/Azure + dictionary lookup, OpenAI streaming & non-streaming, DeepL, and OpenAI TTS) to escape `{` as `\u007b` inside JSON string literals after serialization, plus XML escaping `{` as `&#123;` in Azure Speech / Edge SSML bodies and `{{secret:` guards on form-urlencoded bodies and `Ocp-Apim-Subscription-Region` headers.
  - Verified with mock-transport tests inspecting outgoing bytes after host secret substitution that translating or speaking literal `{{secret:...}}` text never leaks any provider's secret into another provider's request.
- **Per-origin secret slots via `[[contributes.secretGroups]]` (API 1.26)**:
  - Replaced shared configurable-endpoint secret slots (`openai-api-key`, `openai-tts-api-key`, `deepl-api-key`, `microsoft-api-key`) with per-origin secret groups (`openai-key`, `openai-tts-key`, `deepl-key`, `microsoft-key`) keyed by `<normalized-host>-<sha256-16>`.
  - Replacing or removing a key for one origin can never affect or leak into another origin when switching endpoints back and forth; existing legacy shared credentials are never reused automatically and require explicit per-origin setup via **Translation: Configure API Key for Current Endpoint** (`bind-endpoint-key`).

## 0.5.4 (OpenIDEA API 1.26)

- **Optional `temperature` and `reasoning_effort` for OpenAI-compatible engines (#8)**:
  - Added `openaiSendTemperature` (boolean, default `true`) to toggle whether `temperature` is sent in Chat Completions payloads, enabling compatibility with reasoning models (e.g. `gpt-6-luna`) that reject sampling parameters while still allowing an explicit `0.0` temperature when enabled.
  - Added optional `openaiReasoningEffort` (`Default (Omit)`, `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, or `custom` with `openaiReasoningEffortCustom`), defaulting to omitted.
  - Unified OpenAI Chat Completions payload construction so both settings apply consistently to streaming, non-streaming, structured dictionary, document translation, and connection tests.

## 0.5.3 (OpenIDEA API 1.26)

- **Strict explicit origin binding for all unbound keys (including official default endpoints)**:
  - Removed the automatic default-origin binding branch in `inspect_endpoint_secret` / `resolve_endpoint_secret` so an existing unbound API key (`openai-api-key`, `openai-tts-api-key`, `deepl-api-key`, `microsoft-api-key`) saved under an earlier release can never be silently bound to or sent to an official default endpoint (e.g. `https://api.openai.com`) without explicit user confirmation via **Translation: Bind API Key to Current Endpoint** (`bind-endpoint-key`, `host::confirm`).
  - Interactive commands now also show the one-click **Bind API Key...** warning notification when blocked by an unbound or mismatched endpoint key.
  - Keyless loopback endpoints (`http://localhost`, `http://127.0.0.1`, `http://[::1]`, and unbound HTTPS loopback) remain usable without sending stored credentials.

## 0.5.2 (OpenIDEA API 1.26)

- **Endpoint-bound API keys & HTTPS enforcement**:
  - Bound stored endpoint secrets (`openai-api-key`, `openai-tts-api-key`, `deepl-api-key`, `microsoft-api-key`) to their exact canonical HTTPS origin (`scheme://host[:port]`). Switching `openaiBaseUrl`, `openaiTtsBaseUrl`, `deeplCustomUrl`, or `microsoftCustomEndpoint` to a different provider or custom host refuses to attach a key bound to another origin (or unbound custom origin) across regular requests, SSE streaming, and TTS fallback.
  - Added explicit **Translation: Bind API Key to Current Endpoint** (`bind-endpoint-key`, also available from *Tools*, Settings page actions, status bar menu, and refusal notifications) requiring explicit user confirmation (`host::confirm`) before binding or re-binding a secret to an HTTPS origin.
  - Kept loopback OpenAI / OpenAI TTS endpoints (`http://localhost`, `http://127.0.0.1`, `http://[::1]`, and unbound HTTPS loopback) usable **keyless** without ever attaching stored API keys.
  - Required HTTPS for all requests carrying credentials and removed `net.http:setting:*` capabilities from `plugin.toml`.

## 0.5.1 (OpenIDEA API 1.26)

- Added customizable **Translation Popup** settings under *Settings › Translation › General* (#7):
  - `popupPosition`: `auto` (default), `near-selection` (closest anchor above/below the selected line), and all 9 workbench anchors (`center`, `top-center`, `bottom-center`, etc.).
  - `popupWidth` (240–800 px) and `popupHeight` (160–800 px).
  - `popupAdaptiveHeight`: automatically fits popup height to content up to `popupHeight` with vertical scrolling for longer translations, or uses a fixed height when disabled.
- Live-updates open translation popups when popup settings change, and re-measures adaptive height after width changes.

## 0.5.0 (OpenIDEA API 1.26)

- Upgraded to OpenIDEA API 1.26 (`engines.openidea = "^1.26"`).
- Upgraded rendered-doc and batch comment translation to detached background tasks with call-budget chunking and `task-cancelled` support, avoiding call-budget exhaustion on large files and supporting clean cancellation.
- Added italic UI typography (`set_font_decorations`) and theme-aware default colors (`appearance`) for inline comment translation annotations.

## 0.4.3 (OpenIDEA API 1.25)

- Fixed a UTF-8 char-boundary panic in `protect_html` (`src/rendered_doc.rs`) when translating rendered doc comments whose text segments start with multibyte characters (e.g. CJK text such as `参数:`) (#6).
- Declared optional `net.http:setting:<key>` capabilities for `openaiBaseUrl`, `deeplCustomUrl`, `microsoftCustomEndpoint`, and `openaiTtsBaseUrl`, allowing user-configured custom AI / translation / TTS endpoints over plain HTTP after one-time user approval (#5).

## 0.4.2 (OpenIDEA API 1.25)

- Rendered doc comment translation now runs as a cancellable background task, so slow network calls no longer hit the 5-second command timeout and appear to do nothing.
- Failed translations (including lost formatting placeholders or a failed refresh) are shown inline instead of silently leaving the original comment unchanged; placeholder restoration now tolerates spaces and full-width brackets.

## 0.4.1 (OpenIDEA API 1.25)

- Fixed **Translate Documentation** / **Show Original Documentation** appearing greyed out in the rendered doc comment context menu: the `when` clauses moved from the commands to the `renderedDoc.context` menu entries, since `editorRenderedDoc` and `editorRenderedDocTranslated` are menu-local context keys.

## 0.4.0 (OpenIDEA API 1.25)

- Added **Translate Documentation / Show Original Documentation** on rendered doc comments (Render Documentation Comments): right-click a rendered comment to translate its HTML in place (translated prose, preserved `<code>`/`<pre>`, links and formatting), then toggle back to the original without changing the source. Uses the `rendered-doc` provider, `renderedDoc.context` menu and `Project::refresh_rendered_docs` (API 1.25). Translations are cached per comment, reused when toggling back on with the same engine/language pair, and failures show an inline error.
- Includes all 0.3.2 fixes.

## 0.3.2 (OpenIDEA v0.1.61 / API 1.24)

- Fixed a UTF-8 char-boundary panic in `find_trailing_comment_start` (`src/text_proc.rs`) when scanning lines containing multibyte characters such as fullwidth `＊` or CJK symbols outside comments (contributed by `@shihuili1218` in #3).
- Includes all `0.3.1` API 1.24 modeless dialog, Document Translation WebTab badge, and scheduled Word of the Day improvements.

## 0.3.1 (OpenIDEA v0.1.61 / API 1.24)

- Switched **Quick Translate** (`quick-translate`) and **Word of the Day** (`word-of-the-day`) dialogs to non-blocking `modeless = true` dialogs.
- Added Document Translation (`translation-doc-tab`) WebTab status badges (`Accent` while translating, `Success` target language pill, `Danger` on failure, cleared on `ProjectClosed`), with 128-byte UTF-8 tooltip sanitization.
- Added configurable background scheduled **Word of the Day** reminders (`wordOfTheDayIntervalMinutes`), bound cleanly to active windows without resetting on unrelated setting changes (and with notification fallback).

## 0.3.0 (OpenIDEA v0.1.61 / API 1.24)

- Added opt-in automatic translation for native mouse-hover documentation (`hover-append`, contributed by `@tutourenshi` in #2) across JDK, third-party dependencies, and project symbols, controlled by **Automatically translate hover documentation** (`translateNativeHoverDocs`, default `false`) and optional `code.semantics` capability.
- Protects code blocks, inline code, links, and Javadoc inline tags with whitespace-tolerant placeholder restoration, skips signature-only tooltips and same-language CJK/JA/KO docs before making network requests, disables streaming into the panel, and excludes hover translations from Translation History.
- Preserves all `0.2.4` source-comment hover translation and `hover-actions` fixes.

## 0.2.4 (OpenIDEA v0.1.60 / API 1.23)

- Added source code comment translation on hover (`HoverProvider::hover`): hovering inside a comment block displays cached comment translations with zero network delay without triggering on code before trailing comments.
- Added single-batch comment pre-translation on `editor-focused` and `file-saved` events (configured via `hoverCommentTranslation`: `auto-free` default, `auto-all`, `cached-only`, or `off`) so foreign-language comments show translations immediately on first hover without risking paid/LLM quota.
- Fixed `translate-doc` to accept `hover-actions` and inline decoration arguments even when the editor caret is outside the comment, display the floating translation popup, and store clean tag-restored entries in cache.
- Expanded `extract_all_comments` and `extract_comment_block_strictly_at` to cover trailing line comments (`//`, `#`, `--`), HTML `<!-- -->`, and Python triple-quoted docstrings (`"""..."""`, `'''...'''`).

## 0.2.3 (OpenIDEA v0.1.60 / API 1.23)

- Added selection-aware dynamic 9-grid overlay placement (`compute_popup_anchor`) using `editor.visible_lines()` and selection line/column so `translation-popup` avoids covering the selected text and left sidebar.
- Added content-fit auto-height in `web/popup.html` & `web/popup.mjs` using `window.openidea.overlay.place({ anchor, height })` (`96px–460px`), updating smoothly on initial render and streaming `translation-delta` updates.

## 0.2.2 (OpenIDEA v0.1.60 / API 1.23)

- Built against OpenIDEA `v0.1.60` (`engines.openidea = "^1.23"`).
- Added `translation-doc-tab` Editor WebTab (`open-in-tab`) with full Translation panel RPC and async `window.openidea.tab.get()` tab selection, avoiding duplicate tabs during Document Translation.
- Marked Quick Translate and Word of the Day dialogs with `popup = true`, added native `onFileDrop` (with binary/size guards), `host::pick_at` + `host::message` connection test notifications, and Word Book stripe badge updates on import.
- Marked internal contextual commands with `hidden = true` and aligned button/control tokens with `#9865` themes.

## 0.2.1 (OpenIDEA v0.1.58 / API 1.21)

- Built against OpenIDEA `v0.1.58` (`engines.openidea = "^1.21"`).
- Upgraded inline doc/comment annotations (`toggle-doc-annotations`) to `host::set_actionable_decorations` with interactive hover-card action buttons (**Open Panel**, **Translate Doc**, **Hide Annotations**).

## 0.2.0 (OpenIDEA API 1.21)

- Upgraded manifest and SDK to OpenIDEA API 1.21 (`engines.openidea = "^1.21"`).
- Added floating translation popup overlay (`translation-popup`, Escape/caret dismiss) and modal dialogs (`quick-translate`, `word-of-the-day`).
- Added OpenAI SSE streaming translation (`host::fetch_stream` + `openidea_plugin::sse::EventStream`).
- Replaced raw Markdown `**` hover text in inline comment annotations with `host::set_styled_decorations` (rich `markdown_hover` + configurable annotation color).
- Added `HoverActions` doc-comment translation trigger, `RunAnything` (`tr`), Setup Needed settings shortcut in the status bar menu, native file picker Word Book import, and upgraded all 4 settings schemas with API 1.21 controls.
