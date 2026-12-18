# Translation for OpenIDEA

IntelliJ TranslationPlugin parity suite for OpenIDEA:

- **7 Translation Engines + Multi-Engine Compare**: Google Translate, Microsoft Translator (Edge tokenless & Azure), OpenAI / compatible LLMs (with live SSE streaming), DeepL, Youdao, Baidu, and Alibaba Cloud MT
- **Floating Overlay & Quick Modals**: Floating translation popup overlay (dismiss with Escape or caret movement), Quick Translate dialog, and Word of the Day dialog
- **Code & Document Intelligence**: Hover actions on doc comments, styled inline comment translations with custom color, multi-cursor Translate & Replace naming styles, and `.ipynb`/Markdown bilingual translation
- **Word Book & TTS**: 6 TTS backends (Edge WS, Azure, Youdao, Google, OpenAI, Browser) + Word Book with native file import/export
- **Run Anything (`tr`) & Settings Integration**: Quick commands via `tr ...`, rich settings controls, and instant settings/permissions shortcuts
- **Native Hover Documentation** (OpenIDEA v0.1.61+): Opt-in **Automatically translate hover documentation** setting (requires **Code semantics**) asynchronously appends translations to the bottom of native LSP hover popups across JDK, dependencies, and project symbols. Off by default; sends hovered prose to the selected service when enabled.
