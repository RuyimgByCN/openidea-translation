pub mod config;
pub mod engines;
mod hover_docs;
pub mod languages;
pub mod rendered_doc;
pub mod storage;
pub mod text_proc;
pub mod tts;

use crate::config::{
    ConfigSnapshot, EndpointSecretCheck, EngineId, TranslationConfig, TtsEngineId,
};
use crate::engines::{TranslationResult, translate_with_engine_mode, unix_millis_now};
use crate::languages::{
    LANGUAGES, detect_script_language, display_name, resolve_lang_pair_with_strategy,
};
use crate::storage::{
    CacheEntry, HistoryItem, WordBookEntry, delete_wordbook_tag, export_wordbook, find_wordbook,
    import_wordbook_text, load_cache, load_history, load_wordbook, lookup_cache_by_term,
    lookup_cache_with_ttl, lookup_comment_cache, pick_word_of_the_day, prune_expired_cache,
    record_history, rename_wordbook_tag, save_json, save_wordbook, store_cache_entry_with_mode,
    upsert_wordbook_entry,
};
use crate::text_proc::{
    CommentBlock, ExtractedTarget, apply_ignore_regexp, apply_ipynb_translations,
    chunk_document_for_translation, extract_all_comments, extract_comment_block_at,
    extract_comment_block_strictly_at, extract_editor_target_with_options,
    extract_ipynb_markdown_cells, generate_replace_candidates_ext, preserve_format_wrapper,
    protect_inline_tags, restore_inline_tags, split_identifier_with_separators,
    strip_comment_decorators,
};
use crate::tts::{PendingEdgeTts, TtsSynthesis};
use openidea_plugin::hover::{Document as HoverDocument, Hover, HoverProvider};
use openidea_plugin::language_features::{Document as LangDocument, HoverAction, HoverActions};
use openidea_plugin::providers::{CodeAction, Document as ProviderDocument, Providers};
use openidea_plugin::search::{SearchItem, SearchPage, SearchProvider, SearchTarget};
use openidea_plugin::views::{TabBadge, TabPlacement, View, ViewEvent, Viewport, Views, WebTab};
use openidea_plugin::{
    Appearance, CardAction, ContentAction, ContentDiff, ContentTab, ContentTabAction,
    ContentTabReply, Context, DecorationColors, DecorationFont, DecorationFontFamily,
    DecorationFontStyle, Error, Event, EventKind, FileDialog, FileFilter, FontDecoration,
    Invocation, LogLevel, NotificationAction, NotificationLevel, PickItem, Plugin, Position,
    Range, RunAnything, RunAnythingItem, StatusItem, StatusMenuEntry, TextEdit, TextEditor,
    host, register_plugin,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};

pub const VIEW: &str = "translation";
pub const VIEW_DOC_TAB: &str = "translation-doc-tab";
pub const VIEW_POPUP: &str = "translation-popup";
pub const VIEW_DIALOG_QUICK: &str = "quick-translate";
pub const VIEW_DIALOG_WOTD: &str = "word-of-the-day";
const WOTD_TIMER_ID: &str = "translation-wotd-reminder";
const RENDERED_DOC_TASK_ID: &str = "translation-rendered-doc";
const RENDERED_DOC_TIMER_ID: &str = "translation-rendered-doc-step";
const RENDERED_DOC_STEP_DELAY_MS: u32 = 250;
const CALL_BUDGET_MARGIN_MS: u32 = 800;
const DEFAULT_INLINE_COLOR_LIGHT: &str = "#2e7d32";
const DEFAULT_INLINE_COLOR_DARK: &str = "#85c46c";
pub const STATUS_ID: &str = "translation";
pub const DECORATION_SET_COMMENTS: &str = "translation-comments";
const MAX_TRANSLATE_BYTES: usize = 32_768;

fn call_budget_low(margin_ms: u32) -> bool {
    let budget = host::call_budget();
    budget.interrupt_ms <= margin_ms || budget.answer_ms.is_some_and(|ms| ms <= margin_ms)
}

fn resolve_inline_annotation_color(cfg: &TranslationConfig) -> String {
    let custom = cfg.inline_annotation_color.trim();
    if !custom.is_empty() && !custom.eq_ignore_ascii_case("#6A9955") {
        return custom.to_owned();
    }
    match host::appearance() {
        Appearance::Light => DEFAULT_INLINE_COLOR_LIGHT.to_owned(),
        Appearance::Dark => DEFAULT_INLINE_COLOR_DARK.to_owned(),
    }
}

struct PendingRenderedDocItem {
    key: String,
    path: String,
    html: String,
    token: String,
    protected: crate::rendered_doc::ProtectedHtml,
}

struct RenderedDocJob {
    task: Option<host::Task>,
    queue: VecDeque<PendingRenderedDocItem>,
    completed: u32,
    total: u32,
}

#[derive(Clone, Debug)]
struct TargetContext {
    path: String,
    range: Range,
    version: u64,
}

#[derive(Clone, Debug)]
enum PendingAction {
    Translate {
        raw_text: String,
        query_text: String,
        source_pref: String,
        target_pref: String,
        engine: EngineId,
    },
    Tts {
        text: String,
        lang: Option<String>,
        accent: Option<String>,
    },
    TestConnection {
        engine: EngineId,
    },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TranslatedCommentItem {
    start_line: u32,
    end_line: u32,
    original: String,
    translation: String,
}

#[derive(Clone, Debug)]
struct ContentTabSource {
    original_text: String,
    path: String,
    version: u64,
}

#[derive(Default)]
pub struct TranslationPlugin {
    cache: Vec<CacheEntry>,
    hover_docs: hover_docs::HoverTranslations,
    cache_loaded: bool,
    pending_request: Option<PendingAction>,
    pending_binding_target: Option<String>,
    pending_tts: HashMap<u64, PendingEdgeTts>,
    annotated_files: HashSet<String>,
    content_tab_sources: HashMap<String, ContentTabSource>,
    last_result: Option<TranslationResult>,
    last_target: Option<TargetContext>,
    startup_wotd_shown: bool,
    popup_visible: bool,
    popup_anchor: Option<&'static str>,
    open_doc_tabs: Vec<String>,
    last_doc_result: Option<Value>,
    pretranslated_files: HashMap<String, u64>,
    pretranslate_failed_until_ms: u64,
    wotd_interval_minutes: u32,
    wotd_timer_bound_to_window: bool,
    last_doc_failed: bool,
    rendered_docs: crate::rendered_doc::RenderedDocs,
    rendered_doc_job: Option<RenderedDocJob>,
}

impl TranslationPlugin {
    fn broadcast_view_and_tabs(&self, raw: &str) {
        let _ = host::post_view_message(VIEW, raw);
        for key in &self.open_doc_tabs {
            let _ = host::post_tab_message(VIEW_DOC_TAB, key, raw);
        }
    }

    fn sync_wotd_schedule(cfg: &TranslationConfig) {
        if cfg.word_of_the_day_interval_minutes > 0 {
            let delay_ms = (u64::from(cfg.word_of_the_day_interval_minutes) * 60_000)
                .clamp(60_000, 86_400_000) as u32;
            let _ = host::schedule(WOTD_TIMER_ID, delay_ms);
        } else {
            host::cancel_schedule(WOTD_TIMER_ID);
        }
    }

    fn short_lang_badge(lang: &str) -> String {
        lang.trim()
            .split(['-', '_'])
            .next()
            .unwrap_or("")
            .chars()
            .filter(|c| !c.is_control())
            .take(4)
            .collect::<String>()
            .to_ascii_uppercase()
    }

    fn sanitize_tooltip(s: &str) -> String {
        let mut out = String::new();
        for ch in s.chars().filter(|c| !c.is_control()) {
            if out.len() + ch.len_utf8() > 128 {
                break;
            }
            out.push(ch);
        }
        out
    }

