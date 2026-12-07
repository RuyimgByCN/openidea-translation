## 0.2.1 (OpenIDEA v0.1.58 / API 1.21)

- Built against OpenIDEA `v0.1.58` (`engines.openidea = "^1.21"`).
- Upgraded inline doc/comment annotations (`toggle-doc-annotations`) to `host::set_actionable_decorations` with interactive hover-card action buttons (**Open Panel**, **Translate Doc**, **Hide Annotations**).

## 0.2.0 (OpenIDEA API 1.21)

- Upgraded manifest and SDK to OpenIDEA API 1.21 (`engines.openidea = "^1.21"`).
- Added floating translation popup overlay (`translation-popup`, Escape/caret dismiss) and modal dialogs (`quick-translate`, `word-of-the-day`).
- Added OpenAI SSE streaming translation (`host::fetch_stream` + `openidea_plugin::sse::EventStream`).
- Replaced raw Markdown `**` hover text in inline comment annotations with `host::set_styled_decorations` (rich `markdown_hover` + configurable annotation color).
- Added `HoverActions` doc-comment translation trigger, `RunAnything` (`tr`), Setup Needed settings shortcut in the status bar menu, native file picker Word Book import, and upgraded all 4 settings schemas with API 1.21 controls.