    fn wotd_setting_changed(data: &str) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return false;
        };
        let arr = v
            .as_array()
            .or_else(|| v.get("keys").and_then(Value::as_array));
        arr.is_some_and(|keys| {
            keys.iter().filter_map(Value::as_str).any(|k| {
                k == "wordOfTheDayIntervalMinutes"
                    || k.ends_with(".wordOfTheDayIntervalMinutes")
            })
        })
    }

    fn maybe_bind_wotd_to_window(&mut self, cfg: &TranslationConfig) {
        if cfg.word_of_the_day_interval_minutes > 0 && !self.wotd_timer_bound_to_window {
            Self::sync_wotd_schedule(cfg);
            self.wotd_timer_bound_to_window = true;
        }
    }

    fn sync_doc_tab_badge(&self, tone: TabBadge, text: Option<&str>, tooltip: Option<&str>) {
        let clean_tip = tooltip.map(Self::sanitize_tooltip);
        for key in &self.open_doc_tabs {
            let _ = host::set_web_tab_badge(
                VIEW_DOC_TAB,
                key,
                tone,
                text,
                clean_tip.as_deref(),
            );
        }
    }

    fn open_editor_tab(&mut self, tab: &str, cfg: &TranslationConfig) -> Result<(), Error> {
        let norm_tab = match tab.trim() {
            "document" | "wordbook" | "history" | "engines" => tab.trim(),
            _ => "translate",
        };
        let key = "main".to_owned();
        let title = if cfg.is_zh() { "翻译" } else { "Translation" };
        let mut wt = WebTab::new(VIEW_DOC_TAB, &key, title);
        wt.placement = TabPlacement::BesideRight;
        wt.params = Some(json!({ "tab": norm_tab }).to_string());
        host::open_web_tab(&wt)?;
        let was_open = self.open_doc_tabs.iter().any(|k| k == &key);
        if !was_open {
            self.open_doc_tabs.push(key.clone());
        }
        if self.last_doc_failed {
            self.sync_doc_tab_badge(
                TabBadge::Danger,
                None,
                Some(if cfg.is_zh() {
                    "文档翻译失败"
                } else {
                    "Document translation failed"
                }),
            );
        } else if let Some(target_lang) = self
            .last_doc_result
            .as_ref()
            .and_then(|v| v.get("targetLang").and_then(Value::as_str))
        {
            let short = Self::short_lang_badge(target_lang);
            let tooltip = if cfg.is_zh() {
                format!("文档已翻译 ({target_lang})")
            } else {
                format!("Document translated ({target_lang})")
            };
            self.sync_doc_tab_badge(
                TabBadge::Success,
                (!short.is_empty()).then_some(short.as_str()),
                Some(&tooltip),
            );
        }
        let mut cfg_copy = cfg.clone();
        if was_open {
            let payload = self.build_full_state_payload(VIEW_DOC_TAB, &mut cfg_copy);
            let _ = host::post_tab_message(VIEW_DOC_TAB, &key, &payload);
            let nav = json!({ "op": "navigate", "tab": norm_tab }).to_string();
            let _ = host::post_tab_message(VIEW_DOC_TAB, &key, &nav);
        }
        Ok(())
    }

    fn update_wordbook_badge(&self, count: usize) {
        let badge = (count > 0).then(|| count.to_string());
        let _ = host::set_view_badge(VIEW, badge.as_deref());
    }

    fn pick_near_doc(
        title: &str,
        path: &str,
        line: u32,
        items: &[PickItem],
    ) -> Result<Option<String>, Error> {
        match host::pick_at(title, path, line, items) {
            Ok(picked) => Ok(picked),
            Err(_) => host::pick(title, items),
        }
    }

    fn pick_near_caret(
        &self,
        title: &str,
        ctx: Option<&Invocation>,
        items: &[PickItem],
    ) -> Result<Option<String>, Error> {
        if let Some(editor) = ctx.and_then(|c| c.editor()) {
            let line = editor
                .selections()
                .ok()
                .and_then(|sels| sels.first().map(|s| s.start.line))
                .unwrap_or(0);
            let path = editor.path();
            if !path.is_empty() {
                return Self::pick_near_doc(title, &path, line, items);
            }
        }
        if let Some(ref target) = self.last_target {
            return Self::pick_near_doc(title, &target.path, target.range.start.line, items);
        }
        host::pick(title, items)
    }

    fn ensure_cache(&mut self, ttl_hours: u64) {
        if !self.cache_loaded {
            self.cache = load_cache();
            if prune_expired_cache(&mut self.cache, ttl_hours) {
                let _ = save_json(storage::KEY_CACHE, &self.cache);
            }
            self.cache_loaded = true;
        }
    }

    fn translate_cached_or_live(
        &mut self,
        raw_text: &str,
        query_text: &str,
        source_pref: &str,
        target_pref: &str,
        engine: EngineId,
        cfg: &TranslationConfig,
    ) -> Result<TranslationResult, Error> {
        self.translate_cached_or_live_ext(
            raw_text,
            query_text,
            source_pref,
            target_pref,
            engine,
            cfg,
            false,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn translate_cached_or_live_ext(
        &mut self,
        raw_text: &str,
        query_text: &str,
        source_pref: &str,
        target_pref: &str,
        engine: EngineId,
        cfg: &TranslationConfig,
        is_document: bool,
        record_to_history: bool,
    ) -> Result<TranslationResult, Error> {
        self.ensure_cache(cfg.cache_ttl_hours);
        if query_text.trim().is_empty() {
            return Err(Error::Invalid("Nothing to translate".into()));
        }
        if query_text.len() > MAX_TRANSLATE_BYTES {
            return Err(Error::Invalid(format!(
                "Selection exceeds {} KiB limit",
                MAX_TRANSLATE_BYTES / 1024
            )));
        }

        let last_tgt = config::last_target_language();
        let (resolved_src, resolved_tgt) = resolve_lang_pair_with_strategy(
            query_text,
            source_pref,
            target_pref,
            &cfg.primary_language,
            &cfg.secondary_language,
            &cfg.target_language_selection,
            last_tgt.as_deref(),
        );
        let mode_key = if is_document { "doc" } else { "text" };

        if cfg.cache_enabled
            && let Some(mut hit) = lookup_cache_with_ttl(
                &mut self.cache,
                engine.as_str(),
                &resolved_src,
                &resolved_tgt,
                mode_key,
                query_text,
                cfg.cache_ttl_hours,
            )
        {
            hit.original_text = raw_text.to_owned();
            if record_to_history {
                self.last_result = Some(hit.clone());
            }
            return Ok(hit);
        }

        let res = translate_with_engine_mode(
            engine,
            raw_text,
            query_text,
            &resolved_src,
            &resolved_tgt,
            cfg,
            is_document,
        )?;
        if cfg.cache_enabled {
            store_cache_entry_with_mode(
                &mut self.cache,
                engine.as_str(),
                &resolved_src,
                &resolved_tgt,
                mode_key,
                &res,
            );
        }
        if record_to_history {
            let _ = record_history(&res, cfg.max_history_items);
            self.last_result = Some(res.clone());
        }
        Ok(res)
    }

    fn post_result_to_view(&self, res: &TranslationResult, cfg: &TranslationConfig) {
        let candidates = generate_replace_candidates_ext(
            &res.translation,
            &res.alternatives,
            &cfg.preferred_naming_style,
            cfg.strip_articles_in_identifier,
            &cfg.separators,
        );
        let wordbook = load_wordbook();
        let in_wordbook =
            find_wordbook(&wordbook, &res.original_text, Some(&res.query_text)).is_some();
        let history = load_history();
        let payload = json!({
            "op": "translation-result",
            "result": res,
            "candidates": candidates,
            "inWordbook": in_wordbook,
            "history": history,
            "cacheCount": self.cache.len(),
        });
        let raw = payload.to_string();
        self.broadcast_view_and_tabs(&raw);
        let _ = host::post_view_message(VIEW_DIALOG_QUICK, &raw);
        let _ = host::post_view_message(
            VIEW_POPUP,
            &json!({
                "op": "popup-result",
                "result": res,
                "anchor": self.popup_anchor.unwrap_or("bottom-right"),
                "popupConfig": cfg.popup_config_json(),
            })
            .to_string(),
        );
    }

    fn set_popup_visible(&mut self, visible: bool) {
        self.popup_visible = visible;
        if !visible {
            self.popup_anchor = None;
        }
        let _ = host::set_context("popupVisible", visible);
    }

    fn show_translation_popup(
        &mut self,
        res: &TranslationResult,
        anchor: &'static str,
        cfg: &TranslationConfig,
    ) {
        self.popup_anchor = Some(anchor);
        self.set_popup_visible(true);
        let _ = host::reveal_view(VIEW_POPUP);
        let _ = host::post_view_message(
            VIEW_POPUP,
            &json!({
                "op": "popup-result",
                "result": res,
                "anchor": anchor,
                "popupConfig": cfg.popup_config_json(),
            })
            .to_string(),
        );
    }

    fn build_full_state_payload(&mut self, view_id: &str, cfg: &mut TranslationConfig) -> String {
        self.ensure_cache(cfg.cache_ttl_hours);
        let wordbook = load_wordbook();
        let history = load_history();
        let snap: ConfigSnapshot = cfg.snapshot();
        let wotd = pick_word_of_the_day(&wordbook).cloned();
        let (last_candidates, in_wordbook) = if let Some(ref res) = self.last_result {
            (
                generate_replace_candidates_ext(
                    &res.translation,
                    &res.alternatives,
                    &cfg.preferred_naming_style,
                    cfg.strip_articles_in_identifier,
                    &cfg.separators,
                ),
                find_wordbook(&wordbook, &res.original_text, Some(&res.query_text)).is_some(),
            )
        } else {
            (Vec::new(), false)
        };
        json!({
            "op": "init-state",
            "view": view_id,
            "config": snap,
            "languages": LANGUAGES,
            "wordbook": wordbook,
            "history": history,
            "cacheCount": self.cache.len(),
            "lastResult": self.last_result,
            "lastCandidates": last_candidates,
            "inWordbook": in_wordbook,
            "wordOfTheDay": wotd,
        })
        .to_string()
    }

    fn post_full_state_for_view(&mut self, view_id: &str, cfg: &TranslationConfig) {
        let mut cfg_copy = cfg.clone();
        let raw = self.build_full_state_payload(view_id, &mut cfg_copy);
        let _ = host::post_view_message(view_id, &raw);
    }

    fn post_full_state(&mut self, cfg: &TranslationConfig) {
        self.post_full_state_for_view(VIEW, cfg);
    }

    fn post_config_only(&self, cfg: &TranslationConfig) {
        let raw = json!({
            "op": "config",
            "config": cfg.snapshot(),
            "cacheCount": self.cache.len(),
        })
        .to_string();
        self.broadcast_view_and_tabs(&raw);
    }

    fn post_error_to_view(&self, op: &str, err: &Error) {
        let raw = json!({
            "op": "error",
            "sourceOp": op,
            "message": err.to_string(),
        })
        .to_string();
        self.broadcast_view_and_tabs(&raw);
    }

    fn dispatch_tts(
        &mut self,
        text: &str,
        lang: Option<&str>,
        accent: Option<&str>,
        cfg: &TranslationConfig,
    ) -> Result<(), Error> {
        match tts::synthesize_with_ws(text, lang, accent, cfg)? {
            TtsSynthesis::Ready(audio) => {
                let _ = host::post_view_message(
                    VIEW,
                    &json!({ "op": "tts-audio", "audio": audio }).to_string(),
                );
            }
            TtsSynthesis::PendingEdge(pending) => {
                self.pending_tts.insert(pending.ws.id(), pending);
            }
        }
        Ok(())
    }

    fn notify_permission_retry(
        &mut self,
        action: PendingAction,
        capability: &str,
        cfg: &TranslationConfig,
    ) {
        self.pending_request = Some(action);
        let zh = cfg.is_zh();
        let title = if zh { "需要网络访问权限" } else { "Network Permission Needed" };
        let body = if zh {
            format!("访问 {capability} 需要您授权。点击下方按钮触发授权并重试。")
        } else {
            format!("Access to {capability} requires approval. Click below to authorize and retry.")
        };
        let label = if zh { "授权并重试" } else { "Allow & Retry" };
        let _ = host::notify_with_actions(
            NotificationLevel::Warning,
            title,
            &body,
            &[
                NotificationAction::new(label, "retry-pending-request"),
                NotificationAction::new(
                    if zh { "权限设置..." } else { "Permissions…" },
                    "open-permissions",
                ),
            ],
        );
    }

    fn notify_endpoint_key_setup_required(
        &mut self,
        target_id: &'static str,
        secret_name: &str,
        target_origin: &str,
        legacy_secret_present: bool,
        legacy_secret_name: &str,
        cfg: &TranslationConfig,
    ) {
        self.pending_binding_target = Some(target_id.to_owned());
        let zh = cfg.is_zh();
        let title = if zh {
            "需要为当前端点配置独立 API 密钥"
        } else {
            "Endpoint API Key Setup Required"
        };
        let body = match (zh, legacy_secret_present) {
            (true, true) => format!(
                "端点 `{target_origin}` 需要独立密钥槽 `{secret_name}`。旧共享密钥 `{legacy_secret_name}` 不再跨来源复用；请点击下方按钮为 `{target_origin}` 显式配置 API 密钥。"
            ),
            (true, false) => format!(
                "端点 `{target_origin}` 尚未在独立密钥槽 `{secret_name}` 中配置 API 密钥。点击下方按钮为该端点保存密钥。"
            ),
            (false, true) => format!(
                "Endpoint `{target_origin}` requires its own secret slot `{secret_name}`. Legacy shared secret `{legacy_secret_name}` is no longer reused across origins; click below to explicitly configure a key for `{target_origin}`."
            ),
            (false, false) => format!(
                "Endpoint `{target_origin}` has no API key configured in slot `{secret_name}`. Click below to configure an API key for this origin."
            ),
        };
        let label = if zh { "配置端点密钥..." } else { "Configure API Key..." };
        let _ = host::notify_with_actions(
            NotificationLevel::Warning,
            title,
            &body,
            &[NotificationAction::new(label, "bind-endpoint-key")],
        );
    }

    fn maybe_notify_binding_for_engine(&mut self, engine: EngineId, cfg: &TranslationConfig) {
        let (target_id, check) = match engine {
            EngineId::Openai => ("openai", Some(cfg.inspect_openai_secret())),
            EngineId::Deepl => ("deepl", Some(cfg.inspect_deepl_secret())),
            EngineId::Microsoft if cfg.microsoft_mode == "azure" => {
                ("microsoft", Some(cfg.inspect_microsoft_azure_secret()))
            }
            _ => ("", None),
        };
        if let Some(EndpointSecretCheck::MissingSecret {
            secret_name,
            origin,
            legacy_secret_present,
            legacy_secret_name,
        }) = check
        {
            self.notify_endpoint_key_setup_required(
                target_id,
                &secret_name,
                &origin,
                legacy_secret_present,
                legacy_secret_name,
                cfg,
            );
        }
    }

    fn maybe_notify_binding_for_tts(&mut self, cfg: &TranslationConfig) {
        if cfg.tts_engine == TtsEngineId::Openai
            && let EndpointSecretCheck::MissingSecret {
                secret_name,
                origin,
                legacy_secret_present,
                legacy_secret_name,
            } = cfg.inspect_openai_tts_secret()
        {
            self.notify_endpoint_key_setup_required(
                "openai-tts",
                &secret_name,
                &origin,
                legacy_secret_present,
                legacy_secret_name,
                cfg,
            );
        }
    }

    fn handle_bind_endpoint_key(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let zh = cfg.is_zh();
        let targets = cfg.binding_targets();
        let explicit_arg = arg.map(str::trim).filter(|s| !s.is_empty());

        let target_missing = |t: &config::EndpointBindingTarget| {
            let check = match t.id {
                "openai-tts" => cfg.inspect_openai_tts_secret(),
                _ => config::inspect_endpoint_secret(
                    t.secret_group,
                    t.legacy_secret_name,
                    &t.url,
                    t.allow_keyless_loopback,
                ),
            };
            matches!(check, EndpointSecretCheck::MissingSecret { .. })
        };

        let chosen = if let Some(raw) = explicit_arg {
            let lower = raw.to_ascii_lowercase();
            let mapped = match lower.as_str() {
                "openai" | "openai-key" | "openai-api-key" => Some("openai"),
                "openai-tts" | "openai-tts-key" | "openai-tts-api-key" => Some("openai-tts"),
                "deepl" | "deepl-key" | "deepl-api-key" => Some("deepl"),
                "microsoft" | "microsoft-key" | "microsoft-api-key" => Some("microsoft"),
                _ => None,
            };
            let target_id = mapped.ok_or_else(|| {
                Error::Invalid(format!(
                    "Unknown endpoint key target `{raw}` (expected openai, openai-tts, deepl, or microsoft)"
                ))
            })?;
            targets
                .into_iter()
                .find(|t| t.id == target_id)
                .ok_or_else(|| Error::Invalid("No endpoint key target available".into()))?
        } else if let Some(pending_id) = self.pending_binding_target.clone() {
            targets
                .iter()
                .find(|t| t.id == pending_id && target_missing(t))
                .or_else(|| targets.iter().find(|t| t.id == pending_id))
                .cloned()
                .ok_or_else(|| Error::Invalid("No endpoint key target available".into()))?
        } else {
            let needing: Vec<_> = targets
                .iter()
                .filter(|t| target_missing(t))
                .cloned()
                .collect();
            let active_id = match cfg.engine {
                EngineId::Openai => Some("openai"),
                EngineId::Deepl => Some("deepl"),
                EngineId::Microsoft if cfg.microsoft_mode == "azure" => Some("microsoft"),
                _ if cfg.tts_engine == TtsEngineId::Openai => Some("openai-tts"),
                _ => None,
            };
            if needing.len() == 1 {
                needing.into_iter().next().unwrap()
            } else if needing.len() > 1 {
                if let Some(id) = active_id
                    && let Some(t) = needing.iter().find(|t| t.id == id)
                {
                    t.clone()
                } else {
                    let items: Vec<PickItem> = needing
                        .iter()
                        .map(|t| {
                            PickItem::new(t.id, if zh { t.label_zh } else { t.label_en })
                                .description(&format!("{} -> {}", t.secret_group, t.url))
                        })
                        .collect();
                    let title = if zh {
                        "选择要配置密钥的端点"
                    } else {
                        "Select Endpoint to Configure API Key"
                    };
                    let Some(picked) = self.pick_near_caret(title, Some(ctx), &items)? else {
                        return Ok(None);
                    };
                    needing
                        .into_iter()
                        .find(|t| t.id == picked)
                        .ok_or_else(|| Error::Invalid("Invalid endpoint selection".into()))?
                }
            } else if let Some(id) = active_id {
                targets
                    .into_iter()
                    .find(|t| t.id == id)
                    .ok_or_else(|| Error::Invalid("No endpoint key target available".into()))?
            } else {
                targets
                    .into_iter()
                    .find(|t| t.id == "openai")
                    .ok_or_else(|| Error::Invalid("No endpoint key target available".into()))?
            }
        };

        let parsed = config::parse_exact_origin(&chosen.url)?;
        if !parsed.is_https {
            if chosen.allow_keyless_loopback && parsed.is_loopback {
                return Err(Error::Invalid(if zh {
                    format!(
                        "本机回环明文地址 `{}` 默认免密钥运行，不会携带 API 密钥；如需发送密钥请改用 HTTPS。",
                        parsed.origin
                    )
                } else {
                    format!(
                        "Loopback plain-HTTP endpoint `{}` runs keyless and will not carry API keys. Use HTTPS if credentials are required.",
                        parsed.origin
                    )
                }));
            }
            return Err(Error::Invalid(if zh {
                format!(
                    "端点 `{}` 必须使用 HTTPS 才能保存并发送凭据（密钥组 `{}`）。",
                    parsed.origin, chosen.secret_group
                )
            } else {
                format!(
                    "Endpoint `{}` must use HTTPS before storing credentials in `{}`.",
                    parsed.origin, chosen.secret_group
                )
            }));
        }

        let (slot_name, _) = config::endpoint_secret_slot(chosen.secret_group, &chosen.url)?;
        let already_set = host::secret_is_set(&slot_name);
        if already_set {
            let items = vec![
                PickItem::new(
                    "set",
                    if zh {
                        "更新 / 替换该端点的 API 密钥"
                    } else {
                        "Set / Replace API Key for This Origin"
                    },
                )
                .description(&format!("{} ({slot_name})", parsed.origin)),
                PickItem::new(
                    "remove",
                    if zh {
                        "移除该端点的已保存密钥"
                    } else {
                        "Remove Saved API Key for This Origin"
                    },
                )
                .description(&slot_name),
            ];
            let title = if zh {
                format!("管理端点密钥 — {}", parsed.origin)
            } else {
                format!("Manage Endpoint API Key — {}", parsed.origin)
            };
            let Some(action) = self.pick_near_caret(&title, Some(ctx), &items)? else {
                return Ok(Some(if zh {
                    "已取消：端点密钥未更改。".into()
                } else {
                    "Cancelled — endpoint API key unchanged.".into()
                }));
            };
            if action == "remove" {
                let confirm_title = if zh {
                    "确认移除该端点的 API 密钥？"
                } else {
                    "Remove Endpoint API Key?"
                };
                let confirm_body = if zh {
                    format!("将从系统钥匙串中移除 `{slot_name}`（对应来源 `{}`）。", parsed.origin)
                } else {
                    format!("This removes `{slot_name}` for origin `{}` from your keychain.", parsed.origin)
                };
                if !host::confirm(confirm_title, &confirm_body)? {
                    return Ok(Some(if zh {
                        "已取消：端点密钥未更改。".into()
                    } else {
                        "Cancelled — endpoint API key unchanged.".into()
                    }));
                }
                host::secret_delete(&slot_name)?;
                self.pending_binding_target = None;
                let updated = TranslationConfig::load();
                refresh_status_menu(&updated);
                self.post_config_only(&updated);
                return Ok(Some(if zh {
                    format!("已移除 `{}` 的端点密钥（`{slot_name}`）。", parsed.origin)
                } else {
                    format!("Removed endpoint API key `{slot_name}` for `{}`.", parsed.origin)
                }));
            }
        }

        let legacy_present = host::secret_is_set(chosen.legacy_secret_name);
        let prompt = match (zh, legacy_present) {
            (true, true) => format!(
                "输入 `{}` 的 API 密钥（独立保存到钥匙串槽位 `{slot_name}`；旧共享密钥 `{}` 不会自动迁移，且此密钥仅发送到 `{}`）",
                parsed.origin, chosen.legacy_secret_name, parsed.origin
            ),
            (true, false) => format!(
                "输入 `{}` 的 API 密钥（将独立保存到钥匙串槽位 `{slot_name}`，仅发送到该 HTTPS 来源）",
                parsed.origin
            ),
            (false, true) => format!(
                "Enter API key for `{}` (stored in isolated keychain slot `{slot_name}`; legacy shared `{}` is not reused and this key is sent only to `{}`)",
                parsed.origin, chosen.legacy_secret_name, parsed.origin
            ),
            (false, false) => format!(
                "Enter API key for `{}` (stored in isolated keychain slot `{slot_name}` and sent only to this HTTPS origin)",
                parsed.origin
            ),
        };
        let Some(raw_key) = host::input(&prompt, None)? else {
            return Ok(Some(if zh {
                "已取消：端点密钥未更改。".into()
            } else {
                "Cancelled — endpoint API key unchanged.".into()
            }));
        };
        let trimmed_key = raw_key.trim();
        if trimmed_key.is_empty() {
            return Err(Error::Invalid(if zh {
                "API 密钥不能为空。".into()
            } else {
                "API key cannot be empty.".into()
            }));
        }
        if trimmed_key.contains('\r') || trimmed_key.contains('\n') || trimmed_key.contains('\0') {
            return Err(Error::Invalid(if zh {
                "API 密钥包含非法换行或控制字符。".into()
            } else {
                "API key contains invalid newline or control characters.".into()
            }));
        }
        if trimmed_key.contains("{{secret:") {
            return Err(Error::Invalid(if zh {
                "API 密钥不能包含保留占位符 `{{secret:`。".into()
            } else {
                "API key must not contain reserved placeholder `{{secret:`.".into()
            }));
        }

        host::secret_set(&slot_name, trimmed_key)?;
        self.pending_binding_target = None;
        let updated = TranslationConfig::load();
        refresh_status_menu(&updated);
        self.post_config_only(&updated);
        Ok(Some(if zh {
            format!("已为 `{}` 保存独立端点密钥（槽位 `{slot_name}`）。", parsed.origin)
        } else {
            format!("Saved isolated endpoint API key for `{}` (slot `{slot_name}`).", parsed.origin)
        }))
    }

    fn extract_with_mode(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
        mode_override: Option<&str>,
    ) -> Result<(TextEditor, openidea_plugin::Document, ExtractedTarget), Error> {
        let editor = ctx
            .editor()
            .ok_or_else(|| Error::Invalid("No text editor is focused".into()))?;
        let doc = editor.document()?;
        let selections = editor.selections()?;
        let sel = selections.first().copied().unwrap_or_default();
        let mode = mode_override.unwrap_or(&cfg.auto_selection_mode);
        let target = extract_editor_target_with_options(
            &doc.text,
            sel,
            mode,
            cfg.auto_split_words,
            &cfg.separators,
            &cfg.ignore_regexp,
        )
        .ok_or_else(|| Error::Invalid("No word or text found at cursor".into()))?;
        self.last_target = Some(TargetContext {
            path: editor.path(),
            range: target.range,
            version: doc.version,
        });
        Ok((editor, doc, target))
    }

    fn extract_from_active_editor(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
    ) -> Result<(TextEditor, openidea_plugin::Document, ExtractedTarget), Error> {
        self.extract_with_mode(ctx, cfg, None)
    }

    fn handle_translate_command_with_mode(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
        mode_override: Option<&str>,
        engine_override: Option<EngineId>,
    ) -> Result<Option<String>, Error> {
        let (editor, _doc, target) = self.extract_with_mode(ctx, cfg, mode_override)?;
        let engine = engine_override.unwrap_or(cfg.engine);
        let res = self.translate_cached_or_live(
            &target.raw_text,
            &target.query_text,
            &cfg.source_language,
            &cfg.target_language,
            engine,
            cfg,
        )?;
        let anchor = resolve_popup_anchor(&cfg.popup_position, Some(&editor), Some(target.range));
        self.popup_anchor = Some(anchor);
        self.post_result_to_view(&res, cfg);
        self.show_translation_popup(&res, anchor, cfg);
        if cfg.tts_auto_play && target.query_text.chars().count() <= 80 {
            let _ = self.dispatch_tts(&target.query_text, Some(&res.source_lang), None, cfg);
        }
        Ok(None)
    }

    fn handle_translate_and_copy(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
    ) -> Result<Option<String>, Error> {
        let (_editor, _doc, target) = self.extract_from_active_editor(ctx, cfg)?;
        let res = self.translate_cached_or_live(
            &target.raw_text,
            &target.query_text,
            &cfg.source_language,
            &cfg.target_language,
            cfg.engine,
            cfg,
        )?;
        host::copy_to_clipboard(&res.translation)?;
        self.post_result_to_view(&res, cfg);
        let clipped = truncate_label(&res.translation, 48);
        Ok(Some(if cfg.is_zh() {
            format!("已翻译并复制：{clipped}")
        } else {
            format!("Translated & copied: {clipped}")
        }))
    }

    fn handle_translate_with_engine(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let chosen = if let Some(eng) = arg.and_then(EngineId::parse) {
            eng
        } else {
            let zh = cfg.is_zh();
            let items: Vec<PickItem> = EngineId::ALL
                .iter()
                .map(|e| {
                    let mark = if *e == cfg.engine {
                        if zh { "默认" } else { "Default" }
                    } else {
                        ""
                    };
                    let mut item = PickItem::new(e.as_str(), e.display_name(zh));
                    if !mark.is_empty() {
                        item = item.description(mark);
                    }
                    item
                })
                .collect();
            let title = if zh {
                "使用指定引擎翻译选区："
            } else {
                "Translate Selection with Engine:"
            };
            let Some(picked) = self.pick_near_caret(title, Some(ctx), &items)? else {
                return Ok(None);
            };
            EngineId::parse(&picked).ok_or_else(|| Error::Invalid("Invalid engine".into()))?
        };
        self.handle_translate_command_with_mode(ctx, cfg, None, Some(chosen))
    }

    fn handle_translate_clipboard(&mut self, cfg: &TranslationConfig) -> Result<Option<String>, Error> {
        let clip = host::read_clipboard()?;
        let raw_clip = clip.text.unwrap_or_default();
        let trimmed = raw_clip.trim();
        if trimmed.is_empty() {
            return Err(Error::Invalid(if cfg.is_zh() {
                "剪贴板中没有可翻译文本".into()
            } else {
                "Clipboard contains no text to translate".into()
            }));
        }
        let cleaned = apply_ignore_regexp(trimmed, &cfg.ignore_regexp);
        if cleaned.trim().is_empty() {
            return Err(Error::Invalid("Clipboard text stripped by ignoreRegExp".into()));
        }
        let query = if cfg.auto_split_words {
            split_identifier_with_separators(&cleaned, &cfg.separators)
                .unwrap_or_else(|| cleaned.clone())
        } else {
            cleaned
        };
        let res = self.translate_cached_or_live(
            trimmed,
            &query,
            &cfg.source_language,
            &cfg.target_language,
            cfg.engine,
            cfg,
        )?;
        let _ = host::reveal_view(VIEW);
        self.post_result_to_view(&res, cfg);
        Ok(None)
    }

    fn handle_word_of_the_day(&self, cfg: &TranslationConfig) -> Result<Option<String>, Error> {
        let zh = cfg.is_zh();
        let wordbook = load_wordbook();
        let Some(entry) = pick_word_of_the_day(&wordbook) else {
            return Ok(Some(if zh {
                "生词本暂无词汇，先收藏一些单词吧。".into()
            } else {
                "Word Book is empty — add words to see Word of the Day.".into()
            }));
        };
        let phonetic_part = if entry.phonetic.is_empty() {
            String::new()
        } else {
            format!(" /{}/", entry.phonetic.trim_matches('/'))
        };
        let title = if zh {
            format!("每日一词：{}{} ★", entry.word, phonetic_part)
        } else {
            format!("Word of the Day: {}{}", entry.word, phonetic_part)
        };
        let body = if entry.explains.is_empty() {
            entry.translation.clone()
        } else {
            format!("{} — {}", entry.translation, entry.explains[0])
        };
        let _ = host::notify_with_actions(
            NotificationLevel::Info,
            &title,
            &body,
            &[NotificationAction::new(
                if zh { "在生词本中查看" } else { "Open Word Book" },
                "open-wordbook",
            )
            .argument(&entry.word)],
        );
        let _ = host::post_view_message(
            VIEW,
            &json!({ "op": "word-of-the-day", "entry": entry }).to_string(),
        );
        Ok(None)
    }

    fn handle_replace_command(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
    ) -> Result<Option<String>, Error> {
        let editor = ctx
            .editor()
            .ok_or_else(|| Error::Invalid("No text editor is focused".into()))?;
        let doc = editor.document()?;
        let selections = editor.selections()?;
        if selections.is_empty() {
            return Err(Error::Invalid("No cursor or selection found".into()));
        }

        // Optional prompt to select target language before replacing
        let target_override = if cfg.select_target_language_before_replacement {
            let zh = cfg.is_zh();
            let items: Vec<PickItem> = LANGUAGES
                .iter()
                .filter(|l| l.code != "auto")
                .map(|l| {
                    PickItem::new(l.code, if zh { l.zh_name } else { l.en_name }).description(l.code)
                })
                .collect();
            let prompt = if zh {
                "替换前选择目标语言："
            } else {
                "Select Target Language for Replacement:"
            };
            match self.pick_near_caret(prompt, Some(ctx), &items)? {
                Some(code) => code,
                None => return Ok(None),
            }
        } else {
            cfg.target_language.clone()
        };

        let mut targets = Vec::new();
        if selections.len() == 1 {
            let sel = selections[0];
            let target = extract_editor_target_with_options(
                &doc.text,
                sel,
                &cfg.auto_selection_mode,
                cfg.auto_split_words,
                &cfg.separators,
                &cfg.ignore_regexp,
            )
            .ok_or_else(|| Error::Invalid("No word or text found at cursor".into()))?;
            targets.push(target);
        } else {
            for sel in &selections {
                if let Some(target) = extract_editor_target_with_options(
                    &doc.text,
                    *sel,
                    &cfg.auto_selection_mode,
                    cfg.auto_split_words,
                    &cfg.separators,
                    &cfg.ignore_regexp,
                ) {
                    targets.push(target);
                }
            }
            if targets.is_empty() {
                return Err(Error::Invalid("No words found at multi-cursor positions".into()));
            }
        }

        self.last_target = Some(TargetContext {
            path: editor.path(),
            range: targets[0].range,
            version: doc.version,
        });

        let mut edits = Vec::with_capacity(targets.len());
        let is_single = targets.len() == 1;

        for target in &targets {
            let slice_raw = doc
                .text_in(target.range)
                .unwrap_or(&target.raw_text)
                .to_owned();
            let (prefix, core_raw, suffix) = if cfg.keep_format {
                let (p, c, s) = preserve_format_wrapper(&slice_raw);
                (p.to_owned(), c.to_owned(), s.to_owned())
            } else {
                (String::new(), target.raw_text.clone(), String::new())
            };
            let cleaned = apply_ignore_regexp(&core_raw, &cfg.ignore_regexp);
            let query = if cfg.auto_split_words {
                split_identifier_with_separators(&cleaned, &cfg.separators)
                    .unwrap_or_else(|| cleaned.clone())
            } else {
                cleaned
            };

            let res = self.translate_cached_or_live(
                &core_raw,
                &query,
                &cfg.source_language,
                &target_override,
                cfg.engine,
                cfg,
            )?;
            if is_single {
                self.post_result_to_view(&res, cfg);
            }

            let candidates = generate_replace_candidates_ext(
                &res.translation,
                &res.alternatives,
                &cfg.preferred_naming_style,
                cfg.strip_articles_in_identifier,
                &cfg.separators,
            );
            if candidates.is_empty() {
                return Err(Error::Failed("Translation produced empty replacement".into()));
            }

            let chosen = if cfg.auto_replace || !is_single || candidates.len() == 1 {
                candidates[0].text.clone()
            } else {
                let items: Vec<PickItem> = candidates
                    .iter()
                    .map(|c| PickItem::new(&c.text, &c.text).description(&c.style))
                    .collect();
                let title = if cfg.is_zh() {
                    format!("替换 \"{}\" 为：", core_raw)
                } else {
                    format!("Replace \"{}\" with:", core_raw)
                };
                match self.pick_near_caret(&title, Some(ctx), &items)? {
                    Some(choice) => choice,
                    None => return Ok(None),
                }
            };

            edits.push(TextEdit {
                range: target.range,
                text: format!("{prefix}{chosen}{suffix}"),
            });
        }

        editor.apply_edits(doc.version, &edits)?;
        Ok(None)
    }

    fn handle_translate_doc_command(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let editor_opt = ctx.editor();
        let mut parsed_arg_line: Option<(u32, u32)> = None;
        let (raw, clean, range, doc_version) = if let Some(arg_str) = arg.map(str::trim).filter(|s| !s.is_empty()) {
            let raw_text = if let Ok(v) = serde_json::from_str::<Value>(arg_str)
                && let Some(r) = v.get("raw").and_then(Value::as_str)
            {
                let start_l = v.get("startLine").and_then(Value::as_u64).unwrap_or(0) as u32;
                let end_l = v.get("endLine").and_then(Value::as_u64).unwrap_or(u64::from(start_l)) as u32;
                parsed_arg_line = Some((start_l, end_l));
                r.to_owned()
            } else {
                arg_str.to_owned()
            };
            let clean_text = {
                let stripped = strip_comment_decorators(&raw_text);
                if stripped.is_empty() {
                    raw_text.trim().to_owned()
                } else {
                    stripped
                }
            };
            let (sl, el) = parsed_arg_line.unwrap_or((0, 0));
            let doc_info = editor_opt.as_ref().and_then(|ed| ed.document().ok());
            let version = doc_info.as_ref().map_or(0, |d| d.version);
            let rng = doc_info
                .as_ref()
                .and_then(|d| extract_comment_block_at(&d.text, Position::new(sl, 0)))
                .map_or_else(
                    || Range::new(Position::new(sl, 0), Position::new(el, 0)),
                    |b| b.range,
                );
            (raw_text, clean_text, rng, version)
        } else {
            let editor = editor_opt
                .as_ref()
                .ok_or_else(|| Error::Invalid("No text editor is focused".into()))?;
            let doc = editor.document()?;
            let selections = editor.selections()?;
            let sel = selections.first().copied().unwrap_or_default();

            let (raw_text, clean_text, rng) =
                if let Some(block) = extract_comment_block_at(&doc.text, sel.start) {
                    (block.raw_text, block.clean_text, block.range)
                } else if !sel.is_empty() {
                    let text = doc
                        .text_in(sel)
                        .ok_or_else(|| Error::Invalid("Invalid selection range".into()))?
                        .to_owned();
                    (text.clone(), text, sel)
                } else {
                    return Err(Error::Invalid(
                        "Place the cursor inside a comment/doc block or select documentation text"
                            .into(),
                    ));
                };
            (raw_text, clean_text, rng, doc.version)
        };

        let cleaned = apply_ignore_regexp(&clean, &cfg.ignore_regexp);
        let protected = if cfg.preserve_inline_tags_in_doc {
            Some(protect_inline_tags(&cleaned))
        } else {
            None
        };
        let query = protected
            .as_ref()
            .map_or(cleaned.as_str(), |p| p.text.as_str());

        let mut res = self.translate_cached_or_live_ext(
            &raw,
            query,
            &cfg.source_language,
            &cfg.target_language,
            cfg.engine,
            cfg,
            true,
            true,
        )?;
        if let Some(prot) = &protected {
            res.translation = restore_inline_tags(&res.translation, &prot.tags);
            res.query_text = cleaned.clone();
        }
        if cfg.cache_enabled && query != cleaned {
            let last_tgt = config::last_target_language();
            let (resolved_src, resolved_tgt) = resolve_lang_pair_with_strategy(
                &cleaned,
                &cfg.source_language,
                &cfg.target_language,
                &cfg.primary_language,
                &cfg.secondary_language,
                &cfg.target_language_selection,
                last_tgt.as_deref(),
            );
            let mut clean_res = res.clone();
            clean_res.original_text = raw.clone();
            clean_res.query_text = cleaned.clone();
            store_cache_entry_with_mode(
                &mut self.cache,
                cfg.engine.as_str(),
                &resolved_src,
                &resolved_tgt,
                "doc",
                &clean_res,
            );
        }

        let editor_path = editor_opt
            .as_ref()
            .map_or_else(|| "comment".to_owned(), TextEditor::path);
        if editor_opt.is_some() {
            self.last_target = Some(TargetContext {
                path: editor_path.clone(),
                range,
                version: doc_version,
            });
        }

        let anchor = resolve_popup_anchor(&cfg.popup_position, editor_opt.as_ref(), Some(range));
        let _ = host::reveal_view(VIEW);
        self.post_result_to_view(&res, cfg);
        self.show_translation_popup(&res, anchor, cfg);
        let _ = host::post_view_message(
            VIEW,
            &json!({
                "op": "doc-comment-result",
                "original": clean,
                "translation": res.translation,
                "sourceLang": res.source_lang,
                "targetLang": res.target_lang,
                "engine": res.engine,
            })
            .to_string(),
        );
        if cfg.open_doc_preview_tab && clean.lines().count() >= 4 {
            let content = if cfg.doc_bilingual_mode {
                format!("{clean}\n\n---\n\n{}", res.translation)
            } else {
                res.translation.clone()
            };
            let _ = host::open_content_tab(&ContentTab {
                key: format!("doc-comment:{editor_path}"),
                title: if cfg.is_zh() { "文档注释译文".into() } else { "Doc Comment Translation".into() },
                file_name: Some("doc-comment.md".into()),
                language: Some("markdown".into()),
                content,
                read_only: true,
                actions: vec![ContentAction {
                    id: "copy".into(),
                    label: if cfg.is_zh() { "复制译文" } else { "Copy" }.into(),
                    icon: None,
                    primary: true,
                    save: false,
                }],
            });
        }
        Ok(None)
    }

    fn handle_toggle_doc_annotations(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
    ) -> Result<Option<String>, Error> {
        if !cfg.show_doc_annotations {
            return Err(Error::Invalid(
                "Inline comment annotations are disabled in settings".into(),
            ));
        }
        let editor = ctx
            .editor()
            .ok_or_else(|| Error::Invalid("No text editor is focused".into()))?;
        let path = editor.path();

        if self.annotated_files.remove(&path) {
            let _ = host::set_font_decorations(&path, DECORATION_SET_COMMENTS, &[]);
            let _ = host::set_actionable_decorations(&path, DECORATION_SET_COMMENTS, &[]);
            let _ = host::set_styled_decorations(&path, DECORATION_SET_COMMENTS, &[]);
            let _ = host::set_decorations(&path, DECORATION_SET_COMMENTS, &[]);
            let msg = if cfg.is_zh() {
                "已隐藏行内注释翻译"
            } else {
                "Inline comment translations cleared"
            };
            let _ = host::post_view_message(
                VIEW,
                &json!({ "op": "doc-annotations-status", "active": false, "path": path })
                    .to_string(),
            );
            return Ok(Some(msg.into()));
        }

        let doc = editor.document()?;
        let blocks = extract_all_comments(&doc.text, 60);
        if blocks.is_empty() {
            return Ok(Some(if cfg.is_zh() {
                "当前文件未检测到注释块".into()
            } else {
                "No comment blocks found in the active file".into()
            }));
        }

        let (translated, paused_for_budget) = self.translate_comment_blocks(&blocks, cfg)?;
        if translated.is_empty() && paused_for_budget {
            return Ok(Some(if cfg.is_zh() {
                "调用时间预算不足，已暂停注释翻译".into()
            } else {
                "Paused comment translation to stay within call budget".into()
            }));
        }
        let fg_color = resolve_inline_annotation_color(cfg);
        let zh = cfg.is_zh();
        let decorations: Vec<FontDecoration> = translated
            .iter()
            .map(|item| {
                let single_line = item
                    .translation
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let clipped: String = single_line.chars().take(110).collect();
                let end_pos = blocks
                    .iter()
                    .find(|b| b.start_line == item.start_line)
                    .map_or_else(|| Position::new(item.end_line, 0), |b| b.range.end);
                FontDecoration {
                    range: Range::new(end_pos, end_pos),
                    style: "muted".into(),
                    hover: Some(format!(
                        "Translation ({}): {}",
                        cfg.engine.short_label(),
                        item.translation
                    )),
                    markdown_hover: Some(format!(
                        "**Translation ({})**\n\n{}",
                        cfg.engine.short_label(),
                        item.translation
                    )),
                    after: Some(format!("  // {clipped}")),
                    colors: Some(DecorationColors {
                        foreground: Some(fg_color.clone()),
                        background: None,
                    }),
                    actions: vec![
                        CardAction {
                            icon: None,
                            label: if zh { "打开面板" } else { "Open Panel" }.into(),
                            tooltip: None,
                            command: "open-panel".into(),
                            argument: None,
                        },
                        CardAction {
                            icon: None,
                            label: if zh { "详细翻译" } else { "Translate Doc" }.into(),
                            tooltip: None,
                            command: "translate-doc".into(),
                            argument: blocks
                                .iter()
                                .find(|b| b.start_line == item.start_line)
                                .map(|b| {
                                    json!({
                                        "raw": b.raw_text,
                                        "startLine": b.start_line,
                                        "endLine": b.end_line,
                                    })
                                    .to_string()
                                }),
                        },
                        CardAction {
                            icon: None,
                            label: if zh { "隐藏标注" } else { "Hide" }.into(),
                            tooltip: None,
                            command: "toggle-doc-annotations".into(),
                            argument: None,
                        },
                    ],
                    font: Some(DecorationFont {
                        family: Some(DecorationFontFamily::Ui),
                        size_percent: Some(92),
                        weight: None,
                        style: Some(DecorationFontStyle::Italic),
                    }),
                }
            })
            .collect();

        host::set_font_decorations(&path, DECORATION_SET_COMMENTS, &decorations)?;
        self.annotated_files.insert(path.clone());
        let _ = host::post_view_message(
            VIEW,
            &json!({
                "op": "doc-annotations-status",
                "active": true,
                "path": path,
                "items": translated,
                "paused": paused_for_budget,
            })
            .to_string(),
        );
        Ok(Some(if paused_for_budget {
            if cfg.is_zh() {
                format!(
                    "已为 {}/{} 条注释添加行内翻译（为避免超时已暂停）",
                    decorations.len(),
                    blocks.len()
                )
            } else {
                format!(
                    "Annotated {}/{} comment block(s) (paused to stay within call budget)",
                    decorations.len(),
                    blocks.len()
                )
            }
        } else if cfg.is_zh() {
            format!("已为 {} 条注释添加行内翻译", decorations.len())
        } else {
            format!("Annotated {} comment block(s)", decorations.len())
        }))
    }

    fn translate_comment_blocks(
        &mut self,
        blocks: &[CommentBlock],
        cfg: &TranslationConfig,
    ) -> Result<(Vec<TranslatedCommentItem>, bool), Error> {
        let task = host::begin_task(
            if cfg.is_zh() {
                "正在翻译文档注释..."
            } else {
                "Translating comments..."
            },
            true,
        );
        let total = blocks.len() as u32;
        let mut out = Vec::with_capacity(blocks.len());
        let mut paused_for_budget = false;
        for (idx, block) in blocks.iter().enumerate() {
            if task.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if call_budget_low(CALL_BUDGET_MARGIN_MS) {
                paused_for_budget = true;
                task.report(
                    idx as u32,
                    Some(total),
                    Some(if cfg.is_zh() {
                        "时间预算不足，已暂停"
                    } else {
                        "Paused to stay within call budget"
                    }),
                );
                break;
            }
            task.report(idx as u32, Some(total), None);
            let cleaned = apply_ignore_regexp(&block.clean_text, &cfg.ignore_regexp);
            let protected = if cfg.preserve_inline_tags_in_doc {
                Some(protect_inline_tags(&cleaned))
            } else {
                None
            };
            let query = protected
                .as_ref()
                .map_or(cleaned.as_str(), |p| p.text.as_str());
            let mut res = self.translate_cached_or_live_ext(
                &block.raw_text,
                query,
                &cfg.source_language,
                &cfg.target_language,
                cfg.engine,
                cfg,
                true,
                false,
            )?;
            if let Some(prot) = &protected {
                res.translation = restore_inline_tags(&res.translation, &prot.tags);
            }
            out.push(TranslatedCommentItem {
                start_line: block.start_line,
                end_line: block.end_line,
                original: block.clean_text.clone(),
                translation: res.translation,
            });
        }
        if !paused_for_budget {
            task.report(total, Some(total), None);
        }
        Ok((out, paused_for_budget))
    }

    fn translate_chunk_text(
        &mut self,
        core: &str,
        cfg: &TranslationConfig,
    ) -> Result<TranslationResult, Error> {
        let cleaned = apply_ignore_regexp(core, &cfg.ignore_regexp);
        let query_base = if cleaned.trim().is_empty() {
            core.to_owned()
        } else {
            cleaned
        };
        let protected = if cfg.preserve_inline_tags_in_doc {
            Some(protect_inline_tags(&query_base))
        } else {
            None
        };
        let query = protected
            .as_ref()
            .map_or(query_base.as_str(), |p| p.text.as_str());
        let mut res = self.translate_cached_or_live_ext(
            core,
            query,
            &cfg.source_language,
            &cfg.target_language,
            cfg.engine,
            cfg,
            true,
            false,
        )?;
        if let Some(prot) = &protected {
            res.translation = restore_inline_tags(&res.translation, &prot.tags);
        }
        Ok(res)
    }

    fn translate_document_inner(
        &mut self,
        text: &str,
        lang: &str,
        is_ipynb: bool,
        is_markdown: bool,
        cfg: &TranslationConfig,
    ) -> Result<(String, String, String, bool), Error> {
        let mut resolved_src = cfg.source_language.clone();
        let mut resolved_tgt = cfg.target_language.clone();
        let mut paused_for_budget = false;

        let translated_buf = if is_ipynb {
            let cells = extract_ipynb_markdown_cells(text).map_err(Error::Invalid)?;
            if cells.is_empty() {
                return Err(Error::Invalid(
                    "No Markdown or raw cells found in .ipynb notebook".into(),
                ));
            }
            let task = host::begin_task(
                if cfg.is_zh() {
                    "正在翻译 Jupyter Notebook 笔记本..."
                } else {
                    "Translating Jupyter Notebook..."
                },
                true,
            );
            let total = cells.len() as u32;
            let mut replacements = Vec::with_capacity(cells.len());
            for (idx, cell) in cells.iter().enumerate() {
                if task.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                if call_budget_low(CALL_BUDGET_MARGIN_MS) {
                    paused_for_budget = true;
                    task.report(
                        idx as u32,
                        Some(total),
                        Some(if cfg.is_zh() {
                            "时间预算不足，已保留剩余单元格原文"
                        } else {
                            "Paused to stay within call budget"
                        }),
                    );
                    break;
                }
                task.report(idx as u32, Some(total), None);
                let cell_chunks = chunk_document_for_translation(&cell.source, "markdown", 1_600);
                let mut cell_out = String::new();
                for c in cell_chunks {
                    if !c.translatable || c.text.trim().is_empty() {
                        cell_out.push_str(&c.text);
                        continue;
                    }
                    if paused_for_budget || call_budget_low(CALL_BUDGET_MARGIN_MS) {
                        paused_for_budget = true;
                        cell_out.push_str(&c.text);
                        continue;
                    }
                    let lws = c.text.len() - c.text.trim_start().len();
                    let tws = c.text.len() - c.text.trim_end().len();
                    let res = self.translate_chunk_text(c.text.trim(), cfg)?;
                    resolved_src = res.source_lang;
                    resolved_tgt = res.target_lang;
                    cell_out.push_str(&c.text[..lws]);
                    cell_out.push_str(&res.translation);
                    if tws > 0 {
                        cell_out.push_str(&c.text[c.text.len() - tws..]);
                    }
                }
                replacements.push((cell.cell_index, cell_out));
                if paused_for_budget {
                    break;
                }
            }
            if !paused_for_budget {
                task.report(total, Some(total), None);
            }
            apply_ipynb_translations(
                text,
                &replacements,
                cfg.doc_bilingual_mode,
                cfg.fold_original_in_doc,
            )
            .map_err(Error::Failed)?
        } else {
            let chunks = chunk_document_for_translation(text, lang, 1_800);
            let translatable_count = chunks
                .iter()
                .filter(|c| c.translatable && !c.text.trim().is_empty())
                .count() as u32;
            let task = host::begin_task(
                if cfg.is_zh() {
                    "正在翻译完整文档..."
                } else {
                    "Translating document..."
                },
                true,
            );

            let mut out_buf = String::with_capacity(text.len());
            let mut done = 0u32;

            for chunk in chunks {
                if task.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                if !chunk.translatable || chunk.text.trim().is_empty() {
                    out_buf.push_str(&chunk.text);
                    continue;
                }
                if paused_for_budget || call_budget_low(CALL_BUDGET_MARGIN_MS) {
                    if !paused_for_budget {
                        paused_for_budget = true;
                        task.report(
                            done,
                            Some(translatable_count.max(1)),
                            Some(if cfg.is_zh() {
                                "时间预算不足，已保留剩余段落原文"
                            } else {
                                "Paused to stay within call budget"
                            }),
                        );
                    }
                    out_buf.push_str(&chunk.text);
                    continue;
                }
                let leading_ws_len = chunk.text.len() - chunk.text.trim_start().len();
                let trailing_ws_len = chunk.text.len() - chunk.text.trim_end().len();
                let core = chunk.text.trim();
                let res = self.translate_chunk_text(core, cfg)?;
                resolved_src = res.source_lang;
                resolved_tgt = res.target_lang;
                out_buf.push_str(&chunk.text[..leading_ws_len]);
                if cfg.doc_bilingual_mode {
                    if is_markdown && cfg.fold_original_in_doc {
                        out_buf.push_str(&format!(
                            "<details>\n<summary>Original</summary>\n\n{core}\n\n</details>\n\n{}",
                            res.translation
                        ));
                    } else {
                        out_buf.push_str(&format!("{core}\n\n{}", res.translation));
                    }
                } else {
                    out_buf.push_str(&res.translation);
                }
                if trailing_ws_len > 0 {
                    out_buf.push_str(&chunk.text[chunk.text.len() - trailing_ws_len..]);
                }
                done += 1;
                task.report(done, Some(translatable_count.max(1)), None);
            }
            out_buf
        };

        Ok((translated_buf, resolved_src, resolved_tgt, paused_for_budget))
    }

    fn handle_translate_document(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
    ) -> Result<Option<String>, Error> {
        let editor = ctx
            .editor()
            .ok_or_else(|| Error::Invalid("No text editor is focused".into()))?;
        let doc = editor.document()?;
        let path = editor.path();
        let lang = editor.language();
        if doc.text.trim().is_empty() {
            return Err(Error::Invalid("The active document is empty".into()));
        }

        let is_ipynb = path.to_ascii_lowercase().ends_with(".ipynb");
        let is_markdown = lang.eq_ignore_ascii_case("markdown")
            || path.to_ascii_lowercase().ends_with(".md")
            || path.to_ascii_lowercase().ends_with(".mdx");

        self.sync_doc_tab_badge(
            TabBadge::Accent,
            None,
            Some(if cfg.is_zh() {
                "正在翻译文档…"
            } else {
                "Translating document..."
            }),
        );

        let (translated_buf, resolved_src, resolved_tgt, paused_for_budget) =
            match self.translate_document_inner(&doc.text, &lang, is_ipynb, is_markdown, cfg) {
                Ok(ok) => ok,
                Err(err) => {
                    self.last_doc_result = None;
                    self.last_doc_failed = true;
                    self.sync_doc_tab_badge(
                        TabBadge::Danger,
                        None,
                        Some(if cfg.is_zh() {
                            "文档翻译失败"
                        } else {
                            "Document translation failed"
                        }),
                    );
                    return Err(err);
                }
            };

        let base_name = path
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("document.txt");
        let tab_key = format!("doc-trans:{base_name}");
        self.content_tab_sources.insert(
            tab_key.clone(),
            ContentTabSource {
                original_text: doc.text.clone(),
                path: path.clone(),
                version: doc.version,
            },
        );

        let doc_payload = json!({
            "op": "doc-file-result",
            "fileName": base_name,
            "sourceLang": resolved_src,
            "targetLang": resolved_tgt,
            "bilingual": cfg.doc_bilingual_mode,
            "isIpynb": is_ipynb,
            "original": doc.text,
            "translation": translated_buf,
        });
        let doc_payload_str = doc_payload.to_string();
        self.last_doc_result = Some(doc_payload);
        self.last_doc_failed = false;

        let zh = cfg.is_zh();
        if cfg.open_doc_preview_tab {
            let tab = ContentTab {
                key: tab_key,
                title: format!("{base_name} ({resolved_tgt})"),
                file_name: Some(format!("translated-{base_name}")),
                language: Some(lang),
                content: translated_buf.clone(),
                read_only: false,
                actions: vec![
                    ContentAction {
                        id: "diff".into(),
                        label: if zh { "对比原文" } else { "Compare Diff" }.into(),
                        icon: None,
                        primary: false,
                        save: false,
                    },
                    ContentAction {
                        id: "copy".into(),
                        label: if zh { "复制译文" } else { "Copy" }.into(),
                        icon: None,
                        primary: false,
                        save: false,
                    },
                    ContentAction {
                        id: "apply".into(),
                        label: if zh { "应用到原文件" } else { "Apply to Editor" }.into(),
                        icon: None,
                        primary: true,
                        save: true,
                    },
                ],
            };
            let _ = host::open_content_tab(&tab);
        }

        let short_tgt = Self::short_lang_badge(&resolved_tgt);
        let done_tooltip = if zh {
            format!("已完成文档翻译 ({resolved_tgt})")
        } else {
            format!("Translated document ({resolved_tgt})")
        };
        self.sync_doc_tab_badge(
            TabBadge::Success,
            (!short_tgt.is_empty()).then_some(short_tgt.as_str()),
            Some(&done_tooltip),
        );
        if paused_for_budget {
            host::notify(
                NotificationLevel::Warning,
                if zh { "文档翻译已暂停" } else { "Document Translation Paused" },
                if zh {
                    "为避免超出调用时间预算，已保留剩余段落原文。"
                } else {
                    "Paused before hitting the call time budget; remaining sections kept original."
                },
            );
        }
        self.broadcast_view_and_tabs(&doc_payload_str);
        Ok(if !cfg.open_doc_preview_tab {
            Some(if paused_for_budget {
                if zh {
                    format!("已部分完成文档翻译：{base_name}（时间预算不足已暂停）")
                } else {
                    format!("Partially translated document: {base_name} (paused for call budget)")
                }
            } else if zh {
                format!("已完成文档翻译：{base_name}")
            } else {
                format!("Translated document: {base_name}")
            })
        } else {
            None
        })
    }

    fn handle_quick_translate(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
    ) -> Result<Option<String>, Error> {
        let prefill = ctx.editor().and_then(|e| {
            let doc = e.document().ok()?;
            let sel = e.selections().ok()?.first().copied()?;
            extract_editor_target_with_options(
                &doc.text,
                sel,
                &cfg.auto_selection_mode,
                false,
                &cfg.separators,
                &cfg.ignore_regexp,
            )
            .map(|t| t.raw_text)
        });
        let prompt = if cfg.is_zh() {
            "输入要翻译的文本或代码标识符："
        } else {
            "Enter text or identifier to translate:"
        };
        let Some(input) = host::input(prompt, prefill.as_deref())? else {
            return Ok(None);
        };
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let cleaned = apply_ignore_regexp(trimmed, &cfg.ignore_regexp);
        let query = if cfg.auto_split_words {
            split_identifier_with_separators(&cleaned, &cfg.separators)
                .unwrap_or_else(|| cleaned.clone())
        } else {
            cleaned
        };
        let res = self.translate_cached_or_live(
            trimmed,
            &query,
            &cfg.source_language,
            &cfg.target_language,
            cfg.engine,
            cfg,
        )?;
        let _ = host::reveal_view(VIEW);
        self.post_result_to_view(&res, cfg);
        Ok(None)
    }

    fn handle_speak_selection(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
    ) -> Result<Option<String>, Error> {
        let (text, lang_hint) = if let Ok((_, _, target)) = self.extract_from_active_editor(ctx, cfg)
        {
            (target.query_text, None)
        } else if let Some(last) = &self.last_result {
            (last.query_text.clone(), Some(last.source_lang.clone()))
        } else {
            return Err(Error::Invalid("Select text or translate a word first".into()));
        };
        let _ = host::reveal_view(VIEW);
        self.dispatch_tts(&text, lang_hint.as_deref(), None, cfg)?;
        Ok(None)
    }

    fn handle_add_to_wordbook(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
    ) -> Result<Option<String>, Error> {
        let (editor, _doc, target) = self.extract_from_active_editor(ctx, cfg)?;
        let path = editor.path();
        let res = self.translate_cached_or_live(
            &target.raw_text,
            &target.query_text,
            &cfg.source_language,
            &cfg.target_language,
            cfg.engine,
            cfg,
        )?;
        let phonetic = res
            .phonetics
            .us
            .clone()
            .or_else(|| res.phonetics.uk.clone())
            .or_else(|| res.phonetics.general.clone())
            .unwrap_or_default();
        let explains: Vec<String> = res
            .dict
            .iter()
            .flat_map(|d| {
                if !d.explains.is_empty() {
                    d.explains.clone()
                } else if d.pos.is_empty() {
                    vec![d.terms.join(", ")]
                } else {
                    vec![format!("{} {}", d.pos, d.terms.join(", "))]
                }
            })
            .take(6)
            .collect();

        let entry = WordBookEntry {
            id: String::new(),
            word: target.raw_text.clone(),
            source_lang: res.source_lang.clone(),
            target_lang: res.target_lang.clone(),
            translation: res.translation.clone(),
            phonetic,
            explains,
            tags: vec![editor.language()],
            note: String::new(),
            source_file: path
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&path)
                .to_owned(),
            created_at_ms: unix_millis_now(),
            review_count: 0,
            mastered: false,
        };
        let (list, _, created) = upsert_wordbook_entry(entry)?;
        self.update_wordbook_badge(list.len());
        self.post_result_to_view(&res, cfg);
        self.broadcast_view_and_tabs(&json!({ "op": "wordbook-sync", "wordbook": list }).to_string());
        Ok(Some(if cfg.is_zh() {
            if created {
                format!("已将 \"{}\" 添加到生词本", target.raw_text)
            } else {
                format!("已更新生词本中的 \"{}\"", target.raw_text)
            }
        } else if created {
            format!("Added \"{}\" to Word Book", target.raw_text)
        } else {
            format!("Updated \"{}\" in Word Book", target.raw_text)
        }))
    }
}

pub fn refresh_status_menu(cfg: &TranslationConfig) {
    let zh = cfg.is_zh();
    let item = StatusItem {
        text: String::new(),
        tooltip: Some(if zh {
            format!(
                "Translation — 引擎: {} | 目标: {}",
                cfg.engine.display_name(true),
                cfg.target_language
            )
        } else {
            format!(
                "Translation — Engine: {} | Target: {}",
                cfg.engine.display_name(false),
                cfg.target_language
            )
        }),
        command: Some("open-panel".into()),
    };

    let mut menu = Vec::new();
    menu.push(StatusMenuEntry::action(
        if zh { "打开翻译面板" } else { "Open Translation Panel" },
        "open-panel",
    ));
    menu.push(StatusMenuEntry::action(
        if zh { "打开生词本" } else { "Open Word Book" },
        "open-wordbook",
    ));
    menu.push(StatusMenuEntry::action(
        if zh { "每日一词" } else { "Word of the Day" },
        "word-of-the-day",
    ));
    menu.push(StatusMenuEntry::action(
        if zh { "快捷输入翻译..." } else { "Quick Translate Input..." },
        "quick-translate",
    ));
    menu.push(StatusMenuEntry::action(
        if zh { "翻译剪贴板" } else { "Translate Clipboard" },
        "translate-clipboard",
    ));
    menu.push(StatusMenuEntry::Separator);
    menu.push(StatusMenuEntry::Header(
        if zh { "切换翻译引擎" } else { "Translation Engine" }.into(),
    ));
    for engine in EngineId::ALL {
        let prefix = if engine == cfg.engine { "✓ " } else { "" };
        menu.push(
            StatusMenuEntry::action(format!("{prefix}{}", engine.display_name(zh)), "switch-engine")
                .with_argument(engine.as_str()),
        );
    }
    menu.push(StatusMenuEntry::Separator);
    menu.push(StatusMenuEntry::action(
        if zh { "互换源/目标语言" } else { "Swap Languages" },
        "swap-languages",
    ));
    menu.push(StatusMenuEntry::action(
        if zh { "测试当前引擎连接" } else { "Test Connection" },
        "test-connection",
    ));
    menu.push(StatusMenuEntry::action(
        if zh { "清空翻译缓存" } else { "Clear Cache" },
        "clear-cache",
    ));
    let active_secret_check = match cfg.engine {
        EngineId::Openai => Some(cfg.inspect_openai_secret()),
        EngineId::Deepl => Some(cfg.inspect_deepl_secret()),
        EngineId::Microsoft if cfg.microsoft_mode == "azure" => {
            Some(cfg.inspect_microsoft_azure_secret())
        }
        _ => None,
    };
    let needs_endpoint_key = matches!(
        active_secret_check,
        Some(EndpointSecretCheck::MissingSecret { .. })
    );
    let needs_setup = if needs_endpoint_key {
        false
    } else if let Some(check) = &active_secret_check {
        !check.is_ready()
    } else {
        match cfg.engine {
            EngineId::Google => {
                cfg.google_mode == "cloud-api" && !host::secret_is_set("google-api-key")
            }
            EngineId::Youdao => {
                cfg.youdao_app_key.trim().is_empty() || cfg.youdao_app_secret.trim().is_empty()
            }
            EngineId::Baidu => {
                cfg.baidu_app_id.trim().is_empty() || cfg.baidu_secret_key.trim().is_empty()
            }
            EngineId::Alibaba => {
                cfg.alibaba_access_key_id.trim().is_empty()
                    || cfg.alibaba_access_key_secret.trim().is_empty()
            }
            _ => false,
        }
    };
    if needs_endpoint_key {
        menu.push(StatusMenuEntry::Separator);
        menu.push(StatusMenuEntry::action(
            if zh {
                "配置当前端点 API 密钥..."
            } else {
                "Configure API Key for Current Endpoint..."
            },
            "bind-endpoint-key",
        ));
    } else if needs_setup {
        menu.push(StatusMenuEntry::Separator);
        menu.push(StatusMenuEntry::action(
            if zh {
                "需要配置接口密钥 — 打开设置..."
            } else {
                "Setup Needed — Open Settings..."
            },
            "open-settings",
        ));
    }

    let _ = host::set_status_item_menu(STATUS_ID, &item, &menu);
}

impl Plugin for TranslationPlugin {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        let cfg = TranslationConfig::load();
        self.rendered_docs = crate::rendered_doc::RenderedDocs::load();
        self.ensure_cache(cfg.cache_ttl_hours);
        let _ = host::subscribe(EventKind::SettingsChanged);
        let _ = host::subscribe(EventKind::ContentTabAction);
        let _ = host::subscribe(EventKind::WebsocketReady);
        let _ = host::subscribe(EventKind::CaretMoved);
        let _ = host::subscribe(EventKind::EditorFocused);
        let _ = host::subscribe(EventKind::FileSaved);
        let _ = host::subscribe(EventKind::ProjectClosed);
        refresh_status_menu(&cfg);
        self.update_wordbook_badge(load_wordbook().len());
        if !self.startup_wotd_shown && cfg.show_words_on_startup {
            self.startup_wotd_shown = true;
            let _ = self.handle_word_of_the_day(&cfg);
        }
        self.wotd_interval_minutes = cfg.word_of_the_day_interval_minutes;
        self.wotd_timer_bound_to_window = false;
        Self::sync_wotd_schedule(&cfg);
        Ok(())
    }

    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let cfg = TranslationConfig::load();
        self.maybe_bind_wotd_to_window(&cfg);
        let result = match id {
            "translate" => self.handle_translate_command_with_mode(ctx, &cfg, None, None),
            "translate-inclusive" => {
                self.handle_translate_command_with_mode(ctx, &cfg, Some("inclusive"), None)
            }
            "translate-exclusive" => {
                self.handle_translate_command_with_mode(ctx, &cfg, Some("exclusive"), None)
            }
            "translate-and-replace" => self.handle_replace_command(ctx, &cfg),
            "translate-and-copy" => self.handle_translate_and_copy(ctx, &cfg),
            "translate-with-engine" => self.handle_translate_with_engine(ctx, &cfg, arg),
            "translate-doc" => self.handle_translate_doc_command(ctx, &cfg, arg),
            "toggle-doc-annotations" => self.handle_toggle_doc_annotations(ctx, &cfg),
            "translate-document" => self.handle_translate_document(ctx, &cfg),
            "translate-rendered-doc" => self.handle_translate_rendered_doc(ctx, &cfg, arg),
            "show-original-rendered-doc" => self.handle_show_original_rendered_doc(ctx, arg),
            "quick-translate" => self.handle_quick_translate(ctx, &cfg),
            "translate-clipboard" => self.handle_translate_clipboard(&cfg),
            "speak-selection" => self.handle_speak_selection(ctx, &cfg),
            "add-to-wordbook" => self.handle_add_to_wordbook(ctx, &cfg),
            "word-of-the-day" => self.handle_word_of_the_day(&cfg),
            "dismiss-popup" => {
                self.set_popup_visible(false);
                Ok(None)
            }
            "open-quick-translate" => {
                host::reveal_view(VIEW_DIALOG_QUICK)?;
                self.post_full_state_for_view(VIEW_DIALOG_QUICK, &cfg);
                Ok(None)
            }
            "open-word-of-the-day" => {
                host::reveal_view(VIEW_DIALOG_WOTD)?;
                self.post_full_state_for_view(VIEW_DIALOG_WOTD, &cfg);
                Ok(None)
            }
            "open-settings" => {
                host::open_settings(None)?;
                Ok(None)
            }
            "open-permissions" => {
                host::open_permissions()?;
                Ok(None)
            }
            "open-panel" => {
                host::reveal_view(VIEW)?;
                self.post_full_state(&cfg);
                Ok(None)
            }
            "open-in-tab" => {
                self.open_editor_tab(arg.unwrap_or("translate"), &cfg)?;
                Ok(None)
            }
            "open-wordbook" => {
                host::reveal_view(VIEW)?;
                self.post_full_state(&cfg);
                let _ = host::post_view_message(
                    VIEW,
                    &json!({ "op": "navigate", "tab": "wordbook", "query": arg.unwrap_or("") })
                        .to_string(),
                );
                Ok(None)
            }
            "switch-engine" => {
                let chosen = if let Some(raw) = arg.and_then(EngineId::parse) {
                    raw
                } else {
                    let zh = cfg.is_zh();
                    let items: Vec<PickItem> = EngineId::ALL
                        .iter()
                        .map(|e| {
                            let mark = if *e == cfg.engine {
                                if zh { "当前" } else { "Active" }
                            } else {
                                ""
                            };
                            let mut item = PickItem::new(e.as_str(), e.display_name(zh));
                            if !mark.is_empty() {
                                item = item.description(mark);
                            }
                            item
                        })
                        .collect();
                    let title = if zh { "选择翻译引擎" } else { "Select Translation Engine" };
                    let Some(picked) = self.pick_near_caret(title, Some(ctx), &items)? else {
                        return Ok(None);
                    };
                    EngineId::parse(&picked).ok_or_else(|| Error::Invalid("Invalid engine".into()))?
                };
                config::set_engine_override(chosen)?;
                let updated = TranslationConfig::load();
                refresh_status_menu(&updated);
                self.post_config_only(&updated);
                Ok(Some(if updated.is_zh() {
                    format!("已切换翻译引擎：{}", chosen.display_name(true))
                } else {
                    format!("Translation engine switched to {}", chosen.display_name(false))
                }))
            }
            "switch-target-language" => {
                let zh = cfg.is_zh();
                let chosen = if let Some(code) = arg.filter(|s| !s.trim().is_empty()) {
                    code.trim().to_owned()
                } else {
                    let items: Vec<PickItem> = LANGUAGES
                        .iter()
                        .map(|l| {
                            PickItem::new(l.code, if zh { l.zh_name } else { l.en_name })
                                .description(l.code)
                        })
                        .collect();
                    let title = if zh { "选择目标语言" } else { "Select Target Language" };
                    let Some(picked) = self.pick_near_caret(title, Some(ctx), &items)? else {
                        return Ok(None);
                    };
                    picked
                };
                config::set_language_overrides(None, Some(&chosen))?;
                let updated = TranslationConfig::load();
                refresh_status_menu(&updated);
                self.post_config_only(&updated);
                Ok(Some(if zh {
                    format!("目标语言已设为：{}", display_name(&updated.target_language, true))
                } else {
                    format!(
                        "Target language set to {}",
                        display_name(&updated.target_language, false)
                    )
                }))
            }
            "swap-languages" => {
                let (next_src, next_tgt) =
                    if cfg.source_language == "auto" && cfg.target_language == "auto" {
                        if let Some(last) = &self.last_result {
                            (last.target_lang.clone(), last.source_lang.clone())
                        } else {
                            (cfg.primary_language.clone(), cfg.secondary_language.clone())
                        }
                    } else if cfg.source_language == "auto" {
                        let fallback = if cfg.target_language == cfg.primary_language {
                            cfg.secondary_language.clone()
                        } else {
                            cfg.primary_language.clone()
                        };
                        (cfg.target_language.clone(), fallback)
                    } else {
                        (cfg.target_language.clone(), cfg.source_language.clone())
                    };
                config::set_language_overrides(Some(&next_src), Some(&next_tgt))?;
                let updated = TranslationConfig::load();
                refresh_status_menu(&updated);
                self.post_config_only(&updated);
                Ok(None)
            }
            "clear-cache" => {
                self.ensure_cache(cfg.cache_ttl_hours);
                storage::clear_cache(&mut self.cache)?;
                self.post_config_only(&cfg);
                Ok(Some(if cfg.is_zh() {
                    "翻译缓存已清空".into()
                } else {
                    "Translation cache cleared".into()
                }))
            }
            "test-connection" => {
                let sample_src = if cfg.secondary_language.is_empty() {
                    "en"
                } else {
                    &cfg.secondary_language
                };
                let sample_tgt = if cfg.primary_language == sample_src {
                    "en"
                } else {
                    &cfg.primary_language
                };
                let res = match translate_with_engine_mode(
                    cfg.engine,
                    "Hello",
                    "Hello",
                    sample_src,
                    sample_tgt,
                    &cfg,
                    false,
                ) {
                    Ok(r) => r,
                    Err(err) => {
                        if matches!(err, Error::Invalid(_)) {
                            self.maybe_notify_binding_for_engine(cfg.engine, &cfg);
                        }
                        let title = if cfg.is_zh() { "连接测试失败" } else { "Connection Test Failed" };
                        let _ = host::message(NotificationLevel::Error, title, &err.to_string());
                        return Err(err);
                    }
                };
                let msg = if cfg.is_zh() {
                    format!(
                        "{} 连接成功 ({}ms): Hello → {}",
                        cfg.engine.display_name(true),
                        res.latency_ms,
                        res.translation
                    )
                } else {
                    format!(
                        "{} OK ({}ms): Hello -> {}",
                        cfg.engine.display_name(false),
                        res.latency_ms,
                        res.translation
                    )
                };
                let title = if cfg.is_zh() { "连接测试成功" } else { "Connection Test Passed" };
                let _ = host::message(NotificationLevel::Info, title, &msg);
                self.broadcast_view_and_tabs(
                    &json!({ "op": "test-connection-result", "ok": true, "message": msg })
                        .to_string(),
                );
                Ok(Some(msg))
            }
            "bind-endpoint-key" => self.handle_bind_endpoint_key(ctx, &cfg, arg),
            "retry-pending-request" => {
                let Some(pending) = self.pending_request.take() else {
                    return Ok(None);
                };
                match pending {
                    PendingAction::Translate {
                        raw_text,
                        query_text,
                        source_pref,
                        target_pref,
                        engine,
                    } => {
                        let res = self.translate_cached_or_live(
                            &raw_text,
                            &query_text,
                            &source_pref,
                            &target_pref,
                            engine,
                            &cfg,
                        )?;
                        let _ = host::reveal_view(VIEW);
                        self.post_result_to_view(&res, &cfg);
                        Ok(None)
                    }
                    PendingAction::Tts { text, lang, accent } => {
                        let _ = host::reveal_view(VIEW);
                        self.dispatch_tts(&text, lang.as_deref(), accent.as_deref(), &cfg)?;
                        Ok(None)
                    }
                    PendingAction::TestConnection { engine } => {
                        let res = translate_with_engine_mode(
                            engine,
                            "Hello",
                            "Hello",
                            "en",
                            &cfg.primary_language,
                            &cfg,
                            false,
                        )?;
                        let msg = format!(
                            "{} OK ({}ms): {}",
                            engine.short_label(),
                            res.latency_ms,
                            res.translation
                        );
                        let _ = host::post_view_message(
                            VIEW,
                            &json!({ "op": "test-connection-result", "ok": true, "message": msg })
                                .to_string(),
                        );
                        Ok(Some(msg))
                    }
                }
            }
            _ => Err(Error::NotFound(format!("command {id}"))),
        };
        if matches!(result, Err(Error::Invalid(_))) && id != "bind-endpoint-key" && id != "test-connection" {
            if id == "speak-selection" {
                self.maybe_notify_binding_for_tts(&cfg);
            } else {
                let target_engine = if id == "translate-with-engine" {
                    arg.and_then(EngineId::parse).unwrap_or(cfg.engine)
                } else {
                    cfg.engine
                };
                self.maybe_notify_binding_for_engine(target_engine, &cfg);
            }
        }
        result
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        for event in events {
            match event {
                Event::WebSocketReady(ready) => {
                    if let Some(pending) = self.pending_tts.get_mut(&ready.connection) {
                        match tts::drain_pending_edge_tts(pending) {
                            Ok(Some(res)) => {
                                let finished = self.pending_tts.remove(&ready.connection);
                                let cfg = TranslationConfig::load();
                                match res {
                                    Ok(audio) => {
                                        let _ = host::post_view_message(
                                            VIEW,
                                            &json!({ "op": "tts-audio", "audio": audio })
                                                .to_string(),
                                        );
                                    }
                                    Err(_) => {
                                        if let Some(p) = finished {
                                            let fb = tts::fallback_tts(
                                                &p.text,
                                                &p.lang,
                                                &p.accent,
                                                &cfg,
                                            );
                                            let _ = host::post_view_message(
                                                VIEW,
                                                &json!({ "op": "tts-audio", "audio": fb })
                                                    .to_string(),
                                            );
                                        }
                                    }
                                }
                            }
                            Ok(None) => {}
                            Err(_) => {
                                if let Some(p) = self.pending_tts.remove(&ready.connection) {
                                    let cfg = TranslationConfig::load();
                                    let fb =
                                        tts::fallback_tts(&p.text, &p.lang, &p.accent, &cfg);
                                    let _ = host::post_view_message(
                                        VIEW,
                                        &json!({ "op": "tts-audio", "audio": fb }).to_string(),
                                    );
                                }
                            }
                        }
                    }
                }
                Event::EditorFocused(Some(path)) | Event::FileSaved(path) => {
                    let cfg = TranslationConfig::load();
                    self.maybe_bind_wotd_to_window(&cfg);
                    if let Some(editor) = ctx.editor()
                        && editor.path() == *path
                    {
                        self.pretranslate_editor_comments(&editor, &cfg);
                    }
                }
                Event::ProjectClosed(_) => {
                    self.annotated_files.clear();
                    self.hover_docs.clear();
                    self.content_tab_sources.clear();
                    self.pretranslated_files.clear();
                    self.last_doc_result = None;
                    self.last_doc_failed = false;
                    self.sync_doc_tab_badge(TabBadge::None, None, None);
                    self.wotd_timer_bound_to_window = false;
                    host::cancel_schedule(RENDERED_DOC_TIMER_ID);
                    self.rendered_doc_job = None;
                    if self.popup_visible {
                        self.set_popup_visible(false);
                    }
                }
                Event::Timer(id) if id == RENDERED_DOC_TIMER_ID => {
                    let cfg = TranslationConfig::load();
                    let _ = self.step_rendered_doc_job(ctx, &cfg);
                }
                Event::Timer(id) if id == WOTD_TIMER_ID => {
                    let mut cfg = TranslationConfig::load();
                    if cfg.word_of_the_day_interval_minutes == 0 {
                        host::cancel_schedule(WOTD_TIMER_ID);
                    } else {
                        let wordbook = load_wordbook();
                        if let Some(entry) = pick_word_of_the_day(&wordbook).cloned() {
                            if host::reveal_view(VIEW_DIALOG_WOTD).is_ok() {
                                let payload =
                                    self.build_full_state_payload(VIEW_DIALOG_WOTD, &mut cfg);
                                let _ = host::post_view_message(VIEW_DIALOG_WOTD, &payload);
                                let _ = host::post_view_message(
                                    VIEW_DIALOG_WOTD,
                                    &json!({ "op": "word-of-the-day", "entry": entry })
                                        .to_string(),
                                );
                            } else {
                                let title =
                                    if cfg.is_zh() { "每日一词" } else { "Word of the Day" };
                                let body = if entry.phonetic.is_empty() {
                                    format!("{} — {}", entry.word, entry.translation)
                                } else {
                                    format!(
                                        "{} [{}] — {}",
                                        entry.word, entry.phonetic, entry.translation
                                    )
                                };
                                host::notify(NotificationLevel::Info, title, &body);
                            }
                        }
                        Self::sync_wotd_schedule(&cfg);
                    }
                }
                Event::Other { kind, data } => {
                    if kind == "task-cancelled" {
                        let task_id = serde_json::from_str::<String>(data)
                            .unwrap_or_else(|_| data.trim().trim_matches('"').to_owned());
                        if task_id == RENDERED_DOC_TASK_ID {
                            host::cancel_schedule(RENDERED_DOC_TIMER_ID);
                            self.rendered_doc_job = None;
                        }
                    } else if kind == "caret-moved" {
                        if self.popup_visible {
                            self.set_popup_visible(false);
                        }
                    } else if kind == "settings-changed" {
                        self.hover_docs.clear();
                        config::clear_overrides_for_changed_keys(data);
                        self.pretranslated_files.clear();
                        self.pretranslate_failed_until_ms = 0;
                        let cfg = TranslationConfig::load();
                        refresh_status_menu(&cfg);
                        if cfg.word_of_the_day_interval_minutes != self.wotd_interval_minutes
                            || Self::wotd_setting_changed(data)
                        {
                            self.wotd_interval_minutes = cfg.word_of_the_day_interval_minutes;
                            self.wotd_timer_bound_to_window =
                                cfg.word_of_the_day_interval_minutes > 0;
                            Self::sync_wotd_schedule(&cfg);
                        } else {
                            self.maybe_bind_wotd_to_window(&cfg);
                        }
                        self.post_config_only(&cfg);
                        if self.popup_visible {
                            let updated_anchor = resolve_popup_anchor(
                                &cfg.popup_position,
                                None,
                                None,
                            );
                            if cfg.popup_position != "auto" && cfg.popup_position != "near-selection" {
                                self.popup_anchor = Some(updated_anchor);
                            }
                            let _ = host::post_view_message(
                                VIEW_POPUP,
                                &json!({
                                    "op": "popup-config",
                                    "anchor": self.popup_anchor.unwrap_or(updated_anchor),
                                    "popupConfig": cfg.popup_config_json(),
                                })
                                .to_string(),
                            );
                        }
                    } else if kind == "content-tab-action"
                        && let Ok(act) = serde_json::from_str::<ContentTabAction>(data)
                    {
                        let cfg = TranslationConfig::load();
                        let zh = cfg.is_zh();
                        match act.action.as_str() {
                            "copy" => {
                                let reply = match host::copy_to_clipboard(&act.content) {
                                    Ok(()) => ContentTabReply {
                                        status: Some(
                                            if zh {
                                                "已复制到剪贴板"
                                            } else {
                                                "Copied to clipboard"
                                            }
                                            .into(),
                                        ),
                                        ..ContentTabReply::default()
                                    },
                                    Err(e) => ContentTabReply {
                                        error: Some(e.to_string()),
                                        ..ContentTabReply::default()
                                    },
                                };
                                let _ = host::reply_content_tab(&act.request_id, &reply);
                            }
                            "diff" => {
                                let left = self
                                    .content_tab_sources
                                    .get(&act.key)
                                    .map(|s| s.original_text.clone())
                                    .unwrap_or_default();
                                let reply = ContentTabReply {
                                    diff: Some(ContentDiff {
                                        left,
                                        right: act.content,
                                        left_label: Some(
                                            if zh { "原文" } else { "Original" }.into(),
                                        ),
                                        right_label: Some(
                                            if zh { "译文" } else { "Translated" }.into(),
                                        ),
                                        title: Some(
                                            if zh {
                                                "文档翻译对比"
                                            } else {
                                                "Translated Document Diff"
                                            }
                                            .into(),
                                        ),
                                    }),
                                    ..ContentTabReply::default()
                                };
                                let _ = host::reply_content_tab(&act.request_id, &reply);
                            }
                            "apply" => {
                                let source = self.content_tab_sources.get(&act.key).cloned();
                                let applied = if let (Some(src), Some(editor)) =
                                    (source, ctx.editor())
                                    && editor.path() == src.path
                                    && let Ok(doc) = editor.document()
                                {
                                    if doc.version != src.version || doc.text != src.original_text {
                                        Err(Error::Invalid(
                                            if zh {
                                                "原文档在生成预览后已被修改，请重新翻译后再应用以免覆盖最新内容"
                                            } else {
                                                "Source document changed after the preview was created; re-translate before applying to avoid overwriting newer edits"
                                            }
                                            .into(),
                                        ))
                                    } else {
                                        let end = openidea_plugin::text::position(
                                            &doc.text,
                                            doc.text.len(),
                                        );
                                        editor
                                            .apply_edits(
                                                src.version,
                                                &[TextEdit {
                                                    range: Range::new(Position::new(0, 0), end),
                                                    text: act.content.clone(),
                                                }],
                                            )
                                            .inspect(|&new_version| {
                                                self.content_tab_sources.insert(
                                                    act.key.clone(),
                                                    ContentTabSource {
                                                        original_text: act.content.clone(),
                                                        path: src.path,
                                                        version: new_version,
                                                    },
                                                );
                                            })
                                            .map(|_| ())
                                    }
                                } else {
                                    Err(Error::Invalid(
                                        "Open the original source file in the editor to apply"
                                            .into(),
                                    ))
                                };
                                let reply = match applied {
                                    Ok(()) => ContentTabReply {
                                        saved: Some(true),
                                        status: Some(
                                            if zh {
                                                "已应用到原编辑器"
                                            } else {
                                                "Applied to editor"
                                            }
                                            .into(),
                                        ),
                                        ..ContentTabReply::default()
                                    },
                                    Err(e) => ContentTabReply {
                                        error: Some(e.to_string()),
                                        ..ContentTabReply::default()
                                    },
                                };
                                let _ = host::reply_content_tab(&act.request_id, &reply);
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl Views for TranslationPlugin {
    fn render(
        &mut self,
        view: &str,
        _viewport: Option<Viewport>,
        _ctx: &Invocation,
    ) -> Result<View, Error> {
        if view != VIEW
            && view != VIEW_DOC_TAB
            && view != VIEW_POPUP
            && view != VIEW_DIALOG_QUICK
            && view != VIEW_DIALOG_WOTD
        {
            return Err(Error::NotFound(view.into()));
        }
        Ok(View::message("Translation UI renders inside its web view."))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if view == VIEW_DOC_TAB {
            if let Some(closed_key) = event.tab_closed() {
                self.open_doc_tabs.retain(|k| k != &closed_key);
                return Ok(());
            }
            if let Some(vis) = event.tab_visibility() {
                if vis.visible && !self.open_doc_tabs.iter().any(|k| k == &vis.key) {
                    self.open_doc_tabs.push(vis.key);
                }
                return Ok(());
            }
            if let Some(tm) = event.tab_message() {
                if !self.open_doc_tabs.iter().any(|k| k == &tm.key) {
                    self.open_doc_tabs.push(tm.key.clone());
                }
                if let Ok(payload) = serde_json::from_str::<Value>(&tm.text)
                    && payload.get("op").and_then(Value::as_str) == Some("ready")
                {
                    let mut cfg = TranslationConfig::load();
                    let init_raw = self.build_full_state_payload(VIEW_DOC_TAB, &mut cfg);
                    let _ = host::post_tab_message(VIEW_DOC_TAB, &tm.key, &init_raw);
                    if let Some(ref doc_res) = self.last_doc_result {
                        let _ = host::post_tab_message(VIEW_DOC_TAB, &tm.key, &doc_res.to_string());
                    }
                    return Ok(());
                }
                return self.handle_view_raw_message(VIEW_DOC_TAB, &tm.text, ctx);
            }
            return Ok(());
        }
        if view != VIEW
            && view != VIEW_POPUP
            && view != VIEW_DIALOG_QUICK
            && view != VIEW_DIALOG_WOTD
        {
            return Err(Error::NotFound(view.into()));
        }
        let ViewEvent::Message(raw) = event else {
            return Ok(());
        };
        self.handle_view_raw_message(view, &raw, ctx)
    }
}

impl TranslationPlugin {
    fn handle_view_raw_message(&mut self, view: &str, raw: &str, ctx: &Invocation) -> Result<(), Error> {
        let Ok(payload) = serde_json::from_str::<Value>(raw) else {
            return Ok(());
        };
        let op = payload.get("op").and_then(Value::as_str).unwrap_or("");
        let cfg = TranslationConfig::load();

        match op {
            "ready" => {
                if view == VIEW_POPUP {
                    let fallback_anchor = resolve_popup_anchor(&cfg.popup_position, None, None);
                    if let Some(ref res) = self.last_result {
                        let _ = host::post_view_message(
                            VIEW_POPUP,
                            &json!({
                                "op": "popup-result",
                                "result": res,
                                "anchor": self.popup_anchor.unwrap_or(fallback_anchor),
                                "popupConfig": cfg.popup_config_json(),
                            })
                            .to_string(),
                        );
                    } else {
                        let _ = host::post_view_message(
                            VIEW_POPUP,
                            &json!({
                                "op": "popup-config",
                                "anchor": self.popup_anchor.unwrap_or(fallback_anchor),
                                "popupConfig": cfg.popup_config_json(),
                            })
                            .to_string(),
                        );
                    }
                } else {
                    self.post_full_state_for_view(view, &cfg);
                }
            }
            "popup-close" => {
                self.set_popup_visible(false);
            }
            "popup-copy" => {
                if let Some(txt) = payload.get("text").and_then(Value::as_str) {
                    let _ = host::copy_to_clipboard(txt);
                }
                self.set_popup_visible(false);
            }
            "popup-open-panel" => {
                self.set_popup_visible(false);
                let _ = host::reveal_view(VIEW);
                self.post_full_state(&cfg);
            }
            "translate" => {
                let raw_input = payload
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                if raw_input.is_empty() {
                    return Ok(());
                }
                let text = apply_ignore_regexp(&raw_input, &cfg.ignore_regexp);
                if text.trim().is_empty() {
                    return Ok(());
                }
                let split = payload
                    .get("splitWords")
                    .and_then(Value::as_bool)
                    .unwrap_or(cfg.auto_split_words);
                let query = if split {
                    split_identifier_with_separators(&text, &cfg.separators)
                        .unwrap_or_else(|| text.clone())
                } else {
                    text.clone()
                };
                let src = payload
                    .get("sourceLang")
                    .and_then(Value::as_str)
                    .unwrap_or(&cfg.source_language)
                    .to_owned();
                let tgt = payload
                    .get("targetLang")
                    .and_then(Value::as_str)
                    .unwrap_or(&cfg.target_language)
                    .to_owned();
                if tgt != "auto" {
                    config::record_last_target_language(&tgt);
                }
                let engine = payload
                    .get("engine")
                    .and_then(Value::as_str)
                    .and_then(EngineId::parse)
                    .unwrap_or(cfg.engine);

                match self.translate_cached_or_live(&raw_input, &query, &src, &tgt, engine, &cfg) {
                    Ok(res) => {
                        self.post_result_to_view(&res, &cfg);
                        if payload
                            .get("autoPlay")
                            .and_then(Value::as_bool)
                            .unwrap_or(cfg.tts_auto_play)
                            && query.chars().count() <= 80
                        {
                            let _ = self.dispatch_tts(&query, Some(&res.source_lang), None, &cfg);
                        }
                    }
                    Err(Error::Denied(cap)) => {
                        self.post_error_to_view(op, &Error::Denied(cap.clone()));
                        self.notify_permission_retry(
                            PendingAction::Translate {
                                raw_text: raw_input,
                                query_text: query,
                                source_pref: src,
                                target_pref: tgt,
                                engine,
                            },
                            &cap,
                            &cfg,
                        );
                    }
                    Err(err) => {
                        if matches!(err, Error::Invalid(_)) {
                            self.maybe_notify_binding_for_engine(engine, &cfg);
                        }
                        self.post_error_to_view(op, &err);
                    }
                }
            }
            "compare-engines" => {
                let raw_input = payload
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                if raw_input.is_empty() {
                    return Ok(());
                }
                let text = apply_ignore_regexp(&raw_input, &cfg.ignore_regexp);
                let split = payload
                    .get("splitWords")
                    .and_then(Value::as_bool)
                    .unwrap_or(cfg.auto_split_words);
                let query = if split {
                    split_identifier_with_separators(&text, &cfg.separators)
                        .unwrap_or_else(|| text.clone())
                } else {
                    text.clone()
                };
                let src = payload
                    .get("sourceLang")
                    .and_then(Value::as_str)
                    .unwrap_or(&cfg.source_language)
                    .to_owned();
                let tgt = payload
                    .get("targetLang")
                    .and_then(Value::as_str)
                    .unwrap_or(&cfg.target_language)
                    .to_owned();
                let snap = cfg.snapshot();
                let mut rows = Vec::new();
                for st in &snap.engines {
                    if !st.configured {
                        continue;
                    }
                    let Some(eng) = EngineId::parse(st.id) else {
                        continue;
                    };
                    match self.translate_cached_or_live_ext(
                        &raw_input, &query, &src, &tgt, eng, &cfg, false, false,
                    ) {
                        Ok(r) => rows.push(json!({
                            "engine": st.id,
                            "name": st.name,
                            "ok": true,
                            "translation": r.translation,
                            "latencyMs": r.latency_ms,
                            "fromCache": r.from_cache,
                            "sourceLang": r.source_lang,
                            "targetLang": r.target_lang,
                        })),
                        Err(err) => rows.push(json!({
                            "engine": st.id,
                            "name": st.name,
                            "ok": false,
                            "error": err.to_string(),
                        })),
                    }
                }
                self.broadcast_view_and_tabs(
                    &json!({
                        "op": "compare-results",
                        "originalText": raw_input,
                        "queryText": query,
                        "results": rows,
                    })
                    .to_string(),
                );
            }
            "tts" => {
                let text = payload
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                let lang = payload.get("lang").and_then(Value::as_str).map(str::to_owned);
                let accent = payload
                    .get("accent")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let tts_override = payload
                    .get("ttsEngine")
                    .and_then(Value::as_str)
                    .and_then(TtsEngineId::parse);
                let mut eff_cfg = cfg.clone();
                if let Some(te) = tts_override {
                    eff_cfg.tts_engine = te;
                }
                match self.dispatch_tts(&text, lang.as_deref(), accent.as_deref(), &eff_cfg) {
                    Ok(()) => {}
                    Err(Error::Denied(cap)) => {
                        self.post_error_to_view(op, &Error::Denied(cap.clone()));
                        self.notify_permission_retry(
                            PendingAction::Tts { text, lang, accent },
                            &cap,
                            &cfg,
                        );
                    }
                    Err(err) => {
                        if matches!(err, Error::Invalid(_)) {
                            self.maybe_notify_binding_for_tts(&eff_cfg);
                        }
                        self.post_error_to_view(op, &err);
                    }
                }
            }
            "translate-clipboard" => {
                if let Some(txt) = payload.get("text").and_then(Value::as_str) {
                    let trimmed = txt.trim();
                    if !trimmed.is_empty() {
                        let cleaned = apply_ignore_regexp(trimmed, &cfg.ignore_regexp);
                        let query = if cfg.auto_split_words {
                            split_identifier_with_separators(&cleaned, &cfg.separators)
                                .unwrap_or_else(|| cleaned.clone())
                        } else {
                            cleaned
                        };
                        match self.translate_cached_or_live(
                            trimmed,
                            &query,
                            &cfg.source_language,
                            &cfg.target_language,
                            cfg.engine,
                            &cfg,
                        ) {
                            Ok(res) => self.post_result_to_view(&res, &cfg),
                            Err(err) => self.post_error_to_view(op, &err),
                        }
                        return Ok(());
                    }
                }
                match self.handle_translate_clipboard(&cfg) {
                    Ok(_) => {}
                    Err(Error::Denied(_)) => {
                        let zh = cfg.is_zh();
                        let _ = host::notify_with_actions(
                            NotificationLevel::Info,
                            if zh { "需要从命令读取剪贴板" } else { "Read Clipboard via Command" },
                            if zh {
                                "出于安全限制，插件需通过命令按钮读取系统剪贴板。"
                            } else {
                                "Clipboard reads require a user command action. Click below to translate clipboard."
                            },
                            &[NotificationAction::new(
                                if zh { "翻译剪贴板" } else { "Translate Clipboard" },
                                "translate-clipboard",
                            )],
                        );
                    }
                    Err(err) => self.post_error_to_view(op, &err),
                }
            }
            "grab-selection" => match self.extract_from_active_editor(ctx, &cfg) {
                Ok((editor, _doc, target)) => {
                    self.broadcast_view_and_tabs(
                        &json!({
                            "op": "editor-selection",
                            "text": target.raw_text,
                            "queryText": target.query_text,
                            "path": editor.path(),
                            "language": editor.language(),
                        })
                        .to_string(),
                    );
                    if payload.get("translate").and_then(Value::as_bool).unwrap_or(false) {
                        match self.translate_cached_or_live(
                            &target.raw_text,
                            &target.query_text,
                            &cfg.source_language,
                            &cfg.target_language,
                            cfg.engine,
                            &cfg,
                        ) {
                            Ok(res) => self.post_result_to_view(&res, &cfg),
                            Err(err) => self.post_error_to_view("translate", &err),
                        }
                    }
                }
                Err(err) => self.post_error_to_view(op, &err),
            },
            "replace-in-editor" => {
                let replacement = payload
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if replacement.is_empty() {
                    return Ok(());
                }
                let result = (|| -> Result<(), Error> {
                    let editor = ctx
                        .editor()
                        .ok_or_else(|| Error::Invalid("No text editor is focused".into()))?;
                    let doc = editor.document()?;
                    let selections = editor.selections()?;
                    let sel = selections.first().copied().unwrap_or_default();
                    let range = if !sel.is_empty() {
                        sel
                    } else if let Some(last) = &self.last_target
                        && last.path == editor.path()
                        && last.version == doc.version
                    {
                        last.range
                    } else {
                        extract_editor_target_with_options(
                            &doc.text,
                            sel,
                            &cfg.auto_selection_mode,
                            cfg.auto_split_words,
                            &cfg.separators,
                            &cfg.ignore_regexp,
                        )
                        .ok_or_else(|| Error::Invalid("No selection or word to replace".into()))?
                        .range
                    };
                    let final_text = if cfg.keep_format {
                        let raw_slice = doc.text_in(range).unwrap_or("");
                        let (p, _core, s) = preserve_format_wrapper(raw_slice);
                        format!("{p}{replacement}{s}")
                    } else {
                        replacement.clone()
                    };
                    editor.apply_edits(
                        doc.version,
                        &[TextEdit {
                            range,
                            text: final_text,
                        }],
                    )?;
                    Ok(())
                })();
                match result {
                    Ok(()) => {
                        let _ = host::post_view_message(
                            VIEW,
                            &json!({
                                "op": "toast",
                                "message": if cfg.is_zh() { "已替换编辑器内容" } else { "Replaced in editor" }
                            })
                            .to_string(),
                        );
                    }
                    Err(err) => self.post_error_to_view(op, &err),
                }
            }
            "set-engine" => {
                if let Some(eng) = payload
                    .get("engine")
                    .and_then(Value::as_str)
                    .and_then(EngineId::parse)
                {
                    let _ = config::set_engine_override(eng);
                    let updated = TranslationConfig::load();
                    refresh_status_menu(&updated);
                    self.post_config_only(&updated);
                }
            }
            "set-languages" => {
                let src = payload.get("sourceLang").and_then(Value::as_str);
                let tgt = payload.get("targetLang").and_then(Value::as_str);
                let _ = config::set_language_overrides(src, tgt);
                let updated = TranslationConfig::load();
                refresh_status_menu(&updated);
                self.post_config_only(&updated);
            }
            "swap-languages" => {
                let _ = self.run_command("swap-languages", ctx, None);
            }
            "toggle-auto-split" => {
                let next = payload
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(!cfg.auto_split_words);
                let _ = config::set_auto_split_override(next);
                let updated = TranslationConfig::load();
                self.post_config_only(&updated);
            }
            "toggle-instant" => {
                let next = payload
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(!cfg.instant_translation);
                let _ = config::set_instant_translation_override(next);
                let updated = TranslationConfig::load();
                self.post_config_only(&updated);
            }
            "set-doc-bilingual" => {
                let next = payload
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(!cfg.doc_bilingual_mode);
                let _ = config::set_doc_bilingual_override(next);
                let updated = TranslationConfig::load();
                self.post_config_only(&updated);
            }
            "set-tts-engine" => {
                if let Some(te) = payload
                    .get("ttsEngine")
                    .and_then(Value::as_str)
                    .and_then(TtsEngineId::parse)
                {
                    let _ = config::set_tts_engine_override(te);
                }
                if let Some(voice) = payload.get("edgeVoice").and_then(Value::as_str) {
                    let _ = config::set_edge_voice_override(voice);
                }
                let updated = TranslationConfig::load();
                self.post_config_only(&updated);
            }
            "copy" => {
                if let Some(text) = payload.get("text").and_then(Value::as_str) {
                    let _ = host::copy_to_clipboard(text);
                }
            }
            "wordbook-add" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct AddPayload {
                    word: String,
                    #[serde(default)]
                    source_lang: String,
                    #[serde(default)]
                    target_lang: String,
                    translation: String,
                    #[serde(default)]
                    phonetic: String,
                    #[serde(default)]
                    explains: Vec<String>,
                    #[serde(default)]
                    tags: Vec<String>,
                    #[serde(default)]
                    note: String,
                }
                if let Ok(req) = serde_json::from_value::<AddPayload>(payload.clone())
                    && !req.word.trim().is_empty()
                {
                    let entry = WordBookEntry {
                        id: String::new(),
                        word: req.word.trim().to_owned(),
                        source_lang: if req.source_lang.is_empty() {
                            "auto".into()
                        } else {
                            req.source_lang
                        },
                        target_lang: if req.target_lang.is_empty() {
                            cfg.primary_language.clone()
                        } else {
                            req.target_lang
                        },
                        translation: req.translation.trim().to_owned(),
                        phonetic: req.phonetic,
                        explains: req.explains,
                        tags: req.tags,
                        note: req.note,
                        source_file: ctx
                            .editor()
                            .map(|e| e.path().rsplit(['/', '\\']).next().unwrap_or("").to_owned())
                            .unwrap_or_default(),
                        created_at_ms: unix_millis_now(),
                        review_count: 0,
                        mastered: false,
                    };
                    if let Ok((list, _, _)) = upsert_wordbook_entry(entry) {
                        self.update_wordbook_badge(list.len());
                        self.broadcast_view_and_tabs(
                            &json!({ "op": "wordbook-sync", "wordbook": list }).to_string(),
                        );
                    }
                }
            }
            "wordbook-update" => {
                let id = payload.get("id").and_then(Value::as_str).unwrap_or("");
                let mut list = load_wordbook();
                if let Some(entry) = list.iter_mut().find(|e| e.id == id) {
                    if let Some(t) = payload.get("translation").and_then(Value::as_str) {
                        entry.translation = t.trim().to_owned();
                    }
                    if let Some(p) = payload.get("phonetic").and_then(Value::as_str) {
                        entry.phonetic = p.trim().to_owned();
                    }
                    if let Some(note) = payload.get("note").and_then(Value::as_str) {
                        entry.note = note.trim().to_owned();
                    }
                    if let Some(tags) = payload.get("tags").and_then(Value::as_array) {
                        entry.tags = tags
                            .iter()
                            .filter_map(Value::as_str)
                            .map(|s| s.trim().to_owned())
                            .filter(|s| !s.is_empty())
                            .collect();
                    }
                    if let Some(mastered) = payload.get("mastered").and_then(Value::as_bool) {
                        entry.mastered = mastered;
                    }
                    let _ = save_wordbook(&list);
                }
                let _ = host::post_view_message(
                    VIEW,
                    &json!({ "op": "wordbook-sync", "wordbook": list }).to_string(),
                );
            }
            "wordbook-review" => {
                let id = payload.get("id").and_then(Value::as_str).unwrap_or("");
                let mastered = payload.get("mastered").and_then(Value::as_bool);
                let mut list = load_wordbook();
                if let Some(entry) = list.iter_mut().find(|e| e.id == id) {
                    entry.review_count = entry.review_count.saturating_add(1);
                    if let Some(m) = mastered {
                        entry.mastered = m;
                    }
                    let _ = save_wordbook(&list);
                }
                let _ = host::post_view_message(
                    VIEW,
                    &json!({ "op": "wordbook-sync", "wordbook": list }).to_string(),
                );
            }
            "wordbook-delete" => {
                let id = payload.get("id").and_then(Value::as_str).unwrap_or("");
                let mut list = load_wordbook();
                list.retain(|e| e.id != id);
                let _ = save_wordbook(&list);
                self.update_wordbook_badge(list.len());
                self.broadcast_view_and_tabs(
                    &json!({ "op": "wordbook-sync", "wordbook": list }).to_string(),
                );
            }
            "wordbook-rename-tag" => {
                let old_tag = payload.get("oldTag").and_then(Value::as_str).unwrap_or("");
                let new_tag = payload.get("newTag").and_then(Value::as_str).unwrap_or("");
                match rename_wordbook_tag(old_tag, new_tag) {
                    Ok((list, changed)) => {
                        let _ = host::post_view_message(
                            VIEW,
                            &json!({
                                "op": "wordbook-sync",
                                "wordbook": list,
                                "toastMessage": if cfg.is_zh() {
                                    format!("已重命名标签（更新 {changed} 条）")
                                } else {
                                    format!("Renamed tag on {changed} entry(ies)")
                                }
                            })
                            .to_string(),
                        );
                    }
                    Err(err) => self.post_error_to_view(op, &err),
                }
            }
            "wordbook-delete-tag" => {
                let tag = payload.get("tag").and_then(Value::as_str).unwrap_or("");
                match delete_wordbook_tag(tag) {
                    Ok((list, changed)) => {
                        let _ = host::post_view_message(
                            VIEW,
                            &json!({
                                "op": "wordbook-sync",
                                "wordbook": list,
                                "toastMessage": if cfg.is_zh() {
                                    format!("已移除标签（更新 {changed} 条）")
                                } else {
                                    format!("Removed tag from {changed} entry(ies)")
                                }
                            })
                            .to_string(),
                        );
                    }
                    Err(err) => self.post_error_to_view(op, &err),
                }
            }
            "word-of-the-day" => {
                let list = load_wordbook();
                let entry = pick_word_of_the_day(&list).cloned();
                let _ = host::post_view_message(
                    VIEW,
                    &json!({ "op": "word-of-the-day", "entry": entry }).to_string(),
                );
            }
            "wordbook-export" => {
                let format = payload
                    .get("format")
                    .and_then(Value::as_str)
                    .unwrap_or("csv");
                let list = load_wordbook();
                match export_wordbook(&list, format) {
                    Ok((filename, content)) => {
                        let _ = host::post_view_message(
                            VIEW,
                            &json!({
                                "op": "export-data",
                                "filename": filename,
                                "format": format,
                                "content": content,
                            })
                            .to_string(),
                        );
                    }
                    Err(err) => self.post_error_to_view(op, &err),
                }
            }
            "wordbook-pick-import" => {
                let dialog = FileDialog {
                    save: false,
                    name: None,
                    filters: vec![FileFilter {
                        name: "Word Book (CSV, JSON, TXT)".to_owned(),
                        extensions: vec!["csv".to_owned(), "json".to_owned(), "txt".to_owned()],
                    }],
                };
                match host::pick_file("Import Word Book", &dialog) {
                    Ok(Some(path)) => match host::fs::read_file(&path) {
                        Ok(raw_data) => match import_wordbook_text(&raw_data) {
                            Ok((list, count)) => {
                                self.update_wordbook_badge(list.len());
                                let msg = json!({
                                    "op": "wordbook-sync",
                                    "wordbook": list,
                                    "importedCount": count,
                                })
                                .to_string();
                                let _ = host::post_view_message(view, &msg);
                                self.broadcast_view_and_tabs(&msg);
                            }
                            Err(err) => self.post_error_to_view(op, &err),
                        },
                        Err(err) => self.post_error_to_view(op, &err),
                    },
                    Ok(None) => {}
                    Err(err) => self.post_error_to_view(op, &err),
                }
            }
            "wordbook-import" => {
                let raw_data = payload.get("content").and_then(Value::as_str).unwrap_or("");
                match import_wordbook_text(raw_data) {
                    Ok((list, count)) => {
                        self.update_wordbook_badge(list.len());
                        self.broadcast_view_and_tabs(
                            &json!({
                                "op": "wordbook-sync",
                                "wordbook": list,
                                "importedCount": count,
                            })
                            .to_string(),
                        );
                    }
                    Err(err) => self.post_error_to_view(op, &err),
                }
            }
            "history-clear" => {
                let _ = save_json::<Vec<HistoryItem>>(storage::KEY_HISTORY, &Vec::new());
                let _ = host::post_view_message(
                    VIEW,
                    &json!({ "op": "history-sync", "history": [] }).to_string(),
                );
            }
            "history-delete" => {
                let id = payload.get("id").and_then(Value::as_str).unwrap_or("");
                let mut history = load_history();
                history.retain(|h| h.id != id);
                let _ = save_json(storage::KEY_HISTORY, &history);
                let _ = host::post_view_message(
                    VIEW,
                    &json!({ "op": "history-sync", "history": history }).to_string(),
                );
            }
            "doc-translate-selection" => {
                if let Err(err) = self.handle_translate_doc_command(ctx, &cfg, None) {
                    self.post_error_to_view(op, &err);
                }
            }
            "doc-translate-comments" => {
                let result = (|| -> Result<(), Error> {
                    let editor = ctx
                        .editor()
                        .ok_or_else(|| Error::Invalid("No text editor is focused".into()))?;
                    let doc = editor.document()?;
                    let blocks = extract_all_comments(&doc.text, 60);
                    if blocks.is_empty() {
                        return Err(Error::Invalid(
                            "No comment blocks found in active file".into(),
                        ));
                    }
                    let items = self.translate_comment_blocks(&blocks, &cfg)?;
                    let _ = host::post_view_message(
                        VIEW,
                        &json!({
                            "op": "doc-comments-list",
                            "path": editor.path(),
                            "items": items,
                        })
                        .to_string(),
                    );
                    Ok(())
                })();
                if let Err(err) = result {
                    self.post_error_to_view(op, &err);
                }
            }
            "doc-toggle-annotations" => {
                if let Err(err) = self.handle_toggle_doc_annotations(ctx, &cfg) {
                    self.post_error_to_view(op, &err);
                }
            }
            "doc-clear-annotations" => {
                for path in self.annotated_files.drain() {
                    let _ = host::set_font_decorations(&path, DECORATION_SET_COMMENTS, &[]);
                    let _ = host::set_actionable_decorations(&path, DECORATION_SET_COMMENTS, &[]);
                    let _ = host::set_decorations(&path, DECORATION_SET_COMMENTS, &[]);
                }
                let _ = host::clear_decorations(DECORATION_SET_COMMENTS);
                let _ = host::post_view_message(
                    VIEW,
                    &json!({ "op": "doc-annotations-status", "active": false }).to_string(),
                );
            }
            "doc-translate-file" => {
                if let Err(err) = self.handle_translate_document(ctx, &cfg) {
                    self.post_error_to_view(op, &err);
                }
            }
            "doc-open-diff" => {
                let left = payload.get("original").and_then(Value::as_str).unwrap_or("");
                let right = payload
                    .get("translation")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let file_name = payload.get("fileName").and_then(Value::as_str);
                if let Err(err) = host::open_diff(
                    &ContentDiff {
                        left: left.to_owned(),
                        right: right.to_owned(),
                        left_label: Some(if cfg.is_zh() { "原文" } else { "Original" }.into()),
                        right_label: Some(
                            if cfg.is_zh() { "译文" } else { "Translated" }.into(),
                        ),
                        title: Some(
                            if cfg.is_zh() {
                                "文档翻译对比"
                            } else {
                                "Document Translation Diff"
                            }
                            .into(),
                        ),
                    },
                    file_name,
                ) {
                    self.post_error_to_view(op, &err);
                }
            }
            "cache-clear" => {
                self.ensure_cache(cfg.cache_ttl_hours);
                let _ = storage::clear_cache(&mut self.cache);
                self.post_config_only(&cfg);
            }
            "test-connection" => {
                let engine = payload
                    .get("engine")
                    .and_then(Value::as_str)
                    .and_then(EngineId::parse)
                    .unwrap_or(cfg.engine);
                match translate_with_engine_mode(
                    engine,
                    "Hello",
                    "Hello",
                    "en",
                    &cfg.primary_language,
                    &cfg,
                    false,
                ) {
                    Ok(res) => {
                        let msg = if cfg.is_zh() {
                            format!(
                                "{} 连接成功 ({}ms): Hello → {}",
                                engine.display_name(true),
                                res.latency_ms,
                                res.translation
                            )
                        } else {
                            format!(
                                "{} OK ({}ms): Hello -> {}",
                                engine.display_name(false),
                                res.latency_ms,
                                res.translation
                            )
                        };
                        let title = if cfg.is_zh() { "连接测试成功" } else { "Connection Test Passed" };
                        let _ = host::message(NotificationLevel::Info, title, &msg);
                        self.broadcast_view_and_tabs(
                            &json!({ "op": "test-connection-result", "ok": true, "message": msg })
                                .to_string(),
                        );
                    }
                    Err(Error::Denied(cap)) => {
                        self.post_error_to_view(op, &Error::Denied(cap.clone()));
                        self.notify_permission_retry(
                            PendingAction::TestConnection { engine },
                            &cap,
                            &cfg,
                        );
                    }
                    Err(err) => {
                        if matches!(err, Error::Invalid(_)) {
                            self.maybe_notify_binding_for_engine(engine, &cfg);
                        }
                        let title = if cfg.is_zh() { "连接测试失败" } else { "Connection Test Failed" };
                        let _ = host::message(NotificationLevel::Error, title, &err.to_string());
                        self.broadcast_view_and_tabs(
                            &json!({
                                "op": "test-connection-result",
                                "ok": false,
                                "message": err.to_string()
                            })
                            .to_string(),
                        );
                    }
                }
            }
            other => {
                host::log(LogLevel::Debug, &format!("Unhandled view message op: {other}"));
            }
        }
        Ok(())
    }
}

impl TranslationPlugin {
    /// Asks the IDE to ask this plugin's `rendered-doc` provider again for `path`.
    fn refresh_rendered_docs(&self, ctx: &Invocation, path: &str) -> Result<(), Error> {
        let project = ctx
            .project()
            .ok_or_else(|| Error::Invalid("No project is open".into()))?;
        let root = project.root()?;
        let root = root.trim_end_matches(['/', '\\']);
        let relative = path
            .strip_prefix(root)
            .map(|rest| rest.trim_start_matches(['/', '\\']).replace('\\', "/"))
            .filter(|rest| !rest.is_empty());
        project.refresh_rendered_docs(relative.as_deref())
    }

    /// "Translate Documentation" on a rendered doc comment: translates its rendered HTML
    /// or shows the cached translation again, then re-renders the comment.
    /// Uses a window-bound detached task and call-budget checks so multi-step / queued
    /// translations show persistent cancellable status-bar progress across timer ticks.
    fn handle_translate_rendered_doc(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let doc = crate::rendered_doc::RenderedDocArg::parse(arg)?;
        let key = doc.key();
        let token = crate::rendered_doc::translator_token(cfg);
        if self.rendered_docs.can_reuse(&key, &token) {
            self.rendered_docs.enable(&key);
            self.refresh_rendered_docs(ctx, &doc.path)?;
            return Ok(None);
        }
        let protected = crate::rendered_doc::protect_html(&doc.html);
        if !crate::rendered_doc::has_translatable_text(&protected) {
            let msg = if cfg.is_zh() {
                "没有可翻译的文本"
            } else {
                "Nothing to translate"
            };
            let err_html = crate::rendered_doc::error_html(&doc.html, msg, cfg.is_zh());
            self.rendered_docs
                .store(&key, err_html, cfg.engine.as_str(), &token, true);
            self.refresh_rendered_docs(ctx, &doc.path)?;
            return Ok(None);
        }

        let title = if cfg.is_zh() {
            "正在翻译文档注释..."
        } else {
            "Translating documentation..."
        };
        let job = self.rendered_doc_job.get_or_insert_with(|| {
            let task = host::begin_detached_task(RENDERED_DOC_TASK_ID, title).ok();
            RenderedDocJob {
                task,
                queue: VecDeque::new(),
                completed: 0,
                total: 0,
            }
        });
        if !job.queue.iter().any(|item| item.key == key) {
            job.queue.push_back(PendingRenderedDocItem {
                key,
                path: doc.path,
                html: doc.html,
                token,
                protected,
            });
            job.total += 1;
        }
        self.step_rendered_doc_job(ctx, cfg)
    }

    fn step_rendered_doc_job(
        &mut self,
        ctx: &Invocation,
        cfg: &TranslationConfig,
    ) -> Result<Option<String>, Error> {
        // Fallback when `begin_detached_task` failed (e.g. detached-task limit reached):
        // keep any call-scoped `begin_task` handle strictly local to this tick.
        let call_task = if self
            .rendered_doc_job
            .as_ref()
            .is_some_and(|job| job.task.is_none())
        {
            let title = if cfg.is_zh() {
                "正在翻译文档注释..."
            } else {
                "Translating documentation..."
            };
            Some(host::begin_task(title, true))
        } else {
            None
        };

        loop {
            let next_item = {
                let Some(job) = self.rendered_doc_job.as_mut() else {
                    return Ok(None);
                };
                if job
                    .task
                    .as_ref()
                    .or(call_task.as_ref())
                    .is_some_and(host::Task::is_cancelled)
                {
                    host::cancel_schedule(RENDERED_DOC_TIMER_ID);
                    self.rendered_doc_job = None;
                    return Err(Error::Cancelled);
                }
                if job.queue.is_empty() {
                    host::cancel_schedule(RENDERED_DOC_TIMER_ID);
                    self.rendered_doc_job = None;
                    return Ok(None);
                }
                if call_budget_low(CALL_BUDGET_MARGIN_MS) {
                    if let Some(task) = job.task.as_ref().or(call_task.as_ref()) {
                        task.report(
                            job.completed,
                            Some(job.total.max(1)),
                            Some(if cfg.is_zh() {
                                "后台继续翻译文档…"
                            } else {
                                "Continuing in background..."
                            }),
                        );
                    }
                    let _ = host::schedule(RENDERED_DOC_TIMER_ID, RENDERED_DOC_STEP_DELAY_MS);
                    return Ok(None);
                }
                if let Some(task) = job.task.as_ref().or(call_task.as_ref()) {
                    task.report(job.completed, Some(job.total.max(1)), None);
                }
                job.queue.pop_front()
            };

            let Some(item) = next_item else {
                continue;
            };

            let translated = self
                .translate_cached_or_live_ext(
                    &item.html,
                    &item.protected.query,
                    &cfg.source_language,
                    &cfg.target_language,
                    cfg.engine,
                    cfg,
                    true,
                    false,
                )
                .and_then(|res| {
                    crate::rendered_doc::restore_html(&res.translation, &item.protected)
                        .ok_or_else(|| {
                            Error::Failed(
                                if cfg.is_zh() {
                                    "翻译结果丢失了格式占位符，请重试或切换翻译引擎"
                                } else {
                                    "The translation lost formatting placeholders; retry or switch engines"
                                }
                                .into(),
                            )
                        })
                });

            if self.rendered_doc_job.as_ref().is_none_or(|job| {
                job.task
                    .as_ref()
                    .or(call_task.as_ref())
                    .is_some_and(host::Task::is_cancelled)
            }) {
                host::cancel_schedule(RENDERED_DOC_TIMER_ID);
                self.rendered_doc_job = None;
                return Err(Error::Cancelled);
            }

            let (html, has_error) = match translated {
                Ok(html) => (html, false),
                Err(e) => (
                    crate::rendered_doc::error_html(&item.html, &format!("{e}"), cfg.is_zh()),
                    true,
                ),
            };
            self.rendered_docs
                .store(&item.key, html, cfg.engine.as_str(), &item.token, has_error);
            self.refresh_rendered_docs(ctx, &item.path)?;

            if let Some(job) = self.rendered_doc_job.as_mut() {
                job.completed += 1;
                if let Some(task) = job.task.as_ref().or(call_task.as_ref()) {
                    task.report(job.completed, Some(job.total.max(1)), None);
                }
            }
        }
    }

    /// "Show Original Documentation": hides the translation of the rendered doc comment.
    fn handle_show_original_rendered_doc(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let doc = crate::rendered_doc::RenderedDocArg::parse(arg)?;
        let key = doc.key();
        if let Some(job) = self.rendered_doc_job.as_mut() {
            job.queue.retain(|item| item.key != key);
            if job.queue.is_empty() {
                host::cancel_schedule(RENDERED_DOC_TIMER_ID);
                self.rendered_doc_job = None;
            }
        }
        if self.rendered_docs.disable(&key) {
            self.refresh_rendered_docs(ctx, &doc.path)?;
        }
        Ok(None)
    }
}

impl openidea_plugin::rendered_doc::RenderedDocProvider for TranslationPlugin {
    fn render(&mut self, doc: &openidea_plugin::rendered_doc::RenderedDoc) -> Option<String> {
        self.rendered_docs.render(doc)
    }
}

impl HoverProvider for TranslationPlugin {
    fn hover(&mut self, doc: &HoverDocument, at: Position) -> Option<Hover> {
        let cfg = TranslationConfig::load();
        if !cfg.show_hover_translation {
            return None;
        }
        self.ensure_cache(cfg.cache_ttl_hours);

        if cfg.hover_comment_translation != "off"
            && let Some(block) = extract_comment_block_strictly_at(&doc.text, at)
        {
            let cleaned = apply_ignore_regexp(&block.clean_text, &cfg.ignore_regexp);
            if let Some(cached) = lookup_comment_cache(&self.cache, &cleaned, &block.raw_text) {
                let title = if cfg.is_zh() {
                    "注释翻译"
                } else {
                    "Comment Translation"
                };
                let md = format!(
                    "**{title}** · *{}*\n\n{}",
                    cached.engine, cached.translation
                );
                return Some(Hover::new(md).range(block.range));
            }
        }

        let target = extract_editor_target_with_options(
            &doc.text,
            Range::new(at, at),
            &cfg.auto_selection_mode,
            cfg.auto_split_words,
            &cfg.separators,
            &cfg.ignore_regexp,
        )?;
        let wordbook = load_wordbook();
        let split_opt = if target.was_split {
            Some(target.query_text.as_str())
        } else {
            None
        };

        if let Some(wb) = find_wordbook(&wordbook, &target.raw_text, split_opt) {
            let mut md = format!("**{}**", wb.word);
            if !wb.phonetic.is_empty() {
                md.push_str(&format!(" `/{}/`", wb.phonetic.trim_matches('/')));
            }
            md.push_str(" ★\n\n");
            md.push_str(&format!("**{}**", wb.translation));
            if !wb.explains.is_empty() {
                md.push_str("\n\n");
                for ex in wb.explains.iter().take(4) {
                    md.push_str(&format!("- {ex}\n"));
                }
            }
            if !wb.note.is_empty() {
                md.push_str(&format!("\n> {}", wb.note));
            }
            return Some(Hover::new(md).range(target.range));
        }

        let cached = lookup_cache_by_term(&self.cache, &target.raw_text, split_opt)?;
        let mut md = format!("**{}**", target.raw_text);
        if target.was_split {
            md.push_str(&format!(" *({})*", target.query_text));
        }
        if let Some(p) = cached
            .phonetics
            .us
            .as_deref()
            .or(cached.phonetics.uk.as_deref())
            .or(cached.phonetics.general.as_deref())
        {
            md.push_str(&format!(" `/{}/`", p.trim_matches('/')));
        }
        md.push_str(&format!(" · *{}*\n\n**{}**", cached.engine, cached.translation));
        for entry in cached.dict.iter().take(3) {
            let line = if !entry.explains.is_empty() {
                entry.explains.join("; ")
            } else {
                entry.terms.join(", ")
            };
            if !line.is_empty() {
                if entry.pos.is_empty() {
                    md.push_str(&format!("\n- {line}"));
                } else {
                    md.push_str(&format!("\n- *{}* {line}", entry.pos));
                }
            }
        }
        Some(Hover::new(md).range(target.range))
    }
}

impl Providers for TranslationPlugin {
    fn code_actions(&mut self, doc: &ProviderDocument, selection: Range) -> Vec<CodeAction> {
        let cfg = TranslationConfig::load();
        let Some(target) = extract_editor_target_with_options(
            &doc.text,
            selection,
            &cfg.auto_selection_mode,
            cfg.auto_split_words,
            &cfg.separators,
            &cfg.ignore_regexp,
        ) else {
            return Vec::new();
        };
        if target.raw_text.len() > 2_000 {
            return Vec::new();
        }
        let has_non_ascii = !target.raw_text.is_ascii();
        let has_multi_part = target.was_split || target.raw_text.contains(' ');
        if selection.is_empty() && !has_non_ascii && !has_multi_part {
            return Vec::new();
        }
        let data = json!({
            "raw": target.raw_text,
            "query": target.query_text,
            "range": target.range,
        })
        .to_string();
        let title = if cfg.is_zh() {
            format!("翻译并替换 \"{}\"", truncate_label(&target.raw_text, 24))
        } else {
            format!("Translate & Replace \"{}\"", truncate_label(&target.raw_text, 24))
        };
        vec![CodeAction {
            title,
            kind: Some("refactor".into()),
            preferred: false,
            edits: Vec::new(),
            data: Some(data),
        }]
    }

    fn resolve_code_action(
        &mut self,
        doc: &ProviderDocument,
        mut action: CodeAction,
    ) -> Result<CodeAction, Error> {
        #[derive(Deserialize)]
        struct ActionData {
            raw: String,
            query: String,
            range: Range,
        }
        let data_str = action
            .data
            .as_deref()
            .ok_or_else(|| Error::Invalid("Missing code action data".into()))?;
        let data: ActionData = serde_json::from_str(data_str)
            .map_err(|e| Error::Invalid(format!("Invalid code action data: {e}")))?;

        let cfg = TranslationConfig::load();
        let (prefix, core_raw, suffix) = if cfg.keep_format {
            let (p, c, s) = preserve_format_wrapper(&data.raw);
            (p.to_owned(), c.to_owned(), s.to_owned())
        } else {
            (String::new(), data.raw.clone(), String::new())
        };
        let query = if cfg.keep_format && core_raw != data.raw {
            let cleaned = apply_ignore_regexp(&core_raw, &cfg.ignore_regexp);
            if cfg.auto_split_words {
                split_identifier_with_separators(&cleaned, &cfg.separators).unwrap_or(cleaned)
            } else {
                cleaned
            }
        } else {
            data.query.clone()
        };

        let res = self.translate_cached_or_live(
            &core_raw,
            &query,
            &cfg.source_language,
            &cfg.target_language,
            cfg.engine,
            &cfg,
        )?;
        let candidates = generate_replace_candidates_ext(
            &res.translation,
            &res.alternatives,
            &cfg.preferred_naming_style,
            cfg.strip_articles_in_identifier,
            &cfg.separators,
        );
        if candidates.is_empty() {
            return Err(Error::Cancelled);
        }
        let chosen = if cfg.auto_replace || candidates.len() == 1 {
            candidates[0].text.clone()
        } else {
            let items: Vec<PickItem> = candidates
                .iter()
                .map(|c| PickItem::new(&c.text, &c.text).description(&c.style))
                .collect();
            let title = if cfg.is_zh() {
                format!("替换 \"{}\" 为：", core_raw)
            } else {
                format!("Replace \"{}\" with:", core_raw)
            };
            match Self::pick_near_doc(&title, &doc.path, data.range.start.line, &items)? {
                Some(choice) => choice,
                None => return Err(Error::Cancelled),
            }
        };
        action.edits = vec![(
            doc.path.clone(),
            vec![TextEdit {
                range: data.range,
                text: format!("{prefix}{chosen}{suffix}"),
            }],
        )];
        Ok(action)
    }
}

impl SearchProvider for TranslationPlugin {
    fn search(
        &mut self,
        category: &str,
        query: &str,
        limit: u32,
        _ctx: &Invocation,
    ) -> Result<SearchPage, Error> {
        if category != "wordbook" {
            return Ok(SearchPage::default());
        }
        let cfg = TranslationConfig::load();
        let max = (limit as usize).clamp(1, 200);
        let q = query.trim().to_ascii_lowercase();
        let wordbook = load_wordbook();
        let mut scored: Vec<(u8, SearchItem)> = Vec::new();
        let mut seen = HashSet::new();

        for entry in &wordbook {
            let lw = entry.word.to_ascii_lowercase();
            let lt = entry.translation.to_ascii_lowercase();
            let ln = entry.note.to_ascii_lowercase();
            let tags_joined = entry.tags.join(", ").to_ascii_lowercase();

            let rank = if q.is_empty() {
                2
            } else if lw == q {
                0
            } else if lw.starts_with(&q) {
                1
            } else if lw.contains(&q)
                || lt.contains(&q)
                || tags_joined.contains(&q)
                || ln.contains(&q)
            {
                2
            } else {
                continue;
            };
            seen.insert(lw);
            let mut desc = entry.translation.clone();
            if !entry.phonetic.is_empty() {
                desc = format!("[{}] {}", entry.phonetic.trim_matches('/'), desc);
            }
            if !entry.tags.is_empty() {
                desc.push_str(&format!(" · #{}", entry.tags.join(" #")));
            }
            scored.push((
                rank,
                SearchItem {
                    id: entry.id.clone(),
                    title: entry.word.clone(),
                    description: Some(desc),
                    target: SearchTarget::Command {
                        id: "open-wordbook".into(),
                        arg: Some(entry.word.clone()),
                    },
                },
            ));
        }

        if !q.is_empty() {
            self.ensure_cache(cfg.cache_ttl_hours);
            for c in &self.cache {
                if seen.contains(&c.lower_original) {
                    continue;
                }
                if c.lower_original.contains(&q)
                    || c.result.translation.to_ascii_lowercase().contains(&q)
                {
                    seen.insert(c.lower_original.clone());
                    scored.push((
                        3,
                        SearchItem {
                            id: format!("cache:{}", c.lower_original),
                            title: c.result.original_text.clone(),
                            description: Some(format!("{} (cached)", c.result.translation)),
                            target: SearchTarget::Command {
                                id: "open-panel".into(),
                                arg: None,
                            },
                        },
                    ));
                }
            }
        }

        scored.sort_by_key(|(rank, _)| *rank);
        let has_more = scored.len() > max;
        let items: Vec<SearchItem> = scored.into_iter().take(max).map(|(_, it)| it).collect();
        Ok(SearchPage { items, has_more })
    }
}

impl HoverActions for TranslationPlugin {
    fn hover_actions(&mut self, doc: &LangDocument) -> Vec<HoverAction> {
        let blocks = extract_all_comments(&doc.text, 60);
        let cfg = TranslationConfig::load();
        let label = if cfg.is_zh() {
            "翻译此注释"
        } else {
            "Translate Comment"
        };
        blocks
            .into_iter()
            .map(|b| {
                let arg = json!({
                    "raw": b.raw_text,
                    "startLine": b.start_line,
                    "endLine": b.end_line,
                })
                .to_string();
                HoverAction {
                    line: b.start_line,
                    start_line: b.start_line,
                    end_line: b.end_line,
                    icon: Some("icons/translate.svg".to_owned()),
                    label: label.to_owned(),
                    tooltip: Some(if cfg.is_zh() {
                        "使用 Translation 插件翻译当前注释/文档块".to_owned()
                    } else {
                        "Translate this documentation/comment block".to_owned()
                    }),
                    command: "translate-doc".to_owned(),
                    argument: Some(arg),
                }
            })
            .collect()
    }
}

impl RunAnything for TranslationPlugin {
    fn suggest(&mut self, _project: &str, prefix: &str, text: &str) -> Vec<RunAnythingItem> {
        let trimmed = text.trim();
        let query = trimmed
            .strip_prefix(prefix)
            .unwrap_or(trimmed)
            .trim()
            .to_ascii_lowercase();
        let mut items = Vec::new();
        for (cmd, desc) in [
            ("quick", "Open Quick Translate dialog"),
            ("wotd", "Open Word of the Day"),
            ("panel", "Open Translation panel"),
            ("wordbook", "Open Word Book"),
            ("swap", "Swap source and target languages"),
            ("settings", "Open Translation settings"),
        ] {
            let line = format!("{prefix} {cmd}");
            if query.is_empty() || line.to_ascii_lowercase().contains(&query) {
                items.push(RunAnythingItem {
                    label: cmd.to_owned(),
                    detail: Some(desc.to_owned()),
                    line: Some(line),
                });
            }
        }
        for e in EngineId::ALL {
            let line = format!("{prefix} engine {}", e.as_str());
            if query.is_empty() || line.to_ascii_lowercase().contains(&query) {
                items.push(RunAnythingItem {
                    label: format!("engine {}", e.as_str()),
                    detail: Some(format!("Switch engine to {}", e.short_label())),
                    line: Some(line),
                });
            }
        }
        items.truncate(80);
        items
    }

    fn run(&mut self, _project: &str, prefix: &str, line: &str) -> bool {
        let cfg = TranslationConfig::load();
        let rest = line
            .trim()
            .strip_prefix(prefix)
            .unwrap_or(line.trim())
            .trim();
        let (sub, arg) = match rest.split_once(char::is_whitespace) {
            Some((s, a)) => (s.trim().to_ascii_lowercase(), a.trim()),
            None => (rest.to_ascii_lowercase(), ""),
        };
        match sub.as_str() {
            "" | "panel" => {
                let _ = host::reveal_view(VIEW);
                self.post_full_state(&cfg);
                true
            }
            "quick" => {
                let _ = host::reveal_view(VIEW_DIALOG_QUICK);
                self.post_full_state_for_view(VIEW_DIALOG_QUICK, &cfg);
                true
            }
            "wotd" => {
                let _ = host::reveal_view(VIEW_DIALOG_WOTD);
                self.post_full_state_for_view(VIEW_DIALOG_WOTD, &cfg);
                true
            }
            "wordbook" => {
                let _ = host::reveal_view(VIEW);
                self.post_full_state(&cfg);
                let _ = host::post_view_message(
                    VIEW,
                    &json!({ "op": "navigate", "tab": "wordbook", "query": arg }).to_string(),
                );
                true
            }
            "settings" => {
                let _ = host::open_settings(None);
                true
            }
            "engine" => {
                if let Some(eng) = EngineId::parse(arg) {
                    let _ = config::set_engine_override(eng);
                    let updated = TranslationConfig::load();
                    refresh_status_menu(&updated);
                    self.post_config_only(&updated);
                    return true;
                }
                false
            }
            _ => {
                let raw_text = rest.trim();
                if raw_text.is_empty() {
                    return false;
                }
                if let Ok(res) = self.translate_cached_or_live(
                    raw_text,
                    raw_text,
                    &cfg.source_language,
                    &cfg.target_language,
                    cfg.engine,
                    &cfg,
                ) {
                    let anchor = resolve_popup_anchor(&cfg.popup_position, None, None);
                    self.popup_anchor = Some(anchor);
                    self.post_result_to_view(&res, &cfg);
                    self.show_translation_popup(&res, anchor, &cfg);
                }
                true
            }
        }
    }
}

fn compute_popup_anchor_for_viewport(
    visible_lines: Option<(u32, u32)>,
    range: Option<Range>,
) -> &'static str {
    let (Some((first, last)), Some(range)) = (visible_lines, range) else {
        return "bottom-right";
    };
    let sel_line = range.start.line + range.end.line.saturating_sub(range.start.line) / 2;
    let sel_col = range.start.character;
    let span = last.saturating_sub(first).max(1) as f32;
    let v_pos = if sel_line <= first {
        0.0
    } else if sel_line >= last {
        1.0
    } else {
        (sel_line - first) as f32 / span
    };

    // Place the overlay away from the selected line/column without hugging the left sidebar.
    if v_pos < 0.40 {
        if sel_col < 60 {
            "bottom-center"
        } else {
            "bottom-right"
        }
    } else if v_pos <= 0.65 {
        if sel_col < 60 {
            "middle-right"
        } else {
            "top-center"
        }
    } else if sel_col < 60 {
        "top-center"
    } else {
        "top-right"
    }
}

fn compute_near_selection_anchor_for_viewport(
    visible_lines: Option<(u32, u32)>,
    range: Option<Range>,
) -> &'static str {
    let (Some((first, last)), Some(range)) = (visible_lines, range) else {
        return "center";
    };
    let sel_line = range.start.line + range.end.line.saturating_sub(range.start.line) / 2;
    let sel_col = range.start.character;
    let span = last.saturating_sub(first).max(1) as f32;
    let v_pos = if sel_line <= first {
        0.0
    } else if sel_line >= last {
        1.0
    } else {
        (sel_line - first) as f32 / span
    };

    // Place the overlay adjacent above or below the selected line (centered when possible
    // rather than pushed to the outer window edge).
    let far_right = sel_col >= 90;
    if v_pos < 0.35 {
        // Selection near top of viewport -> display directly below it in the middle band.
        if far_right { "middle-right" } else { "center" }
    } else if v_pos <= 0.65 {
        // Selection near vertical middle -> display directly above it near top-center.
        if far_right { "top-right" } else { "top-center" }
    } else {
        // Selection near bottom of viewport -> display directly above it in the middle band.
        if far_right { "middle-right" } else { "center" }
    }
}

fn resolve_popup_anchor_for_viewport(
    position: &str,
    visible_lines: Option<(u32, u32)>,
    range: Option<Range>,
) -> &'static str {
    match position {
        "top-left" => "top-left",
        "top-center" => "top-center",
        "top-right" => "top-right",
        "middle-left" => "middle-left",
        "center" => "center",
        "middle-right" => "middle-right",
        "bottom-left" => "bottom-left",
        "bottom-center" => "bottom-center",
        "bottom-right" => "bottom-right",
        "near-selection" => compute_near_selection_anchor_for_viewport(visible_lines, range),
        _ => compute_popup_anchor_for_viewport(visible_lines, range),
    }
}

fn resolve_popup_anchor(
    position: &str,
    editor: Option<&TextEditor>,
    range: Option<Range>,
) -> &'static str {
    let visible_lines = editor.and_then(|ed| ed.visible_lines().ok().flatten());
    resolve_popup_anchor_for_viewport(position, visible_lines, range)
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

fn fnv1a_64(parts: &[&str]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for b in part.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn should_auto_pretranslate_comments(cfg: &TranslationConfig) -> bool {
    match cfg.hover_comment_translation.as_str() {
        "auto-all" => true,
        "auto-free" => {
            (cfg.engine == EngineId::Microsoft && cfg.microsoft_mode == "edge-free")
                || (cfg.engine == EngineId::Google && cfg.google_mode == "free")
        }
        _ => false,
    }
}

fn comment_needs_pretranslation(cleaned: &str, cfg: &TranslationConfig) -> bool {
    let trimmed = cleaned.trim();
    let chars = trimmed.chars().count();
    if !(3..=800).contains(&chars) {
        return false;
    }
    if !trimmed
        .chars()
        .any(|c| c.is_alphabetic() || ('\u{4E00}'..='\u{9FFF}').contains(&c))
    {
        return false;
    }
    let resolved_tgt = if cfg.target_language == "auto" {
        cfg.primary_language.as_str()
    } else {
        cfg.target_language.as_str()
    };
    let detected = detect_script_language(trimmed);
    !detected.eq_ignore_ascii_case(resolved_tgt)
}

impl TranslationPlugin {
    fn pretranslate_editor_comments(&mut self, editor: &TextEditor, cfg: &TranslationConfig) {
        if !cfg.show_hover_translation
            || !cfg.cache_enabled
            || !should_auto_pretranslate_comments(cfg)
        {
            return;
        }
        let now = unix_millis_now();
        if now < self.pretranslate_failed_until_ms {
            return;
        }
        let Ok(doc) = editor.document() else {
            return;
        };
        if doc.text.len() > 256 * 1024 {
            return;
        }
        let path = editor.path();
        let file_hash = fnv1a_64(&[
            &doc.text,
            cfg.engine.as_str(),
            &cfg.source_language,
            &cfg.target_language,
            &cfg.primary_language,
            &cfg.hover_comment_translation,
        ]);
        if self.pretranslated_files.get(&path) == Some(&file_hash) {
            return;
        }

        self.ensure_cache(cfg.cache_ttl_hours);
        let blocks = extract_all_comments(&doc.text, 24);
        let mut batch = Vec::new();
        let mut total_chars = 0usize;
        let mut seen = HashSet::new();
        for block in blocks {
            let cleaned = apply_ignore_regexp(&block.clean_text, &cfg.ignore_regexp);
            if cleaned.trim().is_empty() || !seen.insert(cleaned.clone()) {
                continue;
            }
            if !comment_needs_pretranslation(&cleaned, cfg) {
                continue;
            }
            if lookup_comment_cache(&self.cache, &cleaned, &block.raw_text).is_some() {
                continue;
            }
            let prot = if cfg.preserve_inline_tags_in_doc {
                Some(protect_inline_tags(&cleaned))
            } else {
                None
            };
            let query = prot
                .as_ref()
                .map_or_else(|| cleaned.clone(), |p| p.text.clone());
            let q_chars = query.chars().count();
            if !batch.is_empty() && (batch.len() >= 16 || total_chars + q_chars > 3500) {
                break;
            }
            total_chars += q_chars;
            batch.push((block.raw_text, cleaned, query, prot));
        }

        if batch.is_empty() {
            if self.pretranslated_files.len() >= 64 {
                self.pretranslated_files.clear();
            }
            self.pretranslated_files.insert(path, file_hash);
            return;
        }
        if call_budget_low(CALL_BUDGET_MARGIN_MS) {
            return;
        }

        let joined_query = if batch.len() == 1 {
            batch[0].2.clone()
        } else {
            let mut combined = String::new();
            for (idx, item) in batch.iter().enumerate() {
                if idx > 0 {
                    combined.push_str(&format!("\n\n[[OICMT_{}]]\n\n", idx - 1));
                }
                combined.push_str(&item.2);
            }
            combined
        };

        let last_tgt = config::last_target_language();
        let (resolved_src, resolved_tgt) = resolve_lang_pair_with_strategy(
            &joined_query,
            &cfg.source_language,
            &cfg.target_language,
            &cfg.primary_language,
            &cfg.secondary_language,
            &cfg.target_language_selection,
            last_tgt.as_deref(),
        );

        let translated = match translate_with_engine_mode(
            cfg.engine,
            &joined_query,
            &joined_query,
            &resolved_src,
            &resolved_tgt,
            cfg,
            true,
        ) {
            Ok(res) => res,
            Err(_) => {
                self.pretranslate_failed_until_ms = now.saturating_add(60_000);
                return;
            }
        };

        let parts: Vec<String> = if batch.len() == 1 {
            vec![translated.translation.clone()]
        } else {
            let Ok(sep_re) = regex::Regex::new(r"(?i)\[\[\s*OICMT_\d+\s*\]\]") else {
                return;
            };
            sep_re
                .split(&translated.translation)
                .map(|s| s.trim().to_owned())
                .collect()
        };

        if parts.len() == batch.len() {
            for ((raw, cleaned, _, prot), part) in batch.into_iter().zip(parts.into_iter()) {
                if part.is_empty() {
                    continue;
                }
                let final_translation = prot
                    .as_ref()
                    .map_or(part.clone(), |p| restore_inline_tags(&part, &p.tags));
                let mut item_res = TranslationResult {
                    engine: translated.engine.clone(),
                    original_text: raw,
                    query_text: cleaned,
                    translation: final_translation,
                    source_lang: translated.source_lang.clone(),
                    target_lang: translated.target_lang.clone(),
                    ..TranslationResult::default()
                };
                item_res.from_cache = false;
                store_cache_entry_with_mode(
                    &mut self.cache,
                    cfg.engine.as_str(),
                    &resolved_src,
                    &resolved_tgt,
                    "doc",
                    &item_res,
                );
            }
            if self.pretranslated_files.len() >= 64 {
                self.pretranslated_files.clear();
            }
            self.pretranslated_files.insert(path, file_hash);
        }
    }
}

register_plugin!(
    TranslationPlugin,
    views,
    hover,
    providers,
    search,
    hover_actions,
    hover_append,
    rendered_doc,
    run_anything
);

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::HttpResponse;
    use openidea_plugin::mock::MockHost;

    fn setup_host() -> MockHost {
        MockHost::install().with_capabilities(&[
            "editor.read",
            "editor.write",
            "clipboard",
            "clipboard.read",
            "storage",
            "events",
            "project.read",
            "secrets",
            "net:edge.microsoft.com",
            "net:translate.googleapis.com",
            "net:dict.youdao.com",
        ])
    }

    fn ms_resp(text: &str) -> Vec<u8> {
        serde_json::json!([{
            "detectedLanguage": { "language": "en" },
            "translations": [{ "text": text, "to": "zh-Hans" }]
        }])
        .to_string()
        .into_bytes()
    }

    #[test]
    fn activate_subscribes_events_and_sets_status_menu() {
        let host = setup_host();
        let mut plugin = TranslationPlugin::default();
        plugin.activate(&host.context("ruyimg.translation")).unwrap();
        assert!(host.subscriptions().contains(&EventKind::SettingsChanged));
        assert!(host.subscriptions().contains(&EventKind::ContentTabAction));
        assert!(host.subscriptions().contains(&EventKind::WebsocketReady));
        assert!(host.status_items().contains_key(STATUS_ID));
        assert!(!host.status_menu(STATUS_ID).is_empty());
    }

    #[test]
    fn translate_inclusive_exclusive_and_and_copy_commands_work() {
        let host = setup_host();
        host.on_fetch(|req| {
            let body_text = String::from_utf8(req.body.clone().unwrap_or_default()).unwrap_or_default();
            let word = if body_text.contains("Profile") && !body_text.contains("user") {
                "个人资料"
            } else {
                "用户个人资料"
            };
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp(word),
            })
        });
        host.open_editor("/proj/src/lib.rs", "rust", "let userProfile = 1;", &[(0, 10, 0, 10)]);
        let mut plugin = TranslationPlugin::default();

        plugin.run_command("translate-exclusive", &host.invocation(), None).unwrap();
        assert_eq!(plugin.last_result.as_ref().unwrap().translation, "个人资料");

        plugin.run_command("translate-inclusive", &host.invocation(), None).unwrap();
        assert_eq!(plugin.last_result.as_ref().unwrap().translation, "用户个人资料");

        let msg = plugin.run_command("translate-and-copy", &host.invocation(), None).unwrap().unwrap();
        assert!(msg.contains("用户个人资料"));
        assert_eq!(host.clipboard().as_deref(), Some("用户个人资料"));
    }

    #[test]
    fn translate_and_replace_updates_editor_text_and_supports_auto_replace_and_multicursor() {
        let host = setup_host();
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: br#"[{"detectedLanguage":{"language":"zh-Hans"},"translations":[{"text":"user authentication service","to":"en"}]}]"#
                    .to_vec(),
            })
        });
        host.open_editor("/proj/src/main.rs", "rust", "let 用户认证服务 = 1;", &[(0, 4, 0, 10)]);
        host.answer_next_prompt(Some(&["userAuthenticationService"]));

        let mut plugin = TranslationPlugin::default();
        plugin.run_command("translate-and-replace", &host.invocation(), None).unwrap();
        assert_eq!(host.editor_text(), "let userAuthenticationService = 1;");

        // Auto-replace + multi-cursor + keepFormat quotes
        host.set_setting("autoReplace", "true");
        host.set_setting("preferredNamingStyle", "\"snake_case\"");
        host.open_editor(
            "/proj/src/multi.rs",
            "rust",
            "let a = \"用户认证\";\nlet b = \"用户认证\";\n",
            &[(0, 8, 0, 14), (1, 8, 1, 14)],
        );
        plugin.run_command("translate-and-replace", &host.invocation(), None).unwrap();
        assert_eq!(
            host.editor_text(),
            "let a = \"user_authentication_service\";\nlet b = \"user_authentication_service\";\n"
        );
    }

    #[test]
    fn word_of_the_day_and_clipboard_and_startup_wotd_work() {
        let host = setup_host();
        upsert_wordbook_entry(WordBookEntry {
            id: "w-wotd".into(),
            word: "idempotent".into(),
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            translation: "幂等的".into(),
            phonetic: "/ˌaɪdɛmˈpoʊtənt/".into(),
            explains: vec!["adj. 幂等的".into()],
            tags: vec![],
            note: String::new(),
            source_file: String::new(),
            created_at_ms: 1,
            review_count: 0,
            mastered: false,
        })
        .unwrap();

        host.set_setting("showWordsOnStartup", "true");
        let mut plugin = TranslationPlugin::default();
        plugin.activate(&host.context("ruyimg.translation")).unwrap();
        assert!(
            host.notifications_with_actions()
                .iter()
                .any(|n| n.notification.title.contains("idempotent"))
        );

        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("剪贴板文本"),
            })
        });
        host.set_clipboard(Some("clipboard text"), None);
        plugin.run_command("translate-clipboard", &host.invocation(), None).unwrap();
        assert_eq!(plugin.last_result.as_ref().unwrap().translation, "剪贴板文本");
    }

    #[test]
    fn websocket_ready_event_streams_edge_tts_and_falls_back_on_empty_close() {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "project.read",
            "net:speech.platform.bing.com",
            "net:dict.youdao.com",
        ]);
        host.set_project_root(Some("/proj"));
        host.set_setting("ttsEngine", "\"edge\"");
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: b"FALLBACK_YD".to_vec(),
            })
        });

        let mut plugin = TranslationPlugin::default();
        // 1) Normal Edge TTS WebSocket completion
        plugin
            .handle(
                VIEW,
                ViewEvent::Message(r#"{"op":"tts","text":"resilient","lang":"en"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        let ws1 = host.websockets().pop().unwrap();
        let hdr = b"Path:audio\r\n\r\n";
        let mut frame = Vec::new();
        frame.extend_from_slice(&(hdr.len() as u16).to_be_bytes());
        frame.extend_from_slice(hdr);
        frame.extend_from_slice(b"EDGE_AUDIO");
        host.push_websocket_message(ws1.id, &frame).unwrap();
        host.close_websocket(ws1.id).unwrap();
        plugin.handle_events(
            &[Event::WebSocketReady(openidea_plugin::WebSocketReady {
                plugin_id: "ruyimg.translation".into(),
                connection: ws1.id,
            })],
            &host.invocation(),
        );
        assert!(host
            .view_messages()
            .iter()
            .any(|(_, m)| m.contains("\"engine\":\"edge\"")));

        // 2) Empty close triggers automatic fallback to Youdao HTTP
        plugin
            .handle(
                VIEW,
                ViewEvent::Message(r#"{"op":"tts","text":"hello","lang":"en"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        let ws2 = host.websockets().into_iter().find(|s| s.id != ws1.id).unwrap();
        host.close_websocket(ws2.id).unwrap();
        plugin.handle_events(
            &[Event::WebSocketReady(openidea_plugin::WebSocketReady {
                plugin_id: "ruyimg.translation".into(),
                connection: ws2.id,
            })],
            &host.invocation(),
        );
        assert!(host
            .view_messages()
            .iter()
            .any(|(_, m)| m.contains("\"engine\":\"youdao\"")));
    }

    #[test]
    fn hover_reads_wordbook_and_cache_with_zero_network() {
        let host = setup_host();
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("获取用户资料"),
            })
        });
        host.open_editor("/proj/src/lib.rs", "rust", "fn getUserProfile() {}", &[(0, 5, 0, 5)]);

        let mut plugin = TranslationPlugin::default();
        plugin.run_command("translate", &host.invocation(), None).unwrap();
        let reqs_before_hover = host.requests().len();

        let h = plugin
            .hover(
                &HoverDocument {
                    path: "/proj/src/lib.rs".into(),
                    language: "rust".into(),
                    version: 1,
                    text: "fn getUserProfile() {}".into(),
                },
                Position::new(0, 5),
            )
            .unwrap();
        assert!(h.markdown.contains("获取用户资料"));
        assert_eq!(host.requests().len(), reqs_before_hover);

        plugin.run_command("add-to-wordbook", &host.invocation(), None).unwrap();
        let h2 = plugin
            .hover(
                &HoverDocument {
                    path: "/proj/src/lib.rs".into(),
                    language: "rust".into(),
                    version: 1,
                    text: "fn getUserProfile() {}".into(),
                },
                Position::new(0, 5),
            )
            .unwrap();
        assert!(h2.markdown.contains('★'));
    }

    #[test]
    fn toggle_doc_annotations_sets_and_clears_decorations() {
        let host = setup_host();
        host.set_project_root(Some("/proj"));
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("初始化数据库连接池"),
            })
        });
        host.open_editor(
            "/proj/src/db.rs",
            "rust",
            "// Initialize database connection pool\nfn init() {}\n",
            &[(0, 0, 0, 0)],
        );

        let mut plugin = TranslationPlugin::default();
        plugin.run_command("toggle-doc-annotations", &host.invocation(), None).unwrap();
        let decs = host.font_decorations();
        let items = decs
            .get(&(DECORATION_SET_COMMENTS.into(), "/proj/src/db.rs".into()))
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].after.as_deref(), Some("  // 初始化数据库连接池"));
        assert!(!items[0].hover.as_deref().unwrap_or("").contains("**"));
        assert!(items[0].markdown_hover.as_deref().unwrap_or("").contains("**Translation"));
        assert_eq!(
            items[0].colors.as_ref().and_then(|c| c.foreground.as_deref()),
            Some(DEFAULT_INLINE_COLOR_LIGHT)
        );
        assert_eq!(
            items[0].font,
            Some(DecorationFont {
                family: Some(DecorationFontFamily::Ui),
                size_percent: Some(92),
                weight: None,
                style: Some(DecorationFontStyle::Italic),
            })
        );
        assert!(items[0].actions.iter().any(|a| a.command == "open-panel"));
        assert!(items[0].actions.iter().any(|a| a.command == "translate-doc"));
        assert!(items[0].actions.iter().any(|a| a.command == "toggle-doc-annotations"));

        plugin.run_command("toggle-doc-annotations", &host.invocation(), None).unwrap();
        let decs_after = host.font_decorations();
        assert!(
            decs_after
                .get(&(DECORATION_SET_COMMENTS.into(), "/proj/src/db.rs".into()))
                .is_none_or(|v| v.is_empty())
        );
    }

    #[test]
    fn code_action_search_and_compare_engines_work() {
        let host = setup_host();
        host.on_fetch(|req| {
            let body = if req.url.contains("translate.googleapis.com") {
                br#"{"sentences":[{"trans":"query user order"}],"src":"zh-CN"}"#.to_vec()
            } else {
                br#"[{"detectedLanguage":{"language":"zh-Hans"},"translations":[{"text":"query user order","to":"en"}]}]"#.to_vec()
            };
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body,
            })
        });
        let mut plugin = TranslationPlugin::default();
        let pdoc = ProviderDocument {
            path: "/proj/src/svc.rs".into(),
            language: "rust".into(),
            version: 1,
            text: "fn 查询用户订单() {}".into(),
        };
        let actions = plugin.code_actions(&pdoc, Range::new(Position::new(0, 3), Position::new(0, 9)));
        assert_eq!(actions.len(), 1);
        host.answer_next_prompt(Some(&["queryUserOrder"]));
        let resolved = plugin.resolve_code_action(&pdoc, actions[0].clone()).unwrap();
        assert_eq!(resolved.edits[0].1[0].text, "queryUserOrder");

        plugin
            .handle(
                VIEW,
                ViewEvent::Message(
                    r#"{"op":"compare-engines","text":"cache","sourceLang":"en","targetLang":"zh-CN"}"#
                        .into(),
                ),
                &host.invocation(),
            )
            .unwrap();
        assert!(host
            .view_messages()
            .iter()
            .any(|(_, m)| m.contains("compare-results")));
    }

    #[test]
    fn webview_denied_host_notifies_and_retries_via_command() {
        let host = setup_host();
        host.set_setting("openaiBaseUrl", "\"https://api.deepseek.com/v1\"");
        let (ds_slot, _) = config::endpoint_secret_slot(
            config::SECRET_GROUP_OPENAI,
            "https://api.deepseek.com",
        )
        .unwrap();
        host.declare_secret(&ds_slot);
        let mut plugin = TranslationPlugin::default();
        // Configure per-origin secret slot for `https://api.deepseek.com` via command.
        host.answer_next_prompt(Some(&["sk-ds"]));
        plugin
            .run_command("bind-endpoint-key", &host.invocation(), Some("openai"))
            .unwrap();

        plugin
            .handle(
                VIEW,
                ViewEvent::Message(r#"{"op":"translate","text":"cache","engine":"openai","sourceLang":"en","targetLang":"zh-CN"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        assert_eq!(host.notifications_with_actions().len(), 1);
        assert_eq!(
            host.notifications_with_actions()[0].actions[0].command,
            "retry-pending-request"
        );

        let host2 = MockHost::install().with_capabilities(&[
            "storage",
            "secrets",
            "net:api.deepseek.com",
        ]);
        host2.set_setting("openaiBaseUrl", "\"https://api.deepseek.com/v1\"");
        host2.declare_secret(&ds_slot);
        host2.answer_next_prompt(Some(&["sk-ds"]));
        plugin
            .run_command("bind-endpoint-key", &host2.invocation(), Some("openai"))
            .unwrap();
        host2.on_fetch(|req| {
            assert!(
                req.headers
                    .contains(&("Authorization".into(), "Bearer sk-ds".into()))
            );
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: r#"{"choices":[{"message":{"content":"缓存"}}]}"#.as_bytes().to_vec(),
            })
        });
        plugin.run_command("retry-pending-request", &host2.invocation(), None).unwrap();
        assert!(host2.view_messages().iter().any(|(_, m)| m.contains("缓存")));
    }

    #[test]
    fn settings_changed_clears_matching_override_and_updates_status() {
        let host = setup_host();
        let mut plugin = TranslationPlugin::default();
        plugin.activate(&host.context("ruyimg.translation")).unwrap();
        plugin.run_command("switch-engine", &host.invocation(), Some("youdao")).unwrap();
        assert_eq!(TranslationConfig::load().engine, EngineId::Youdao);

        host.set_setting("engine", "\"google\"");
        plugin.handle_events(
            &[Event::Other {
                kind: "settings-changed".into(),
                data: r#"["ruyimg.translation.engine"]"#.into(),
            }],
            &host.invocation(),
        );
        assert_eq!(TranslationConfig::load().engine, EngineId::Google);
    }

    #[test]
    fn translate_doc_comment_bilingual_and_ipynb_work() {
        let host = setup_host();
        host.on_fetch(|req| {
            let body_text = String::from_utf8(req.body.clone().unwrap_or_default()).unwrap_or_default();
            let decoded = if body_text.contains("Hello") {
                "你好"
            } else if body_text.contains("Fetches") {
                "获取 [[TT_0]] 用户配置。"
            } else if body_text.contains("NotebookTitle") {
                "# 笔记本标题"
            } else {
                "文档正文译文"
            };
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp(decoded),
            })
        });

        let mut plugin = TranslationPlugin::default();
        host.open_editor(
            "/proj/src/doc.rs",
            "rust",
            "/**\n * Fetches {@link User} profile.\n */\nfn get() {}\n",
            &[(1, 4, 1, 4)],
        );
        plugin.run_command("translate-doc", &host.invocation(), None).unwrap();
        assert!(host.revealed_views().contains(&VIEW.to_owned()));
        assert!(host
            .view_messages()
            .iter()
            .any(|(_, m)| m.contains("doc-comment-result") && m.contains("{@link User}")));

        // Jupyter .ipynb translates markdown cells only
        host.open_editor(
            "/proj/analysis.ipynb",
            "json",
            r##"{"cells":[{"cell_type":"markdown","source":["# NotebookTitle"]},{"cell_type":"code","source":["x = 1"]}],"nbformat":4}"##,
            &[(0, 0, 0, 0)],
        );
        plugin.run_command("translate-document", &host.invocation(), None).unwrap();
        let nb_msg = host
            .view_messages()
            .into_iter()
            .rev()
            .find(|(_, m)| m.contains("doc-file-result"))
            .unwrap()
            .1;
        assert!(nb_msg.contains("# 笔记本标题"));
        assert!(nb_msg.contains("x = 1"));
    }

    #[test]
    fn rendered_doc_translation_toggles_provider_html_and_refresh() {
        let host = setup_host();
        host.set_project_root(Some("/proj"));
        let html = r#"<div class="cm-openidea-renderedDocBody"><p>The <code>String</code> class.</p></div>"#;
        let protected = crate::rendered_doc::protect_html(html);
        let translated = protected.query.replace("The ", "这个 ").replace(" class.", "类。");
        host.on_fetch(move |_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp(&translated),
            })
        });
        let mut plugin = TranslationPlugin::default();
        let doc = openidea_plugin::rendered_doc::RenderedDoc {
            path: "/proj/src/A.java".into(),
            language: "java".into(),
            style: "block".into(),
            start: 0,
            end: 12,
            text: "/** The class. */".into(),
            html: html.into(),
        };
        assert_eq!(plugin.rendered_docs.render(&doc), None);
        let arg = json!({
            "path": "/proj/src/A.java",
            "language": "java",
            "style": "block",
            "start": 0,
            "end": 12,
            "text": "/** The class. */",
            "html": html,
        })
        .to_string();

        plugin
            .run_command("translate-rendered-doc", &host.invocation(), Some(&arg))
            .unwrap();
        let shown = plugin.rendered_docs.render(&doc).expect("translated html");
        assert!(shown.contains("这个"), "{shown}");
        assert!(shown.contains("<code>String</code>"), "{shown}");
        assert!(shown.contains("类。"), "{shown}");
        assert_eq!(
            host.rendered_doc_refreshes(),
            vec![("/proj".to_owned(), Some("src/A.java".to_owned()))]
        );
        let fetches = host.fetches();

        plugin
            .run_command("show-original-rendered-doc", &host.invocation(), Some(&arg))
            .unwrap();
        assert_eq!(plugin.rendered_docs.render(&doc), None);
        assert_eq!(host.rendered_doc_refreshes().len(), 2);

        plugin
            .run_command("translate-rendered-doc", &host.invocation(), Some(&arg))
            .unwrap();
        assert_eq!(
            plugin.rendered_docs.render(&doc).as_deref(),
            Some(shown.as_str())
        );
        assert_eq!(host.fetches(), fetches, "toggling back on reuses the translation");
    }

    #[test]
    fn rendered_doc_translation_failure_shows_error_inline() {
        let host = setup_host();
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 500,
                headers: vec![],
                body: b"boom".to_vec(),
            })
        });
        let mut plugin = TranslationPlugin::default();
        let html = "<p>The class.</p>";
        let arg = json!({
            "path": "/proj/src/A.java",
            "language": "java",
            "style": "block",
            "start": 0,
            "end": 12,
            "text": "/** The class. */",
            "html": html,
        })
        .to_string();
        plugin
            .run_command("translate-rendered-doc", &host.invocation(), Some(&arg))
            .unwrap();
        let doc = openidea_plugin::rendered_doc::RenderedDoc {
            path: "/proj/src/A.java".into(),
            language: "java".into(),
            style: "block".into(),
            start: 0,
            end: 12,
            text: "/** The class. */".into(),
            html: html.into(),
        };
        let shown = plugin.rendered_docs.render(&doc).expect("error html");
        assert!(shown.starts_with(html));
        assert!(shown.contains("cm-openidea-renderedDocError"));
        // A failed translation is retried by Translate Documentation, not reused.
        let key = crate::rendered_doc::RenderedDocArg::parse(Some(&arg))
            .unwrap()
            .key();
        assert!(!plugin.rendered_docs.can_reuse(
            &key,
            &crate::rendered_doc::translator_token(&TranslationConfig::load())
        ));
    }

    #[test]
    fn quick_translate_swap_clear_cache_and_test_connection_work() {
        let host = setup_host();
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("你好"),
            })
        });
        host.answer_next_prompt(Some(&["hello world"]));

        let mut plugin = TranslationPlugin::default();
        plugin.run_command("quick-translate", &host.invocation(), None).unwrap();
        assert!(host.view_messages().iter().any(|(_, m)| m.contains("你好")));

        let msg = plugin
            .run_command("test-connection", &host.invocation(), None)
            .unwrap()
            .unwrap();
        assert!(msg.contains("Microsoft"));

        plugin.run_command("swap-languages", &host.invocation(), None).unwrap();
        let cfg = TranslationConfig::load();
        assert_eq!(cfg.source_language, "zh-CN");
        assert_eq!(cfg.target_language, "en");

        let cleared = plugin
            .run_command("clear-cache", &host.invocation(), None)
            .unwrap()
            .unwrap();
        assert!(cleared.contains("cleared") || cleared.contains("清空"));
        assert!(load_cache().is_empty());
    }

    #[test]
    fn document_preview_apply_rejects_stale_source_and_wordbook_csv_preserves_multiline() {
        let host = setup_host();
        host.on_fetch(|req| {
            let body_text = String::from_utf8(req.body.clone().unwrap_or_default()).unwrap_or_default();
            let text = if body_text.contains("Original text") {
                "translated text"
            } else {
                "你好\\n世界"
            };
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp(text),
            })
        });

        let mut plugin = TranslationPlugin::default();
        host.open_editor("/project/sample.md", "markdown", "Original text", &[(0, 0, 0, 0)]);
        plugin.run_command("translate-document", &host.invocation(), None).unwrap();

        // Simulate user editing the source document after preview creation
        host.type_in_editor("\nUSER-EDIT-AFTER-PREVIEW");
        let stale_payload = serde_json::json!({
            "requestId": "req-stale",
            "key": "doc-trans:sample.md",
            "action": "apply",
            "content": "translated text",
        })
        .to_string();
        plugin.handle_events(
            &[Event::Other {
                kind: "content-tab-action".into(),
                data: stale_payload,
            }],
            &host.invocation(),
        );
        assert_eq!(host.editor_text(), "Original text\nUSER-EDIT-AFTER-PREVIEW");

        // Control: fresh unchanged source applies cleanly
        host.open_editor("/project/fresh.md", "markdown", "Original text", &[(0, 0, 0, 0)]);
        plugin.run_command("translate-document", &host.invocation(), None).unwrap();
        let fresh_payload = serde_json::json!({
            "requestId": "req-fresh",
            "key": "doc-trans:fresh.md",
            "action": "apply",
            "content": "translated text",
        })
        .to_string();
        plugin.handle_events(
            &[Event::Other {
                kind: "content-tab-action".into(),
                data: fresh_payload,
            }],
            &host.invocation(),
        );
        assert_eq!(host.editor_text(), "translated text");

        // Exact Word Book multiline selection -> CSV export -> clear -> CSV import roundtrip
        host.open_editor("/project/words.txt", "plaintext", "hello\nworld", &[(0, 0, 1, 5)]);
        plugin.run_command("add-to-wordbook", &host.invocation(), None).unwrap();
        plugin
            .handle(
                VIEW,
                ViewEvent::Message(r#"{"op":"wordbook-export","format":"csv"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        let export_msg = host
            .view_messages()
            .into_iter()
            .rev()
            .find(|(_, m)| m.contains("export-data"))
            .unwrap()
            .1;
        let export_json: serde_json::Value = serde_json::from_str(&export_msg).unwrap();
        let csv_content = export_json["content"].as_str().unwrap().to_owned();

        save_wordbook(&[]).unwrap();
        plugin
            .handle(
                VIEW,
                ViewEvent::Message(
                    serde_json::json!({
                        "op": "wordbook-import",
                        "content": csv_content,
                    })
                    .to_string(),
                ),
                &host.invocation(),
            )
            .unwrap();
        let sync_msg = host
            .view_messages()
            .into_iter()
            .rev()
            .find(|(_, m)| m.contains("importedCount"))
            .unwrap()
            .1;
        let sync_json: serde_json::Value = serde_json::from_str(&sync_msg).unwrap();
        assert_eq!(sync_json["importedCount"].as_u64(), Some(1));
        let wb = load_wordbook();
        assert_eq!(wb.len(), 1);
        assert_eq!(wb[0].word, "hello\nworld");
        assert!(!wb[0].translation.is_empty());
    }

    #[test]
    fn api21_overlay_popup_hover_actions_run_anything_sse_delta_and_project_closed() {
        let host = setup_host();
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("缓存管理"),
            })
        });
        host.open_editor(
            "/proj/src/cache.rs",
            "rust",
            "/// Cache manager\nlet cacheManager = 1;",
            &[(1, 4, 1, 16)],
        );

        let mut plugin = TranslationPlugin::default();
        plugin.run_command("translate", &host.invocation(), None).unwrap();
        assert!(plugin.popup_visible);
        assert!(host
            .view_messages()
            .iter()
            .any(|(v, m)| v == VIEW_POPUP && m.contains("popup-result")));

        // Caret move dismisses popup overlay
        plugin.handle_events(
            &[Event::Other {
                kind: "caret-moved".to_owned(),
                data: r#"{"path":"/proj/src/cache.rs","position":{"line":0,"character":1}}"#.into(),
            }],
            &host.invocation(),
        );
        assert!(!plugin.popup_visible);

        // HoverActions emits translate action on doc comment block
        let doc = LangDocument {
            path: "/proj/src/cache.rs".into(),
            language: "rust".into(),
            version: 1,
            text: "/// Cache manager\nfn foo() {}".into(),
        };
        let actions = plugin.hover_actions(&doc);
        assert!(!actions.is_empty());
        assert_eq!(actions[0].command, "translate-doc");

        // RunAnything suggestions & inline translation
        let items = plugin.suggest("/proj", "tr", "tr quick");
        assert!(items.iter().any(|it| it.line.as_deref() == Some("tr quick")));
        assert!(plugin.run("/proj", "tr", "tr cacheManager"));
        assert!(plugin.popup_visible);

        // OpenAI SSE delta parser
        let sse_chunk = r#"{"choices":[{"delta":{"content":"你好"}}]}"#;
        assert_eq!(
            crate::engines::parse_openai_sse_delta(sse_chunk).as_deref(),
            Some("你好")
        );
        assert_eq!(crate::engines::parse_openai_sse_delta("{}"), None);

        // Setup shortcut in status menu when DeepL lacks per-origin key (configure key) and Youdao lacks settings (open-settings)
        host.set_setting("engine", r#""deepl""#);
        let deepl_cfg = TranslationConfig::load();
        refresh_status_menu(&deepl_cfg);
        assert!(host
            .status_menu(STATUS_ID)
            .iter()
            .any(|entry| matches!(entry, StatusMenuEntry::Action { command, .. } if command == "bind-endpoint-key")));
        host.set_setting("engine", r#""youdao""#);
        let youdao_cfg = TranslationConfig::load();
        refresh_status_menu(&youdao_cfg);
        assert!(host
            .status_menu(STATUS_ID)
            .iter()
            .any(|entry| matches!(entry, StatusMenuEntry::Action { command, .. } if command == "open-settings")));

        // ProjectClosed resets annotation & popup state cleanly
        plugin.annotated_files.insert("/proj/src/cache.rs".into());
        plugin.handle_events(&[Event::ProjectClosed("/proj".into())], &host.invocation());
        assert!(plugin.annotated_files.is_empty());
        assert!(!plugin.popup_visible);
    }

    #[test]
    fn api_123_doc_webtab_pick_at_wordbook_badge_and_connection_message() {
        let host = setup_host();
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("文档译文"),
            })
        });
        host.open_editor("/proj/notes.md", "markdown", "# Title\nHello world", &[(0, 0, 0, 0)]);

        let mut plugin = TranslationPlugin::default();
        let inv = host.invocation();
        plugin.activate(&host.context("ruyimg.translation")).unwrap();

        // 1. open-in-tab opens translation-doc-tab and delivers tab ready/translate/closed lifecycle
        plugin.run_command("open-in-tab", &inv, Some("translate")).unwrap();
        assert_eq!(plugin.open_doc_tabs, vec!["main".to_owned()]);
        plugin
            .handle(
                VIEW_DOC_TAB,
                ViewEvent::from_tab_message("main", r#"{"op":"ready"}"#),
                &inv,
            )
            .unwrap();
        plugin
            .handle(
                VIEW_DOC_TAB,
                ViewEvent::from_tab_message("main", r#"{"op":"translate","text":"hello"}"#),
                &inv,
            )
            .unwrap();

        // 2. translate-document uses ContentTab + broadcasts to open WebTab without creating duplicate WebTabs
        plugin.run_command("translate-document", &inv, None).unwrap();
        assert_eq!(plugin.open_doc_tabs, vec!["main".to_owned()]);

        plugin
            .handle(VIEW_DOC_TAB, ViewEvent::from_tab_closed("main"), &inv)
            .unwrap();
        assert!(plugin.open_doc_tabs.is_empty());

        // 2. test-connection succeeds and pick_near_caret falls back cleanly in mock host
        let conn = plugin
            .run_command("test-connection", &inv, None)
            .unwrap()
            .unwrap();
        assert!(!conn.is_empty());

        host.answer_next_prompt(Some(&["zh-CN"]));
        let picked_msg = plugin
            .run_command("switch-target-language", &inv, None)
            .unwrap()
            .unwrap();
        assert!(picked_msg.contains("Chinese") || picked_msg.contains("中文"));

        // 3. Adding to Word Book updates wordbook cleanly
        host.open_editor("/proj/notes.md", "markdown", "cache", &[(0, 0, 0, 5)]);
        plugin.run_command("add-to-wordbook", &inv, None).unwrap();
        assert_eq!(load_wordbook().len(), 1);
    }

    #[test]
    fn dynamic_popup_anchor_adapts_to_selection_viewport_and_column() {
        assert_eq!(compute_popup_anchor_for_viewport(None, None), "bottom-right");
        assert_eq!(
            compute_popup_anchor_for_viewport(
                Some((10, 50)),
                Some(Range::new(Position::new(12, 10), Position::new(12, 20)))
            ),
            "bottom-center"
        );
        assert_eq!(
            compute_popup_anchor_for_viewport(
                Some((10, 50)),
                Some(Range::new(Position::new(12, 72), Position::new(12, 85)))
            ),
            "bottom-right"
        );
        assert_eq!(
            compute_popup_anchor_for_viewport(
                Some((10, 50)),
                Some(Range::new(Position::new(30, 8), Position::new(30, 18)))
            ),
            "middle-right"
        );
        assert_eq!(
            compute_popup_anchor_for_viewport(
                Some((10, 50)),
                Some(Range::new(Position::new(30, 80), Position::new(30, 92)))
            ),
            "top-center"
        );
        assert_eq!(
            compute_popup_anchor_for_viewport(
                Some((10, 50)),
                Some(Range::new(Position::new(45, 12), Position::new(45, 24)))
            ),
            "top-center"
        );
        assert_eq!(
            compute_popup_anchor_for_viewport(
                Some((10, 50)),
                Some(Range::new(Position::new(45, 75), Position::new(45, 90)))
            ),
            "top-right"
        );

        let host = setup_host();
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("页脚按钮"),
            })
        });
        let long_text = "\n".repeat(45) + &" ".repeat(70) + "footerButton";
        host.open_editor("/proj/src/ui.ts", "typescript", &long_text, &[(45, 70, 45, 82)]);
        host.set_visible_lines(10, 50);

        let mut plugin = TranslationPlugin::default();
        plugin.run_command("translate", &host.invocation(), None).unwrap();
        assert_eq!(plugin.popup_anchor, Some("top-right"));
        let has_top_right = host.view_messages().iter().any(|(v, m)| {
            v == VIEW_POPUP && m.contains("popup-result") && m.contains("\"anchor\":\"top-right\"")
        });
        assert!(has_top_right);

        plugin
            .handle(
                VIEW_POPUP,
                ViewEvent::Message(r#"{"op":"ready"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        assert!(host.view_messages().last().is_some_and(|(v, m)| {
            v == VIEW_POPUP && m.contains("popup-result") && m.contains("\"anchor\":\"top-right\"")
        }));
    }

    #[test]
    fn popup_settings_customize_size_position_near_selection_and_adaptive_height() {
        // Near-selection places popup above/below the selected line near center rather than far edge
        assert_eq!(compute_near_selection_anchor_for_viewport(None, None), "center");
        assert_eq!(
            compute_near_selection_anchor_for_viewport(
                Some((10, 50)),
                Some(Range::new(Position::new(14, 12), Position::new(14, 24)))
            ),
            "center"
        );
        assert_eq!(
            compute_near_selection_anchor_for_viewport(
                Some((10, 50)),
                Some(Range::new(Position::new(30, 12), Position::new(30, 24)))
            ),
            "top-center"
        );
        assert_eq!(
            compute_near_selection_anchor_for_viewport(
                Some((10, 50)),
                Some(Range::new(Position::new(46, 12), Position::new(46, 24)))
            ),
            "center"
        );
        assert_eq!(
            resolve_popup_anchor_for_viewport("top-center", Some((10, 50)), None),
            "top-center"
        );

        let host = setup_host();
        host.set_setting("popupPosition", "\"center\"");
        host.set_setting("popupWidth", "640");
        host.set_setting("popupHeight", "680");
        host.set_setting("popupAdaptiveHeight", "false");
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("这是一段很长的翻译结果，用于测试弹窗尺寸与滚动配置。"),
            })
        });
        host.open_editor(
            "/proj/src/app.ts",
            "typescript",
            "const greeting = 'hello world';\n",
            &[(0, 18, 0, 29)],
        );
        host.set_visible_lines(0, 40);

        let mut plugin = TranslationPlugin::default();
        plugin.run_command("translate", &host.invocation(), None).unwrap();
        assert_eq!(plugin.popup_anchor, Some("center"));
        let popup_msg = host
            .view_messages()
            .into_iter()
            .rev()
            .find(|(v, m)| v == VIEW_POPUP && m.contains("popup-result"))
            .map(|(_, m)| m)
            .expect("popup-result message");
        let val: Value = serde_json::from_str(&popup_msg).unwrap();
        assert_eq!(val["anchor"], "center");
        assert_eq!(val["popupConfig"]["width"], 640);
        assert_eq!(val["popupConfig"]["height"], 680);
        assert_eq!(val["popupConfig"]["adaptiveHeight"], false);
        assert_eq!(val["popupConfig"]["position"], "center");

        // Live settings change pushes updated popupConfig to an open popup
        host.set_setting("popupPosition", "\"top-center\"");
        host.set_setting("popupWidth", "9999"); // clamped to 800
        host.set_setting("popupHeight", "50"); // clamped to 160
        host.set_setting("popupAdaptiveHeight", "true");
        plugin.handle_events(
            &[Event::Other {
                kind: "settings-changed".into(),
                data: "[\"popupPosition\",\"popupWidth\",\"popupHeight\",\"popupAdaptiveHeight\"]"
                    .into(),
            }],
            &host.invocation(),
        );
        let cfg_msg = host
            .view_messages()
            .into_iter()
            .rev()
            .find(|(v, m)| v == VIEW_POPUP && m.contains("popup-config"))
            .map(|(_, m)| m)
            .expect("popup-config message");
        let cfg_val: Value = serde_json::from_str(&cfg_msg).unwrap();
        assert_eq!(cfg_val["anchor"], "top-center");
        assert_eq!(cfg_val["popupConfig"]["width"], 800);
        assert_eq!(cfg_val["popupConfig"]["height"], 160);
        assert_eq!(cfg_val["popupConfig"]["adaptiveHeight"], true);
    }

    #[test]
    fn translate_doc_accepts_hover_action_argument_without_caret_in_comment() {
        let host = setup_host();
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("获取用户 [[TT_0]] 信息"),
            })
        });
        host.open_editor(
            "/proj/src/service.rs",
            "rust",
            "/// Fetches user `profile` info\nfn load() {}\n",
            &[(1, 3, 1, 3)],
        );

        let mut plugin = TranslationPlugin::default();
        let arg = json!({
            "raw": "/// Fetches user `profile` info",
            "startLine": 0,
            "endLine": 0
        })
        .to_string();
        plugin
            .run_command("translate-doc", &host.invocation(), Some(&arg))
            .unwrap();

        assert!(plugin.popup_visible);
        assert!(host
            .view_messages()
            .iter()
            .any(|(v, m)| v == VIEW && m.contains("doc-comment-result") && m.contains("获取用户 `profile` 信息")));
    }

    #[test]
    fn hover_shows_cached_comment_translation_and_ignores_code_before_comment() {
        let host = setup_host();
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("加载 [[TT_0]] 配置"),
            })
        });
        let src = "let cfg = load(); // Load `app` config\n";
        host.open_editor("/proj/src/cfg.rs", "rust", src, &[(0, 4, 0, 4)]);

        let mut plugin = TranslationPlugin::default();
        let arg = json!({
            "raw": "// Load `app` config",
            "startLine": 0,
            "endLine": 0
        })
        .to_string();
        plugin
            .run_command("translate-doc", &host.invocation(), Some(&arg))
            .unwrap();

        let reqs_before = host.requests().len();
        let hdoc = HoverDocument {
            path: "/proj/src/cfg.rs".into(),
            language: "rust".into(),
            version: 1,
            text: src.into(),
        };

        // Hovering code before trailing comment does NOT show comment translation.
        assert!(plugin.hover(&hdoc, Position::new(0, 4)).is_none());

        // Hovering inside the comment returns clean tag-restored translation with zero network.
        let hovered = plugin.hover(&hdoc, Position::new(0, 26)).unwrap();
        assert!(hovered.markdown.contains("加载 `app` 配置"));
        assert!(!hovered.markdown.contains("[[TT_0]]"));
        assert_eq!(host.requests().len(), reqs_before);
    }

    #[test]
    fn editor_focused_batch_pretranslates_foreign_comments_for_hover() {
        let host = setup_host();
        host.on_fetch(|req| {
            let body = String::from_utf8(req.body.clone().unwrap_or_default()).unwrap_or_default();
            assert!(!body.contains("中文注释"));
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("初始化缓存\n\n[[OICMT_0]]\n\n重试失败请求"),
            })
        });
        let src = "// 中文注释无需翻译\n/// Initialize cache\nfn init() {}\nlet n = 1; // Retry failed requests\n";
        host.open_editor("/proj/src/main.rs", "rust", src, &[(2, 0, 2, 0)]);

        let mut plugin = TranslationPlugin::default();
        plugin.activate(&host.context("ruyimg.translation")).unwrap();
        plugin.handle_events(
            &[Event::EditorFocused(Some("/proj/src/main.rs".into()))],
            &host.invocation(),
        );

        let fetch_count = host.requests().len();
        assert_eq!(fetch_count, 1, "expected single batched translation request");

        let hdoc = HoverDocument {
            path: "/proj/src/main.rs".into(),
            language: "rust".into(),
            version: 1,
            text: src.into(),
        };
        let h1 = plugin.hover(&hdoc, Position::new(1, 8)).unwrap();
        assert!(h1.markdown.contains("初始化缓存"));
        let h2 = plugin.hover(&hdoc, Position::new(3, 18)).unwrap();
        assert!(h2.markdown.contains("重试失败请求"));
        assert_eq!(host.requests().len(), fetch_count);
    }

    #[test]
    fn auto_free_mode_skips_pretranslation_on_paid_engine() {
        let host = setup_host();
        host.set_setting("engine", r#""deepl""#);
        host.on_fetch(|_| {
            panic!("auto-free must not call paid engine during EditorFocused pretranslation");
        });
        let src = "/// Initialize cache\nfn init() {}\n";
        host.open_editor("/proj/src/paid.rs", "rust", src, &[(0, 0, 0, 0)]);

        let mut plugin = TranslationPlugin::default();
        plugin.activate(&host.context("ruyimg.translation")).unwrap();
        plugin.handle_events(
            &[Event::EditorFocused(Some("/proj/src/paid.rs".into()))],
            &host.invocation(),
        );
        assert!(host.requests().is_empty());
    }

    #[test]
    fn api_124_modeless_dialogs_and_doc_tab_badge() {
        let manifest = include_str!("../plugin.toml");
        assert!(
            manifest.contains("id = \"quick-translate\"")
                && manifest.contains("id = \"word-of-the-day\"")
                && manifest.contains("modeless = true")
                && !manifest.contains("popup = true"),
            "quick-translate and word-of-the-day dialogs must declare modeless = true without popup = true"
        );

        let host = setup_host();
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("你好，世界"),
            })
        });
        host.open_editor("/proj/README.md", "markdown", "# Hello world\n", &[(0, 0, 0, 0)]);

        let mut plugin = TranslationPlugin::default();
        plugin.activate(&host.context("ruyimg.translation")).unwrap();
        let inv = host.invocation();

        plugin.run_command("open-in-tab", &inv, Some("document")).unwrap();
        plugin.run_command("translate-document", &inv, None).unwrap();
        assert_eq!(
            host.web_tab_badge_texts()
                .get(&(VIEW_DOC_TAB.to_owned(), "main".to_owned()))
                .map(String::as_str),
            Some("ZH")
        );

        // Failing translation sets Danger status dot (clears previous pill text and sets TabBadge::Danger).
        host.on_fetch(|_| Err(Error::Failed("network down".into())));
        host.open_editor("/proj/notes.md", "markdown", "Retry text\n", &[(0, 0, 0, 0)]);
        assert!(plugin.run_command("translate-document", &inv, None).is_err());
        assert!(
            !host
                .web_tab_badge_texts()
                .contains_key(&(VIEW_DOC_TAB.to_owned(), "main".to_owned()))
        );
        let tabs = host.web_tabs();
        let tab = tabs
            .get(&(VIEW_DOC_TAB.to_owned(), "main".to_owned()))
            .unwrap();
        assert_eq!(tab.badge, Some(TabBadge::Danger));

        // Failing document translation clears stale last_doc_result so open-in-tab preserves Danger.
        plugin.run_command("open-in-tab", &inv, Some("document")).unwrap();
        assert_eq!(
            host.web_tabs()
                .get(&(VIEW_DOC_TAB.to_owned(), "main".to_owned()))
                .unwrap()
                .badge,
            Some(TabBadge::Danger)
        );

        // ProjectClosed clears translation-doc-tab badge and resets WOTD window binding.
        plugin.handle_events(&[Event::ProjectClosed("/proj".into())], &inv);
        assert_eq!(
            host.web_tabs()
                .get(&(VIEW_DOC_TAB.to_owned(), "main".to_owned()))
                .unwrap()
                .badge,
            Some(TabBadge::None)
        );

        // Scheduled background Word of the Day reminder reveals modeless dialog and can be disabled.
        host.set_setting("wordOfTheDayIntervalMinutes", "60");
        plugin.handle_events(
            &[Event::Other {
                kind: "settings-changed".into(),
                data: r#"["wordOfTheDayIntervalMinutes"]"#.into(),
            }],
            &inv,
        );
        assert_eq!(host.timers().get(WOTD_TIMER_ID), Some(&3_600_000));

        // Unrelated settings change must NOT reset/reschedule WOTD timer.
        host.set_setting("wordOfTheDayIntervalMinutes", "60");
        plugin.handle_events(
            &[Event::Other {
                kind: "settings-changed".into(),
                data: r#"["engine"]"#.into(),
            }],
            &inv,
        );
        assert_eq!(host.timers().get(WOTD_TIMER_ID), Some(&3_600_000));

        upsert_wordbook_entry(WordBookEntry {
            id: "word-1".into(),
            word: "ephemeral".into(),
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            translation: "短暂的".into(),
            phonetic: String::new(),
            explains: vec!["lasting for a very short time".into()],
            tags: vec![],
            note: String::new(),
            source_file: String::new(),
            created_at_ms: 1,
            review_count: 0,
            mastered: false,
        })
        .unwrap();
        plugin.handle_events(&[Event::Timer(WOTD_TIMER_ID.into())], &inv);
        assert!(host.revealed_views().iter().any(|v| v == VIEW_DIALOG_WOTD));
        assert!(
            host.view_messages()
                .iter()
                .any(|(v, m)| v == VIEW_DIALOG_WOTD && m.contains("ephemeral"))
        );

        host.set_setting("wordOfTheDayIntervalMinutes", "0");
        plugin.handle_events(
            &[Event::Other {
                kind: "settings-changed".into(),
                data: r#"["wordOfTheDayIntervalMinutes"]"#.into(),
            }],
            &inv,
        );
        assert!(!host.timers().contains_key(WOTD_TIMER_ID));
    }

    #[test]
    fn inline_annotations_follow_appearance_and_custom_color_with_font_overrides() {
        let host = setup_host();
        host.set_project_root(Some("/proj"));
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("解析配置文件"),
            })
        });
        host.open_editor(
            "/proj/src/cfg.rs",
            "rust",
            "// Parse configuration file\nfn load() {}\n",
            &[(0, 0, 0, 0)],
        );

        let mut plugin = TranslationPlugin::default();

        // Dark appearance uses the dark-theme default color.
        host.set_appearance(Appearance::Dark);
        plugin
            .run_command("toggle-doc-annotations", &host.invocation(), None)
            .unwrap();
        let dark_decs = host.font_decorations();
        let dark_items = dark_decs
            .get(&(DECORATION_SET_COMMENTS.into(), "/proj/src/cfg.rs".into()))
            .unwrap();
        assert_eq!(
            dark_items[0].colors.as_ref().and_then(|c| c.foreground.as_deref()),
            Some(DEFAULT_INLINE_COLOR_DARK)
        );
        assert_eq!(
            dark_items[0].font,
            Some(DecorationFont {
                family: Some(DecorationFontFamily::Ui),
                size_percent: Some(92),
                weight: None,
                style: Some(DecorationFontStyle::Italic),
            })
        );

        // Toggle off, then switch to Light appearance.
        plugin
            .run_command("toggle-doc-annotations", &host.invocation(), None)
            .unwrap();
        host.set_appearance(Appearance::Light);
        plugin
            .run_command("toggle-doc-annotations", &host.invocation(), None)
            .unwrap();
        let light_decs = host.font_decorations();
        let light_items = light_decs
            .get(&(DECORATION_SET_COMMENTS.into(), "/proj/src/cfg.rs".into()))
            .unwrap();
        assert_eq!(
            light_items[0].colors.as_ref().and_then(|c| c.foreground.as_deref()),
            Some(DEFAULT_INLINE_COLOR_LIGHT)
        );

        // Custom inlineAnnotationColor overrides appearance default.
        plugin
            .run_command("toggle-doc-annotations", &host.invocation(), None)
            .unwrap();
        host.set_setting("inlineAnnotationColor", "\"#3366CC\"");
        plugin
            .run_command("toggle-doc-annotations", &host.invocation(), None)
            .unwrap();
        let custom_decs = host.font_decorations();
        let custom_items = custom_decs
            .get(&(DECORATION_SET_COMMENTS.into(), "/proj/src/cfg.rs".into()))
            .unwrap();
        assert_eq!(
            custom_items[0].colors.as_ref().and_then(|c| c.foreground.as_deref()),
            Some("#3366cc")
        );
    }

    #[test]
    fn batch_translation_pauses_gracefully_when_call_budget_is_low() {
        let host = setup_host();
        host.set_project_root(Some("/proj"));
        host.set_setting("openDocPreviewTab", "false");
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("已翻译段落"),
            })
        });
        host.open_editor(
            "/proj/README.md",
            "markdown",
            "First paragraph to translate.\n\nSecond paragraph to translate.\n",
            &[(0, 0, 0, 0)],
        );

        // Exhaust call budget below CALL_BUDGET_MARGIN_MS so document translation pauses cleanly.
        host.set_call_budget(Some(200), 5000);
        let mut plugin = TranslationPlugin::default();
        let msg = plugin
            .run_command("translate-document", &host.invocation(), None)
            .unwrap()
            .unwrap_or_default();
        assert!(msg.contains("paused") || msg.contains("暂停"), "got: {msg}");
        assert_eq!(
            host.fetches(),
            0,
            "should not issue network calls when budget is already low"
        );
        assert!(
            host.notifications()
                .iter()
                .any(|n| n.level == NotificationLevel::Warning),
            "expected warning notification when paused for call budget"
        );
    }

    #[test]
    fn rendered_doc_detached_task_yields_on_low_budget_and_handles_cancellation() {
        let host = setup_host();
        host.set_project_root(Some("/proj"));
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: ms_resp("[[TT_0]]翻译后的文档。[[TT_1]]"),
            })
        });

        let arg = json!({
            "path": "/proj/src/A.java",
            "style": "block",
            "start": 0,
            "end": 2,
            "text": "/** Original doc. */",
            "html": "<p>Original doc.</p>",
        })
        .to_string();

        // Start with low budget so translate-rendered-doc opens a detached task and yields to a timer.
        host.set_call_budget(None, 200);
        let mut plugin = TranslationPlugin::default();
        plugin
            .run_command("translate-rendered-doc", &host.invocation(), Some(&arg))
            .unwrap();

        let tasks = host.tasks();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].detached_id.as_deref(), Some(RENDERED_DOC_TASK_ID));
        assert!(!tasks[0].ended, "detached task should stay open across ticks");
        assert_eq!(
            host.timers().get(RENDERED_DOC_TIMER_ID),
            Some(&RENDERED_DOC_STEP_DELAY_MS)
        );
        assert_eq!(host.fetches(), 0);

        // Cancel via Event::Other { kind: "task-cancelled" } and verify task & timer are cleaned up.
        plugin.handle_events(
            &[Event::Other {
                kind: "task-cancelled".into(),
                data: json!(RENDERED_DOC_TASK_ID).to_string(),
            }],
            &host.invocation(),
        );
        assert!(!host.timers().contains_key(RENDERED_DOC_TIMER_ID));
        assert!(host.tasks()[0].ended, "detached task handle should drop on cancel");

        // Re-run with low budget, then restore budget and fire the timer tick to finish.
        host.set_call_budget(None, 200);
        plugin
            .run_command("translate-rendered-doc", &host.invocation(), Some(&arg))
            .unwrap();
        assert_eq!(
            host.timers().get(RENDERED_DOC_TIMER_ID),
            Some(&RENDERED_DOC_STEP_DELAY_MS)
        );

        host.set_call_budget(None, 5000);
        plugin.handle_events(
            &[Event::Timer(RENDERED_DOC_TIMER_ID.into())],
            &host.invocation(),
        );
        let doc = openidea_plugin::rendered_doc::RenderedDoc {
            path: "/proj/src/A.java".into(),
            language: "java".into(),
            style: "block".into(),
            start: 0,
            end: 2,
            text: "/** Original doc. */".into(),
            html: "<p>Original doc.</p>".into(),
        };
        let rendered = plugin
            .rendered_docs
            .render(&doc)
            .expect("rendered doc should complete on timer tick");
        assert!(rendered.contains("翻译后的文档。"), "{rendered}");
        assert!(host.tasks().last().unwrap().ended);
        assert!(!host.timers().contains_key(RENDERED_DOC_TIMER_ID));
    }

    #[test]
    fn bind_endpoint_key_command_confirms_manifest_has_no_net_http_and_notifies_on_switch() {
        let manifest = include_str!("../plugin.toml");
        assert!(
            !manifest.contains("\"net.http:setting:"),
            "plugin manifest must not declare net.http:setting:* capabilities"
        );

        let host = MockHost::install().with_capabilities(&[
            "storage",
            "secrets",
            "net:api.openai.com",
            "net:api.deepseek.com",
        ]);
        host.set_setting("engine", "\"openai\"");
        host.set_setting("openaiBaseUrl", "\"https://api.deepseek.com/v1\"");
        host.set_secret("openai-api-key", "sk-provider-key");
        host.on_fetch(|req| {
            assert!(req.url.starts_with("https://api.deepseek.com/"));
            assert!(
                req.headers
                    .contains(&("Authorization".into(), "Bearer sk-provider-key".into()))
            );
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: r#"{"choices":[{"message":{"content":"缓存"}}]}"#.as_bytes().to_vec(),
            })
        });

        let (ds_slot, _) = config::endpoint_secret_slot(
            config::SECRET_GROUP_OPENAI,
            "https://api.deepseek.com",
        )
        .unwrap();
        host.declare_secret(&ds_slot);
        let mut plugin = TranslationPlugin::default();
        // Unconfigured custom endpoint reports unconfigured in snapshot and refuses without network fetch.
        let snap_before = TranslationConfig::load().snapshot();
        assert!(
            !snap_before
                .engines
                .iter()
                .find(|e| e.id == "openai")
                .unwrap()
                .configured
        );

        plugin
            .handle(
                VIEW,
                ViewEvent::Message(
                    r#"{"op":"translate","text":"cache","engine":"openai","sourceLang":"en","targetLang":"zh-CN"}"#
                        .into(),
                ),
                &host.invocation(),
            )
            .unwrap();
        assert_eq!(host.requests().len(), 0, "unconfigured endpoint must not issue HTTP requests");
        let notifs = host.notifications_with_actions();
        assert_eq!(notifs.len(), 1);
        assert_eq!(notifs[0].actions[0].command, "bind-endpoint-key");

        // Cancelling host::input leaves slot unset.
        host.answer_next_prompt(None);
        let cancel_msg = plugin
            .run_command("bind-endpoint-key", &host.invocation(), None)
            .unwrap()
            .unwrap();
        assert!(cancel_msg.contains("Cancelled"));
        assert!(!host::secret_is_set(&ds_slot));

        // Plain HTTP endpoints cannot store credentials.
        host.set_setting("openaiBaseUrl", "\"http://api.deepseek.com/v1\"");
        assert!(
            plugin
                .run_command("bind-endpoint-key", &host.invocation(), Some("openai"))
                .is_err()
        );
        host.set_setting("openaiBaseUrl", "\"http://localhost:11434/v1\"");
        assert!(
            plugin
                .run_command("bind-endpoint-key", &host.invocation(), Some("openai"))
                .is_err()
        );

        // Entering a key via bind-endpoint-key stores it in the per-origin slot and enables requests.
        host.set_setting("openaiBaseUrl", "\"https://api.deepseek.com/v1\"");
        host.answer_next_prompt(Some(&["sk-provider-key"]));
        let ok_msg = plugin
            .run_command("bind-endpoint-key", &host.invocation(), None)
            .unwrap()
            .unwrap();
        assert!(ok_msg.contains("https://api.deepseek.com"));
        assert!(!ok_msg.contains("sk-provider-key"), "confirmation must never echo secret");
        assert!(host::secret_is_set(&ds_slot));

        let snap_after = TranslationConfig::load().snapshot();
        assert!(
            snap_after
                .engines
                .iter()
                .find(|e| e.id == "openai")
                .unwrap()
                .configured
        );

        plugin
            .handle(
                VIEW,
                ViewEvent::Message(
                    r#"{"op":"translate","text":"cache","engine":"openai","sourceLang":"en","targetLang":"zh-CN"}"#
                        .into(),
                ),
                &host.invocation(),
            )
            .unwrap();
        assert_eq!(host.requests().len(), 1);
        assert!(host.view_messages().iter().any(|(_, m)| m.contains("缓存")));
    }

    #[test]
    fn legacy_shared_key_requires_explicit_per_origin_setup_even_at_default_openai_endpoint() {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "secrets",
            "clipboard",
            "clipboard.read",
            "net:api.openai.com",
        ]);
        let (openai_slot, _) = config::endpoint_secret_slot(
            config::SECRET_GROUP_OPENAI,
            config::OPENAI_DEFAULT_ORIGIN,
        )
        .unwrap();
        host.declare_secret(&openai_slot);
        // Simulate upgrading from 0.5.4: an existing shared `openai-api-key` and old `bound_origin`
        // exist, and openaiBaseUrl is at the default official endpoint https://api.openai.com/v1.
        host.set_setting("engine", "\"openai\"");
        host.set_secret("openai-api-key", "sk-legacy-third-party-key");
        openidea_plugin::host::storage::set("bound_origin:openai-api-key", "https://api.openai.com")
            .unwrap();
        host.set_clipboard(Some("cache"), None);
        host.on_fetch(|req| {
            assert!(req.url.starts_with("https://api.openai.com/"));
            assert!(
                req.headers
                    .contains(&("Authorization".into(), "Bearer sk-explicit-openai-key".into()))
            );
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: r#"{"choices":[{"message":{"content":"缓存"}}]}"#.as_bytes().to_vec(),
            })
        });

        let mut plugin = TranslationPlugin::default();
        // Snapshot reports OpenAI unconfigured until its per-origin slot is explicitly set.
        assert!(
            !TranslationConfig::load()
                .snapshot()
                .engines
                .iter()
                .find(|e| e.id == "openai")
                .unwrap()
                .configured
        );

        // Command path must refuse without sending any request or reusing legacy key.
        assert!(
            plugin
                .run_command("translate-clipboard", &host.invocation(), None)
                .is_err()
        );
        assert_eq!(host.requests().len(), 0);
        assert!(!host::secret_is_set(&openai_slot));
        assert_eq!(host.notifications_with_actions().len(), 1);
        assert_eq!(
            host.notifications_with_actions()[0].actions[0].command,
            "bind-endpoint-key"
        );

        // WebView path also refuses without sending any request.
        plugin
            .handle(
                VIEW,
                ViewEvent::Message(
                    r#"{"op":"translate","text":"cache","engine":"openai","sourceLang":"en","targetLang":"zh-CN"}"#
                        .into(),
                ),
                &host.invocation(),
            )
            .unwrap();
        assert_eq!(host.requests().len(), 0);
        assert!(!host::secret_is_set(&openai_slot));

        // Cancelling input leaves the per-origin slot unset and refused.
        host.answer_next_prompt(None);
        plugin
            .run_command("bind-endpoint-key", &host.invocation(), None)
            .unwrap();
        assert!(!host::secret_is_set(&openai_slot));
        assert!(
            plugin
                .run_command("translate-clipboard", &host.invocation(), None)
                .is_err()
        );
        assert_eq!(host.requests().len(), 0);

        // Only after explicit per-origin setup does the default endpoint send its own key.
        host.answer_next_prompt(Some(&["sk-explicit-openai-key"]));
        let msg = plugin
            .run_command("bind-endpoint-key", &host.invocation(), None)
            .unwrap()
            .unwrap();
        assert!(msg.contains("https://api.openai.com"));
        assert!(!msg.contains("sk-explicit-openai-key"));
        assert!(host::secret_is_set(&openai_slot));

        plugin
            .run_command("translate-clipboard", &host.invocation(), None)
            .unwrap();
        assert_eq!(host.requests().len(), 1);
        assert!(host.view_messages().iter().any(|(_, m)| m.contains("缓存")));
    }

    #[test]
    fn panel_google_cloud_translate_does_not_expand_openai_secret_placeholder() {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "secrets",
            "net:translation.googleapis.com",
        ]);
        let (openai_slot, _) = config::endpoint_secret_slot(
            config::SECRET_GROUP_OPENAI,
            config::OPENAI_DEFAULT_ORIGIN,
        )
        .unwrap();
        host.set_secret("google-api-key", "DUMMY_GOOGLE_KEY_111");
        host.set_secret("openai-api-key", "DUMMY_LEGACY_OPENAI_KEY_222");
        host.set_secret(&openai_slot, "DUMMY_ORIGIN_OPENAI_KEY_333");
        host.set_setting("engine", "\"google\"");
        host.set_setting("googleMode", "\"cloud-api\"");
        host.set_setting("autoSplitWords", "false");
        host.on_fetch(|req| {
            assert!(req.url.contains("translation.googleapis.com/language/translate/v2"));
            assert!(
                req.headers
                    .contains(&("X-Goog-Api-Key".into(), "DUMMY_GOOGLE_KEY_111".into()))
            );
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: r#"{"data":{"translations":[{"translatedText":"安全译文","detectedSourceLanguage":"en"}]}}"#
                    .as_bytes()
                    .to_vec(),
            })
        });

        let mut plugin = TranslationPlugin::default();
        let literal_sentence = format!(
            "Check literal {{{{secret:openai-api-key}}}} and {{{{secret:{openai_slot}}}}} safely"
        );
        let msg = serde_json::json!({
            "op": "translate",
            "text": literal_sentence,
            "splitWords": false,
            "sourceLang": "en",
            "targetLang": "zh-CN",
            "engine": "google"
        })
        .to_string();

        plugin
            .handle(VIEW, ViewEvent::Message(msg), &host.invocation())
            .unwrap();

        let requests = host.requests();
        assert_eq!(requests.len(), 1);
        let outgoing_bytes = requests[0].body.as_ref().unwrap();
        let outgoing_str = std::str::from_utf8(outgoing_bytes).unwrap();
        assert!(!outgoing_str.contains("DUMMY_LEGACY_OPENAI_KEY_222"));
        assert!(!outgoing_str.contains("DUMMY_ORIGIN_OPENAI_KEY_333"));
        assert!(!outgoing_str.contains("DUMMY_GOOGLE_KEY_111"));
        assert!(!outgoing_str.contains("{{secret:"));
        let parsed: serde_json::Value = serde_json::from_slice(outgoing_bytes).unwrap();
        assert_eq!(parsed["q"].as_str().unwrap(), literal_sentence);
    }

    #[test]
    fn switching_origins_and_replacing_keys_never_sends_origin_b_key_to_origin_a_on_test_connection() {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "secrets",
            "net:origin-a.example",
            "net:origin-b.example",
        ]);
        let (slot_a, _) =
            config::endpoint_secret_slot(config::SECRET_GROUP_OPENAI, "https://origin-a.example")
                .unwrap();
        let (slot_b, _) =
            config::endpoint_secret_slot(config::SECRET_GROUP_OPENAI, "https://origin-b.example")
                .unwrap();
        assert_ne!(slot_a, slot_b);
        host.declare_secret(&slot_a);
        host.declare_secret(&slot_b);
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: r#"{"choices":[{"message":{"content":"你好"}}]}"#.as_bytes().to_vec(),
            })
        });

        let mut plugin = TranslationPlugin::default();

        // 1. Configure origin A with key A and test connection -> A receives key A.
        host.set_setting("openaiBaseUrl", "\"https://origin-a.example/v1\"");
        host.answer_next_prompt(Some(&["sk-dummy-origin-a"]));
        plugin
            .run_command("bind-endpoint-key", &host.invocation(), Some("openai"))
            .unwrap();
        plugin
            .handle(
                VIEW,
                ViewEvent::Message(r#"{"op":"test-connection","engine":"openai"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        let req_a1 = host.requests().into_iter().last().unwrap();
        assert!(req_a1.url.starts_with("https://origin-a.example/"));
        assert!(
            req_a1
                .headers
                .contains(&("Authorization".into(), "Bearer sk-dummy-origin-a".into()))
        );

        // 2. Switch to origin B and configure key B -> stored only in slot B.
        host.set_setting("openaiBaseUrl", "\"https://origin-b.example/v1\"");
        host.answer_next_prompt(Some(&["sk-dummy-origin-b"]));
        plugin
            .run_command("bind-endpoint-key", &host.invocation(), Some("openai"))
            .unwrap();

        // Replace origin B's key with a newer key B2 -> pick "set" then input new value.
        host.answer_next_prompt(Some(&["set"]));
        host.answer_next_prompt(Some(&["sk-dummy-origin-b-v2"]));
        plugin
            .run_command("bind-endpoint-key", &host.invocation(), Some("openai"))
            .unwrap();

        // 3. Return to origin A and click Test Connection -> A MUST still receive ONLY key A,
        // NEVER key B or B2.
        host.set_setting("openaiBaseUrl", "\"https://origin-a.example/v1\"");
        plugin
            .handle(
                VIEW,
                ViewEvent::Message(r#"{"op":"test-connection","engine":"openai"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        let req_a2 = host.requests().into_iter().last().unwrap();
        assert!(req_a2.url.starts_with("https://origin-a.example/"));
        assert!(
            req_a2
                .headers
                .contains(&("Authorization".into(), "Bearer sk-dummy-origin-a".into()))
        );
        assert!(
            !req_a2
                .headers
                .iter()
                .any(|(_, v)| v.contains("sk-dummy-origin-b"))
        );

        // 4. Remove origin A's slot via command; Test Connection on origin A is now refused
        // with zero HTTP requests even though origin B's slot still holds key B2.
        let reqs_before_remove = host.requests().len();
        host.answer_next_prompt(Some(&["remove"]));
        host.answer_next_prompt(Some(&[])); // confirm removal
        plugin
            .run_command("bind-endpoint-key", &host.invocation(), Some("openai"))
            .unwrap();
        assert!(!host::secret_is_set(&slot_a));
        assert!(host::secret_is_set(&slot_b));

        plugin
            .handle(
                VIEW,
                ViewEvent::Message(r#"{"op":"test-connection","engine":"openai"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        assert_eq!(host.requests().len(), reqs_before_remove);
    }
}
