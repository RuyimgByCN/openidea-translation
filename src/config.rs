use crate::languages::normalize_lang_pref;
use openidea_plugin::Error;
use openidea_plugin::host::{self, storage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const OVERRIDE_ENGINE: &str = "override:engine";
pub const OVERRIDE_SOURCE_LANG: &str = "override:sourceLang";
pub const OVERRIDE_TARGET_LANG: &str = "override:targetLang";
pub const OVERRIDE_AUTO_SPLIT: &str = "override:autoSplitWords";
pub const OVERRIDE_INLINE_DOC: &str = "override:showDocAnnotations";
pub const OVERRIDE_INSTANT: &str = "override:instantTranslation";
pub const OVERRIDE_DOC_BILINGUAL: &str = "override:docBilingualMode";
pub const OVERRIDE_TTS_ENGINE: &str = "override:ttsEngine";
pub const OVERRIDE_EDGE_VOICE: &str = "override:edgeVoice";
pub const STATE_LAST_TARGET_LANG: &str = "state:lastTargetLang";
pub const SECRET_GROUP_OPENAI: &str = "openai-key";
pub const SECRET_GROUP_OPENAI_TTS: &str = "openai-tts-key";
pub const SECRET_GROUP_DEEPL: &str = "deepl-key";
pub const SECRET_GROUP_MICROSOFT: &str = "microsoft-key";
pub const LEGACY_SECRET_OPENAI: &str = "openai-api-key";
pub const LEGACY_SECRET_OPENAI_TTS: &str = "openai-tts-api-key";
pub const LEGACY_SECRET_DEEPL: &str = "deepl-api-key";
pub const LEGACY_SECRET_MICROSOFT: &str = "microsoft-api-key";
pub const OPENAI_DEFAULT_ORIGIN: &str = "https://api.openai.com";
pub const DEEPL_FREE_ORIGIN: &str = "https://api-free.deepl.com";
pub const DEEPL_PRO_ORIGIN: &str = "https://api.deepl.com";
pub const MICROSOFT_DEFAULT_ORIGIN: &str = "https://api.cognitive.microsofttranslator.com";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedOrigin {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub origin: String,
    pub is_https: bool,
    pub is_loopback: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndpointAuth {
    AttachSecret {
        secret_name: String,
        origin: String,
    },
    KeylessLoopback {
        origin: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndpointSecretCheck {
    ReadyWithSecret {
        secret_name: String,
        origin: String,
    },
    ReadyKeylessLoopback {
        origin: String,
    },
    MissingSecret {
        secret_name: String,
        origin: String,
        legacy_secret_present: bool,
        legacy_secret_name: &'static str,
    },
    RequiresHttps {
        secret_group: &'static str,
        origin: String,
    },
    InvalidUrl(String),
}

impl EndpointSecretCheck {
    pub fn is_ready(&self) -> bool {
        matches!(
            self,
            Self::ReadyWithSecret { .. } | Self::ReadyKeylessLoopback { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointBindingTarget {
    pub id: &'static str,
    pub secret_group: &'static str,
    pub legacy_secret_name: &'static str,
    pub label_en: &'static str,
    pub label_zh: &'static str,
    pub url: String,
    pub allow_keyless_loopback: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineId {
    Google,
    Microsoft,
    Openai,
    Deepl,
    Youdao,
    Baidu,
    Alibaba,
}

impl EngineId {
    pub const ALL: [Self; 7] = [
        Self::Google,
        Self::Microsoft,
        Self::Openai,
        Self::Deepl,
        Self::Youdao,
        Self::Baidu,
        Self::Alibaba,
    ];

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "google" => Some(Self::Google),
            "microsoft" => Some(Self::Microsoft),
            "openai" => Some(Self::Openai),
            "deepl" => Some(Self::Deepl),
            "youdao" => Some(Self::Youdao),
            "baidu" => Some(Self::Baidu),
            "alibaba" => Some(Self::Alibaba),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Microsoft => "microsoft",
            Self::Openai => "openai",
            Self::Deepl => "deepl",
            Self::Youdao => "youdao",
            Self::Baidu => "baidu",
            Self::Alibaba => "alibaba",
        }
    }

    pub fn display_name(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::Google, false) => "Google Translate",
            (Self::Google, true) => "Google 翻译",
            (Self::Microsoft, false) => "Microsoft Translator",
            (Self::Microsoft, true) => "微软翻译",
            (Self::Openai, false) => "OpenAI / Compatible LLM",
            (Self::Openai, true) => "OpenAI / 兼容大模型",
            (Self::Deepl, false) => "DeepL",
            (Self::Deepl, true) => "DeepL 翻译",
            (Self::Youdao, false) => "Youdao Translate",
            (Self::Youdao, true) => "有道智云翻译",
            (Self::Baidu, false) => "Baidu Translate",
            (Self::Baidu, true) => "百度翻译",
            (Self::Alibaba, false) => "Alibaba Cloud MT",
            (Self::Alibaba, true) => "阿里云机器翻译",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Google => "Google",
            Self::Microsoft => "Microsoft",
            Self::Openai => "OpenAI",
            Self::Deepl => "DeepL",
            Self::Youdao => "Youdao",
            Self::Baidu => "Baidu",
            Self::Alibaba => "Alibaba",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TtsEngineId {
    Auto,
    Edge,
    Azure,
    Youdao,
    Google,
    Openai,
    Browser,
}

impl TtsEngineId {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "edge" => Some(Self::Edge),
            "azure" => Some(Self::Azure),
            "youdao" => Some(Self::Youdao),
            "google" => Some(Self::Google),
            "openai" => Some(Self::Openai),
            "browser" => Some(Self::Browser),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Edge => "edge",
            Self::Azure => "azure",
            Self::Youdao => "youdao",
            Self::Google => "google",
            Self::Openai => "openai",
            Self::Browser => "browser",
        }
    }
}

/// Full runtime configuration loaded from plugin settings + quick overrides.
/// Secret fields are read directly inside `engines.rs` / `tts.rs` and are never
/// included in any `ConfigSnapshot` sent to the WebView.
#[derive(Clone, Debug)]
pub struct TranslationConfig {
    pub ui_language: String,
    pub effective_locale: String,
    pub engine: EngineId,
    pub instant_translation: bool,
    pub primary_language: String,
    pub secondary_language: String,
    pub source_language: String,
    pub target_language: String,
    pub target_language_selection: String,
    pub auto_selection_mode: String,
    pub auto_split_words: bool,
    pub separators: String,
    pub ignore_regexp: String,
    pub show_hover_translation: bool,
    pub show_doc_annotations: bool,
    pub inline_annotation_color: String,
    pub preferred_naming_style: String,
    pub popup_position: String,
    pub popup_width: u32,
    pub popup_height: u32,
    pub popup_adaptive_height: bool,
    pub cache_enabled: bool,
    pub cache_ttl_hours: u64,
    pub max_history_items: usize,
    pub show_words_on_startup: bool,
    pub word_of_the_day_interval_minutes: u32,

    pub keep_format: bool,
    pub strip_articles_in_identifier: bool,
    pub auto_replace: bool,
    pub select_target_language_before_replacement: bool,
    pub doc_bilingual_mode: bool,
    pub fold_original_in_doc: bool,
    pub open_doc_preview_tab: bool,
    pub preserve_inline_tags_in_doc: bool,
    pub hover_comment_translation: String,

    pub openai_base_url: String,
    pub openai_model: String,
    pub openai_send_temperature: bool,
    pub openai_temperature: f64,
    pub openai_reasoning_effort: Option<String>,
    pub openai_structured_dict: bool,
    pub openai_system_prompt: String,
    pub openai_translate_prompt: String,
    pub openai_document_prompt: String,

    pub deepl_tier: String,
    pub deepl_custom_url: String,
    pub deepl_formality: String,

    pub microsoft_mode: String,
    pub microsoft_region: String,
    pub microsoft_custom_endpoint: String,

    pub google_mode: String,
    pub google_custom_host: String,
    pub google_use_spell_check: bool,

    pub youdao_app_key: String,
    pub youdao_app_secret: String,

    pub baidu_app_id: String,
    pub baidu_secret_key: String,

    pub alibaba_access_key_id: String,
    pub alibaba_access_key_secret: String,
    pub alibaba_region_id: String,
    pub alibaba_scene: String,

    pub tts_engine: TtsEngineId,
    pub tts_accent: String,
    pub edge_voice: String,
    pub azure_speech_region: String,
    pub azure_speech_voice: String,
    pub openai_tts_base_url: String,
    pub openai_tts_model: String,
    pub openai_tts_voice: String,
    pub openai_tts_instructions: String,
    pub tts_speed: f64,
    pub tts_auto_play: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatusEntry {
    pub id: &'static str,
    pub name: String,
    pub configured: bool,
    pub mode: String,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsSecretStatus {
    pub openai_tts_ready: bool,
    pub azure_speech_ready: bool,
    pub has_separate_openai_tts_key: bool,
}

/// Sanitized configuration snapshot serialized to the WebView UI.
/// Contains ZERO API secrets or signing keys.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSnapshot {
    pub effective_locale: String,
    pub is_zh: bool,
    pub engine: String,
    pub instant_translation: bool,
    pub primary_language: String,
    pub secondary_language: String,
    pub source_language: String,
    pub target_language: String,
    pub target_language_selection: String,
    pub auto_selection_mode: String,
    pub auto_split_words: bool,
    pub separators: String,
    pub ignore_regexp: String,
    pub show_hover_translation: bool,
    pub show_doc_annotations: bool,
    pub preferred_naming_style: String,
    pub popup_position: String,
    pub popup_width: u32,
    pub popup_height: u32,
    pub popup_adaptive_height: bool,
    pub cache_enabled: bool,
    pub cache_ttl_hours: u64,
    pub max_history_items: usize,
    pub show_words_on_startup: bool,
    pub word_of_the_day_interval_minutes: u32,
    pub keep_format: bool,
    pub strip_articles_in_identifier: bool,
    pub auto_replace: bool,
    pub select_target_language_before_replacement: bool,
    pub doc_bilingual_mode: bool,
    pub fold_original_in_doc: bool,
    pub open_doc_preview_tab: bool,
    pub preserve_inline_tags_in_doc: bool,
    pub hover_comment_translation: String,
    pub tts_engine: String,
    pub tts_accent: String,
    pub edge_voice: String,
    pub azure_speech_region: String,
    pub tts_speed: f64,
    pub tts_auto_play: bool,
    pub tts_secrets_status: TtsSecretStatus,
    pub engines: Vec<EngineStatusEntry>,
}

fn storage_string(key: &str) -> Option<String> {
    storage::get(key).ok().flatten().filter(|v| !v.trim().is_empty())
}

fn storage_bool(key: &str) -> Option<bool> {
    match storage::get(key).ok().flatten().as_deref() {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    }
}

fn setting_string_nonempty(key: &str, default: &str) -> String {
    host::setting_string(key)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn setting_enum(key: &str, allowed: &[&str], default: &str) -> String {
    host::setting_string(key)
        .map(|s| s.trim().to_owned())
        .filter(|s| allowed.contains(&s.as_str()))
        .unwrap_or_else(|| default.to_owned())
}

pub fn is_zh_locale(locale: &str) -> bool {
    locale.trim().to_ascii_lowercase().starts_with("zh")
}

impl TranslationConfig {
    pub fn load() -> Self {
        let ide_locale = {
            let raw = host::locale();
            if raw.trim().is_empty() { "en".to_owned() } else { raw }
        };
        let ui_language = setting_enum("uiLanguage", &["auto", "en", "zh-CN"], "auto");
        let effective_locale = if ui_language == "auto" {
            ide_locale
        } else {
            ui_language.clone()
        };

        let engine = storage_string(OVERRIDE_ENGINE)
            .and_then(|s| EngineId::parse(&s))
            .or_else(|| host::setting_string("engine").and_then(|s| EngineId::parse(&s)))
            .unwrap_or(EngineId::Microsoft);
        let instant_translation = storage_bool(OVERRIDE_INSTANT)
            .unwrap_or_else(|| host::setting_bool("instantTranslation").unwrap_or(true));

        let primary_language =
            normalize_lang_pref(host::setting_string("primaryLanguage").as_deref(), false, "zh-CN");
        let secondary_language =
            normalize_lang_pref(host::setting_string("secondaryLanguage").as_deref(), false, "en");

        let source_language = normalize_lang_pref(
            storage_string(OVERRIDE_SOURCE_LANG)
                .or_else(|| host::setting_string("sourceLanguage"))
                .as_deref(),
            true,
            "auto",
        );
        let target_language = normalize_lang_pref(
            storage_string(OVERRIDE_TARGET_LANG)
                .or_else(|| host::setting_string("targetLanguage"))
                .as_deref(),
            true,
            "auto",
        );
        let target_language_selection = setting_enum(
            "targetLanguageSelection",
            &["primary", "last", "default"],
            "primary",
        );

        let auto_selection_mode =
            setting_enum("autoSelectionMode", &["inclusive", "exclusive"], "inclusive");
        let auto_split_words = storage_bool(OVERRIDE_AUTO_SPLIT)
            .unwrap_or_else(|| host::setting_bool("autoSplitWords").unwrap_or(true));
        let separators = host::setting_string("separators")
            .unwrap_or_else(|| "_-.".to_owned());
        let ignore_regexp = host::setting_string("ignoreRegExp")
            .unwrap_or_default()
            .trim()
            .to_owned();
        let show_hover_translation = host::setting_bool("showHoverTranslation").unwrap_or(true);
        let show_doc_annotations = storage_bool(OVERRIDE_INLINE_DOC)
            .unwrap_or_else(|| host::setting_bool("showDocAnnotations").unwrap_or(true));
        let inline_annotation_color = host::setting_string("inlineAnnotationColor")
            .unwrap_or_default()
            .trim()
            .to_owned();
        let preferred_naming_style = setting_enum(
            "preferredNamingStyle",
            &[
                "camelCase",
                "PascalCase",
                "snake_case",
                "SCREAMING_SNAKE_CASE",
                "kebab-case",
                "dot.case",
                "Title Case",
                "UPPER CASE",
                "lower case",
                "original",
            ],
            "camelCase",
        );
        let popup_position = setting_enum(
            "popupPosition",
            &[
                "auto",
                "near-selection",
                "center",
                "top-center",
                "bottom-center",
                "top-left",
                "top-right",
                "middle-left",
                "middle-right",
                "bottom-left",
                "bottom-right",
            ],
            "auto",
        );
        let popup_width = host::setting_number("popupWidth")
            .filter(|v| v.is_finite())
            .map_or(460, |n| (n.round() as i64).clamp(240, 800) as u32);
        let popup_height = host::setting_number("popupHeight")
            .filter(|v| v.is_finite())
            .map_or(460, |n| (n.round() as i64).clamp(160, 800) as u32);
        let popup_adaptive_height = host::setting_bool("popupAdaptiveHeight").unwrap_or(true);
        let cache_enabled = host::setting_bool("cacheEnabled").unwrap_or(true);
        let cache_ttl_hours = host::setting_number("cacheTtlHours")
            .filter(|v| v.is_finite())
            .map_or(168, |n| (n.round() as i64).clamp(0, 87600) as u64);
        let max_history_items = host::setting_number("maxHistoryItems")
            .filter(|v| v.is_finite())
            .map_or(100, |n| (n.round() as i64).clamp(10, 500) as usize);
        let show_words_on_startup = host::setting_bool("showWordsOnStartup").unwrap_or(false);
        let word_of_the_day_interval_minutes = host::setting_number("wordOfTheDayIntervalMinutes")
            .filter(|v| v.is_finite())
            .map_or(0, |n| (n.round() as i64).clamp(0, 1440) as u32);

        let keep_format = host::setting_bool("keepFormat").unwrap_or(true);
        let strip_articles_in_identifier =
            host::setting_bool("stripArticlesInIdentifier").unwrap_or(true);
        let auto_replace = host::setting_bool("autoReplace").unwrap_or(false);
        let select_target_language_before_replacement =
            host::setting_bool("selectTargetLanguageBeforeReplacement").unwrap_or(false);
        let doc_bilingual_mode = storage_bool(OVERRIDE_DOC_BILINGUAL)
            .unwrap_or_else(|| host::setting_bool("docBilingualMode").unwrap_or(false));
        let fold_original_in_doc = host::setting_bool("foldOriginalInDoc").unwrap_or(false);
        let open_doc_preview_tab = host::setting_bool("openDocPreviewTab").unwrap_or(true);
        let preserve_inline_tags_in_doc =
            host::setting_bool("preserveInlineTagsInDoc").unwrap_or(true);
        let hover_comment_translation = setting_enum(
            "hoverCommentTranslation",
            &["auto-free", "auto-all", "cached-only", "off"],
            "auto-free",
        );

        let openai_base_url =
            setting_string_nonempty("openaiBaseUrl", "https://api.openai.com/v1");
        let openai_model = setting_string_nonempty("openaiModel", "gpt-4o-mini");
        let openai_send_temperature = host::setting_bool("openaiSendTemperature").unwrap_or(true);
        let openai_temperature = host::setting_number("openaiTemperature")
            .filter(|v| v.is_finite())
            .map_or(0.2, |v| v.clamp(0.0, 2.0));
        let openai_reasoning_effort = {
            let raw = host::setting_string("openaiReasoningEffort")
                .unwrap_or_default()
                .trim()
                .to_owned();
            if raw.is_empty() || raw.eq_ignore_ascii_case("default") {
                None
            } else if raw.eq_ignore_ascii_case("custom") {
                host::setting_string("openaiReasoningEffortCustom")
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            } else {
                Some(raw)
            }
        };
        let openai_structured_dict = host::setting_bool("openaiStructuredDict").unwrap_or(true);
        let openai_system_prompt = host::setting_string("openaiSystemPrompt").unwrap_or_default();
        let openai_translate_prompt =
            host::setting_string("openaiTranslatePrompt").unwrap_or_default();
        let openai_document_prompt =
            host::setting_string("openaiDocumentPrompt").unwrap_or_default();

        let deepl_tier = setting_enum("deeplTier", &["free", "pro", "custom"], "free");
        let deepl_custom_url =
            host::setting_string("deeplCustomUrl").unwrap_or_default().trim().to_owned();
        let deepl_formality = setting_enum(
            "deeplFormality",
            &["default", "more", "less", "prefer_more", "prefer_less"],
            "default",
        );

        let microsoft_mode = setting_enum("microsoftMode", &["edge-free", "azure"], "edge-free");
        let microsoft_region = setting_string_nonempty("microsoftRegion", "global");
        let microsoft_custom_endpoint = host::setting_string("microsoftCustomEndpoint")
            .unwrap_or_default()
            .trim()
            .to_owned();

        let google_mode = setting_enum("googleMode", &["free", "cloud-api"], "free");
        let google_custom_host =
            host::setting_string("googleCustomHost").unwrap_or_default().trim().to_owned();
        let google_use_spell_check = host::setting_bool("googleUseSpellCheck").unwrap_or(true);

        let youdao_app_key = host::setting_string("youdaoAppKey").unwrap_or_default().trim().to_owned();
        let youdao_app_secret =
            host::setting_string("youdaoAppSecret").unwrap_or_default().trim().to_owned();

        let baidu_app_id = host::setting_string("baiduAppId").unwrap_or_default().trim().to_owned();
        let baidu_secret_key =
            host::setting_string("baiduSecretKey").unwrap_or_default().trim().to_owned();

        let alibaba_access_key_id = host::setting_string("alibabaAccessKeyId")
            .unwrap_or_default()
            .trim()
            .to_owned();
        let alibaba_access_key_secret = host::setting_string("alibabaAccessKeySecret")
            .unwrap_or_default()
            .trim()
            .to_owned();
        let alibaba_region_id = setting_string_nonempty("alibabaRegionId", "cn-hangzhou");
        let alibaba_scene = setting_enum(
            "alibabaScene",
            &[
                "general",
                "title",
                "description",
                "communication",
                "medical",
                "social",
                "finance",
            ],
            "general",
        );

        let tts_engine = storage_string(OVERRIDE_TTS_ENGINE)
            .and_then(|s| TtsEngineId::parse(&s))
            .or_else(|| host::setting_string("ttsEngine").and_then(|s| TtsEngineId::parse(&s)))
            .unwrap_or(TtsEngineId::Auto);
        let tts_accent = setting_enum("ttsAccent", &["us", "uk"], "us");
        let edge_voice = storage_string(OVERRIDE_EDGE_VOICE)
            .unwrap_or_else(|| setting_string_nonempty("edgeVoice", "auto"));
        let azure_speech_region = setting_string_nonempty("azureSpeechRegion", "eastus");
        let azure_speech_voice = setting_string_nonempty("azureSpeechVoice", "auto");
        let openai_tts_base_url = host::setting_string("openaiTtsBaseUrl")
            .unwrap_or_default()
            .trim()
            .to_owned();
        let openai_tts_model = setting_enum(
            "openaiTtsModel",
            &["gpt-4o-mini-tts", "tts-1", "tts-1-hd"],
            "gpt-4o-mini-tts",
        );
        let openai_tts_voice = setting_enum(
            "openaiTtsVoice",
            &[
                "alloy", "ash", "ballad", "coral", "echo", "fable", "marin", "cedar", "nova",
                "onyx", "sage", "shimmer", "verse",
            ],
            "alloy",
        );
        let openai_tts_instructions = host::setting_string("openaiTtsInstructions")
            .unwrap_or_default()
            .trim()
            .to_owned();
        let tts_speed = host::setting_number("ttsSpeed")
            .filter(|v| v.is_finite())
            .map_or(1.0, |v| v.clamp(0.5, 2.0));
        let tts_auto_play = host::setting_bool("ttsAutoPlay").unwrap_or(false);

        Self {
            ui_language,
            effective_locale,
            engine,
            instant_translation,
            primary_language,
            secondary_language,
            source_language,
            target_language,
            target_language_selection,
            auto_selection_mode,
            auto_split_words,
            separators,
            ignore_regexp,
            show_hover_translation,
            show_doc_annotations,
            inline_annotation_color,
            preferred_naming_style,
            popup_position,
            popup_width,
            popup_height,
            popup_adaptive_height,
            cache_enabled,
            cache_ttl_hours,
            max_history_items,
            show_words_on_startup,
            word_of_the_day_interval_minutes,
            keep_format,
            strip_articles_in_identifier,
            auto_replace,
            select_target_language_before_replacement,
            doc_bilingual_mode,
            fold_original_in_doc,
            open_doc_preview_tab,
            preserve_inline_tags_in_doc,
            hover_comment_translation,
            openai_base_url,
            openai_model,
            openai_send_temperature,
            openai_temperature,
            openai_reasoning_effort,
            openai_structured_dict,
            openai_system_prompt,
            openai_translate_prompt,
            openai_document_prompt,
            deepl_tier,
            deepl_custom_url,
            deepl_formality,
            microsoft_mode,
            microsoft_region,
            microsoft_custom_endpoint,
            google_mode,
            google_custom_host,
            google_use_spell_check,
            youdao_app_key,
            youdao_app_secret,
            baidu_app_id,
            baidu_secret_key,
            alibaba_access_key_id,
            alibaba_access_key_secret,
            alibaba_region_id,
            alibaba_scene,
            tts_engine,
            tts_accent,
            edge_voice,
            azure_speech_region,
            azure_speech_voice,
            openai_tts_base_url,
            openai_tts_model,
            openai_tts_voice,
            openai_tts_instructions,
            tts_speed,
            tts_auto_play,
        }
    }

    pub fn is_zh(&self) -> bool {
        is_zh_locale(&self.effective_locale)
    }

    pub fn popup_config_json(&self) -> serde_json::Value {
        serde_json::json!({
            "position": self.popup_position,
            "width": self.popup_width,
            "height": self.popup_height,
            "adaptiveHeight": self.popup_adaptive_height,
        })
    }

    pub fn effective_openai_temperature(&self) -> Option<f64> {
        if self.openai_send_temperature {
            Some(self.openai_temperature)
        } else {
            None
        }
    }

    pub fn effective_openai_tts_base_url(&self) -> &str {
        if self.openai_tts_base_url.trim().is_empty() {
            &self.openai_base_url
        } else {
            self.openai_tts_base_url.trim()
        }
    }

    pub fn openai_tts_shares_chat_origin(&self) -> bool {
        if self.openai_tts_base_url.trim().is_empty() {
            return true;
        }
        let Ok(chat_url) = self.openai_chat_url() else {
            return false;
        };
        let Ok(tts_url) = self.openai_tts_url() else {
            return false;
        };
        match (parse_exact_origin(&chat_url), parse_exact_origin(&tts_url)) {
            (Ok(c), Ok(t)) => c.is_https && t.is_https && c.origin == t.origin,
            _ => false,
        }
    }

    pub fn openai_chat_url(&self) -> Result<String, Error> {
        let base = self.openai_base_url.trim().trim_end_matches('/');
        if base.is_empty() {
            return Err(Error::Invalid("OpenAI base URL is empty".into()));
        }
        if base.ends_with("/chat/completions") {
            Ok(base.to_owned())
        } else {
            Ok(format!("{base}/chat/completions"))
        }
    }

    pub fn openai_tts_url(&self) -> Result<String, Error> {
        let base = self.effective_openai_tts_base_url().trim().trim_end_matches('/');
        if base.is_empty() {
            return Err(Error::Invalid("OpenAI TTS base URL is empty".into()));
        }
        if base.ends_with("/audio/speech") {
            Ok(base.to_owned())
        } else {
            Ok(format!("{base}/audio/speech"))
        }
    }

    pub fn deepl_endpoint_url(&self) -> Result<String, Error> {
        match self.deepl_tier.as_str() {
            "pro" => Ok(format!("{DEEPL_PRO_ORIGIN}/v2/translate")),
            "custom" => {
                if self.deepl_custom_url.trim().is_empty() {
                    return Err(Error::Invalid(
                        "DeepL custom tier selected but `deeplCustomUrl` is empty".into(),
                    ));
                }
                Ok(self.deepl_custom_url.trim().to_owned())
            }
            _ => Ok(format!("{DEEPL_FREE_ORIGIN}/v2/translate")),
        }
    }

    pub fn microsoft_azure_base_url(&self) -> String {
        if self.microsoft_custom_endpoint.trim().is_empty() {
            MICROSOFT_DEFAULT_ORIGIN.to_owned()
        } else {
            self.microsoft_custom_endpoint
                .trim()
                .trim_end_matches('/')
                .to_owned()
        }
    }

    pub fn inspect_openai_secret(&self) -> EndpointSecretCheck {
        match self.openai_chat_url() {
            Ok(url) => inspect_endpoint_secret(
                SECRET_GROUP_OPENAI,
                LEGACY_SECRET_OPENAI,
                &url,
                true,
            ),
            Err(err) => EndpointSecretCheck::InvalidUrl(err.to_string()),
        }
    }

    pub fn inspect_openai_tts_secret(&self) -> EndpointSecretCheck {
        let url = match self.openai_tts_url() {
            Ok(url) => url,
            Err(err) => return EndpointSecretCheck::InvalidUrl(err.to_string()),
        };
        let parsed = match parse_exact_origin(&url) {
            Ok(p) => p,
            Err(err) => return EndpointSecretCheck::InvalidUrl(err.to_string()),
        };
        if !parsed.is_https {
            if parsed.is_loopback {
                return EndpointSecretCheck::ReadyKeylessLoopback {
                    origin: parsed.origin,
                };
            }
            return EndpointSecretCheck::RequiresHttps {
                secret_group: SECRET_GROUP_OPENAI_TTS,
                origin: parsed.origin,
            };
        }
        let dedicated_slot = match endpoint_secret_slot_for_parsed(SECRET_GROUP_OPENAI_TTS, &parsed) {
            Ok(slot) => slot,
            Err(err) => return EndpointSecretCheck::InvalidUrl(err.to_string()),
        };
        if host::secret_is_set(&dedicated_slot) {
            return EndpointSecretCheck::ReadyWithSecret {
                secret_name: dedicated_slot,
                origin: parsed.origin,
            };
        }
        let shares_chat_origin = self.openai_tts_shares_chat_origin();
        if shares_chat_origin
            && let Ok(chat_slot) = endpoint_secret_slot_for_parsed(SECRET_GROUP_OPENAI, &parsed)
            && host::secret_is_set(&chat_slot)
        {
            return EndpointSecretCheck::ReadyWithSecret {
                secret_name: chat_slot,
                origin: parsed.origin,
            };
        }
        if parsed.is_loopback {
            return EndpointSecretCheck::ReadyKeylessLoopback {
                origin: parsed.origin,
            };
        }
        let legacy_tts = host::secret_is_set(LEGACY_SECRET_OPENAI_TTS);
        let legacy_chat = shares_chat_origin && host::secret_is_set(LEGACY_SECRET_OPENAI);
        EndpointSecretCheck::MissingSecret {
            secret_name: dedicated_slot,
            origin: parsed.origin,
            legacy_secret_present: legacy_tts || legacy_chat,
            legacy_secret_name: if legacy_tts {
                LEGACY_SECRET_OPENAI_TTS
            } else {
                LEGACY_SECRET_OPENAI
            },
        }
    }

    pub fn resolve_openai_tts_secret(&self) -> Result<EndpointAuth, Error> {
        resolve_from_check(self.inspect_openai_tts_secret())
    }

    pub fn has_dedicated_openai_tts_key(&self) -> bool {
        self.openai_tts_url()
            .ok()
            .and_then(|url| endpoint_secret_slot(SECRET_GROUP_OPENAI_TTS, &url).ok())
            .is_some_and(|(slot, _)| host::secret_is_set(&slot))
    }

    pub fn inspect_deepl_secret(&self) -> EndpointSecretCheck {
        match self.deepl_endpoint_url() {
            Ok(url) => inspect_endpoint_secret(
                SECRET_GROUP_DEEPL,
                LEGACY_SECRET_DEEPL,
                &url,
                false,
            ),
            Err(err) => EndpointSecretCheck::InvalidUrl(err.to_string()),
        }
    }

    pub fn inspect_microsoft_azure_secret(&self) -> EndpointSecretCheck {
        let base = self.microsoft_azure_base_url();
        inspect_endpoint_secret(
            SECRET_GROUP_MICROSOFT,
            LEGACY_SECRET_MICROSOFT,
            &base,
            false,
        )
    }

    pub fn binding_targets(&self) -> Vec<EndpointBindingTarget> {
        let mut out = Vec::with_capacity(4);
        out.push(EndpointBindingTarget {
            id: "openai",
            secret_group: SECRET_GROUP_OPENAI,
            legacy_secret_name: LEGACY_SECRET_OPENAI,
            label_en: "OpenAI / Compatible LLM",
            label_zh: "OpenAI / 兼容大模型",
            url: self
                .openai_chat_url()
                .unwrap_or_else(|_| self.openai_base_url.clone()),
            allow_keyless_loopback: true,
        });
        out.push(EndpointBindingTarget {
            id: "openai-tts",
            secret_group: SECRET_GROUP_OPENAI_TTS,
            legacy_secret_name: LEGACY_SECRET_OPENAI_TTS,
            label_en: "OpenAI TTS",
            label_zh: "OpenAI 语音朗读",
            url: self
                .openai_tts_url()
                .unwrap_or_else(|_| self.effective_openai_tts_base_url().to_owned()),
            allow_keyless_loopback: true,
        });
        let deepl_url = self
            .deepl_endpoint_url()
            .unwrap_or_else(|_| self.deepl_custom_url.clone());
        out.push(EndpointBindingTarget {
            id: "deepl",
            secret_group: SECRET_GROUP_DEEPL,
            legacy_secret_name: LEGACY_SECRET_DEEPL,
            label_en: "DeepL",
            label_zh: "DeepL 翻译",
            url: deepl_url,
            allow_keyless_loopback: false,
        });
        let ms_url = self.microsoft_azure_base_url();
        out.push(EndpointBindingTarget {
            id: "microsoft",
            secret_group: SECRET_GROUP_MICROSOFT,
            legacy_secret_name: LEGACY_SECRET_MICROSOFT,
            label_en: "Microsoft Azure Translator",
            label_zh: "微软 Azure 翻译",
            url: ms_url,
            allow_keyless_loopback: false,
        });
        out
    }

    pub fn snapshot(&self) -> ConfigSnapshot {
        let zh = self.is_zh();
        let openai_check = self.inspect_openai_secret();
        let openai_tts_check = self.inspect_openai_tts_secret();
        let deepl_check = self.inspect_deepl_secret();
        let ms_azure_check = self.inspect_microsoft_azure_secret();
        let openai_tts_key = self.has_dedicated_openai_tts_key();
        let google_key = host::secret_is_set("google-api-key");
        let azure_speech_key = host::secret_is_set("azure-speech-api-key");

        let engines = vec![
            EngineStatusEntry {
                id: "google",
                name: EngineId::Google.display_name(zh).to_owned(),
                configured: self.google_mode == "free" || google_key,
                mode: self.google_mode.clone(),
                note: if self.google_mode == "free" {
                    if zh { "免密钥 · 含词典释义" } else { "No key · Rich dictionary" }.to_owned()
                } else if google_key {
                    if zh { "Cloud API 密钥已配置" } else { "Cloud API key ready" }.to_owned()
                } else {
                    if zh { "缺少 google-api-key 密钥" } else { "Needs google-api-key secret" }.to_owned()
                },
            },
            EngineStatusEntry {
                id: "microsoft",
                name: EngineId::Microsoft.display_name(zh).to_owned(),
                configured: self.microsoft_mode == "edge-free" || ms_azure_check.is_ready(),
                mode: self.microsoft_mode.clone(),
                note: if self.microsoft_mode == "edge-free" {
                    if zh { "Edge 免密钥模式" } else { "Edge free mode (no key)" }.to_owned()
                } else {
                    match &ms_azure_check {
                        EndpointSecretCheck::ReadyWithSecret { .. } => {
                            format!("Azure ({})", self.microsoft_region)
                        }
                        EndpointSecretCheck::RequiresHttps { origin, .. } => {
                            if zh {
                                format!("需要 HTTPS · {}", host_display(origin))
                            } else {
                                format!("HTTPS required · {}", host_display(origin))
                            }
                        }
                        EndpointSecretCheck::InvalidUrl(_) => {
                            if zh { "自定义地址无效" } else { "Invalid custom endpoint URL" }.to_owned()
                        }
                        EndpointSecretCheck::MissingSecret { origin, .. } => {
                            if zh {
                                format!("需配置端点密钥 · {}", host_display(origin))
                            } else {
                                format!("Configure key · {}", host_display(origin))
                            }
                        }
                        EndpointSecretCheck::ReadyKeylessLoopback { .. } => {
                            format!("Azure ({})", self.microsoft_region)
                        }
                    }
                },
            },
            EngineStatusEntry {
                id: "openai",
                name: EngineId::Openai.display_name(zh).to_owned(),
                configured: openai_check.is_ready(),
                mode: self.openai_model.clone(),
                note: match &openai_check {
                    EndpointSecretCheck::ReadyWithSecret { origin, .. } => {
                        format!("{} · {}", self.openai_model, host_display(origin))
                    }
                    EndpointSecretCheck::ReadyKeylessLoopback { .. } => {
                        if zh {
                            format!("{} · 本机免密钥", self.openai_model)
                        } else {
                            format!("{} · local (keyless)", self.openai_model)
                        }
                    }
                    EndpointSecretCheck::RequiresHttps { origin, .. } => {
                        if zh {
                            format!("需要 HTTPS · {}", host_display(origin))
                        } else {
                            format!("HTTPS required · {}", host_display(origin))
                        }
                    }
                    EndpointSecretCheck::InvalidUrl(_) => {
                        if zh { "OpenAI 地址无效" } else { "Invalid OpenAI base URL" }.to_owned()
                    }
                    EndpointSecretCheck::MissingSecret { origin, .. } => {
                        if zh {
                            format!("需配置端点密钥 · {}", host_display(origin))
                        } else {
                            format!("Configure key · {}", host_display(origin))
                        }
                    }
                },
            },
            EngineStatusEntry {
                id: "deepl",
                name: EngineId::Deepl.display_name(zh).to_owned(),
                configured: deepl_check.is_ready(),
                mode: self.deepl_tier.clone(),
                note: match &deepl_check {
                    EndpointSecretCheck::ReadyWithSecret { .. } => {
                        format!("{} · {}", self.deepl_tier, if zh { "密钥已就绪" } else { "Key ready" })
                    }
                    EndpointSecretCheck::RequiresHttps { origin, .. } => {
                        if zh {
                            format!("需要 HTTPS · {}", host_display(origin))
                        } else {
                            format!("HTTPS required · {}", host_display(origin))
                        }
                    }
                    EndpointSecretCheck::InvalidUrl(_) => {
                        if zh { "自定义地址无效" } else { "Invalid custom URL" }.to_owned()
                    }
                    EndpointSecretCheck::MissingSecret { origin, .. } => {
                        if zh {
                            format!("需配置端点密钥 · {}", host_display(origin))
                        } else {
                            format!("Configure key · {}", host_display(origin))
                        }
                    }
                    EndpointSecretCheck::ReadyKeylessLoopback { .. } => {
                        format!("{} · {}", self.deepl_tier, if zh { "本机免密钥" } else { "local" })
                    }
                },
            },
            EngineStatusEntry {
                id: "youdao",
                name: EngineId::Youdao.display_name(zh).to_owned(),
                configured: !self.youdao_app_key.is_empty() && !self.youdao_app_secret.is_empty(),
                mode: "v3".to_owned(),
                note: if !self.youdao_app_key.is_empty() && !self.youdao_app_secret.is_empty() {
                    if zh { "AppKey 与签名密钥已配置" } else { "AppKey & secret configured" }.to_owned()
                } else {
                    if zh { "需配置有道 AppKey 与 Secret" } else { "Configure AppKey & Secret in Settings" }.to_owned()
                },
            },
            EngineStatusEntry {
                id: "baidu",
                name: EngineId::Baidu.display_name(zh).to_owned(),
                configured: !self.baidu_app_id.is_empty() && !self.baidu_secret_key.is_empty(),
                mode: "vip".to_owned(),
                note: if !self.baidu_app_id.is_empty() && !self.baidu_secret_key.is_empty() {
                    if zh { "AppID 与密钥已配置" } else { "AppID & secret configured" }.to_owned()
                } else {
                    if zh { "需配置百度 AppID 与 Secret" } else { "Configure AppID & Secret in Settings" }.to_owned()
                },
            },
            EngineStatusEntry {
                id: "alibaba",
                name: EngineId::Alibaba.display_name(zh).to_owned(),
                configured: !self.alibaba_access_key_id.is_empty()
                    && !self.alibaba_access_key_secret.is_empty(),
                mode: self.alibaba_region_id.clone(),
                note: if !self.alibaba_access_key_id.is_empty()
                    && !self.alibaba_access_key_secret.is_empty()
                {
                    format!("{} · {}", self.alibaba_region_id, self.alibaba_scene)
                } else {
                    if zh { "需配置阿里云 AccessKey" } else { "Configure AccessKey in Settings" }.to_owned()
                },
            },
        ];

        ConfigSnapshot {
            effective_locale: self.effective_locale.clone(),
            is_zh: zh,
            engine: self.engine.as_str().to_owned(),
            instant_translation: self.instant_translation,
            primary_language: self.primary_language.clone(),
            secondary_language: self.secondary_language.clone(),
            source_language: self.source_language.clone(),
            target_language: self.target_language.clone(),
            target_language_selection: self.target_language_selection.clone(),
            auto_selection_mode: self.auto_selection_mode.clone(),
            auto_split_words: self.auto_split_words,
            separators: self.separators.clone(),
            ignore_regexp: self.ignore_regexp.clone(),
            show_hover_translation: self.show_hover_translation,
            show_doc_annotations: self.show_doc_annotations,
            preferred_naming_style: self.preferred_naming_style.clone(),
            popup_position: self.popup_position.clone(),
            popup_width: self.popup_width,
            popup_height: self.popup_height,
            popup_adaptive_height: self.popup_adaptive_height,
            cache_enabled: self.cache_enabled,
            cache_ttl_hours: self.cache_ttl_hours,
            max_history_items: self.max_history_items,
            show_words_on_startup: self.show_words_on_startup,
            word_of_the_day_interval_minutes: self.word_of_the_day_interval_minutes,
            keep_format: self.keep_format,
            strip_articles_in_identifier: self.strip_articles_in_identifier,
            auto_replace: self.auto_replace,
            select_target_language_before_replacement: self.select_target_language_before_replacement,
            doc_bilingual_mode: self.doc_bilingual_mode,
            fold_original_in_doc: self.fold_original_in_doc,
            open_doc_preview_tab: self.open_doc_preview_tab,
            preserve_inline_tags_in_doc: self.preserve_inline_tags_in_doc,
            hover_comment_translation: self.hover_comment_translation.clone(),
            tts_engine: self.tts_engine.as_str().to_owned(),
            tts_accent: self.tts_accent.clone(),
            edge_voice: self.edge_voice.clone(),
            azure_speech_region: self.azure_speech_region.clone(),
            tts_speed: self.tts_speed,
            tts_auto_play: self.tts_auto_play,
            tts_secrets_status: TtsSecretStatus {
                openai_tts_ready: openai_tts_check.is_ready(),
                azure_speech_ready: azure_speech_key,
                has_separate_openai_tts_key: openai_tts_key,
            },
            engines,
        }
    }
}

pub fn set_engine_override(engine: EngineId) -> Result<(), Error> {
    storage::set(OVERRIDE_ENGINE, engine.as_str())
}

pub fn set_language_overrides(source: Option<&str>, target: Option<&str>) -> Result<(), Error> {
    if let Some(src) = source {
        storage::set(OVERRIDE_SOURCE_LANG, &normalize_lang_pref(Some(src), true, "auto"))?;
    }
    if let Some(tgt) = target {
        let norm = normalize_lang_pref(Some(tgt), true, "auto");
        storage::set(OVERRIDE_TARGET_LANG, &norm)?;
        if norm != "auto" {
            let _ = storage::set(STATE_LAST_TARGET_LANG, &norm);
        }
    }
    Ok(())
}

pub fn record_last_target_language(target: &str) {
    let norm = normalize_lang_pref(Some(target), true, "auto");
    if norm != "auto" {
        let _ = storage::set(STATE_LAST_TARGET_LANG, &norm);
    }
}

pub fn last_target_language() -> Option<String> {
    storage_string(STATE_LAST_TARGET_LANG)
        .map(|s| normalize_lang_pref(Some(&s), false, ""))
        .filter(|s| !s.is_empty() && s != "auto")
}

pub fn set_auto_split_override(enabled: bool) -> Result<(), Error> {
    storage::set(OVERRIDE_AUTO_SPLIT, if enabled { "true" } else { "false" })
}

pub fn set_instant_translation_override(enabled: bool) -> Result<(), Error> {
    storage::set(OVERRIDE_INSTANT, if enabled { "true" } else { "false" })
}

pub fn set_doc_bilingual_override(enabled: bool) -> Result<(), Error> {
    storage::set(OVERRIDE_DOC_BILINGUAL, if enabled { "true" } else { "false" })
}

pub fn set_tts_engine_override(tts: TtsEngineId) -> Result<(), Error> {
    storage::set(OVERRIDE_TTS_ENGINE, tts.as_str())
}

pub fn set_edge_voice_override(voice: &str) -> Result<(), Error> {
    let v = if voice.trim().is_empty() { "auto" } else { voice.trim() };
    storage::set(OVERRIDE_EDGE_VOICE, v)
}

pub fn clear_overrides_for_changed_keys(data: &str) {
    let keys: Vec<String> = serde_json::from_str(data).unwrap_or_default();
    let touches = |name: &str| {
        keys.is_empty()
            || keys
                .iter()
                .any(|k| k == name || k.ends_with(&format!(".{name}")))
    };
    if touches("engine") {
        let _ = storage::delete(OVERRIDE_ENGINE);
    }
    if touches("sourceLanguage") {
        let _ = storage::delete(OVERRIDE_SOURCE_LANG);
    }
    if touches("targetLanguage") {
        let _ = storage::delete(OVERRIDE_TARGET_LANG);
    }
    if touches("autoSplitWords") {
        let _ = storage::delete(OVERRIDE_AUTO_SPLIT);
    }
    if touches("showDocAnnotations") {
        let _ = storage::delete(OVERRIDE_INLINE_DOC);
    }
    if touches("instantTranslation") {
        let _ = storage::delete(OVERRIDE_INSTANT);
    }
    if touches("docBilingualMode") {
        let _ = storage::delete(OVERRIDE_DOC_BILINGUAL);
    }
    if touches("ttsEngine") {
        let _ = storage::delete(OVERRIDE_TTS_ENGINE);
    }
    if touches("edgeVoice") {
        let _ = storage::delete(OVERRIDE_EDGE_VOICE);
    }
}

fn parse_port(raw: &str) -> Result<u16, Error> {
    if raw.is_empty() || raw.starts_with('0') || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Invalid(format!(
            "Endpoint URL has invalid port `{raw}`"
        )));
    }
    let port: u16 = raw
        .parse()
        .map_err(|_| Error::Invalid(format!("Endpoint URL port out of range: `{raw}`")))?;
    if port == 0 {
        return Err(Error::Invalid("Endpoint URL port cannot be 0".into()));
    }
    Ok(port)
}

/// Strictly parses and canonicalizes an HTTP(S) URL into its exact origin (`scheme://host[:port]`).
/// Rejects userinfo (`@`), backslashes (`\`), invalid hosts/ports, and unsupported schemes.
pub fn parse_exact_origin(raw: &str) -> Result<ParsedOrigin, Error> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::Invalid("Endpoint URL is empty".into()));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(Error::Invalid(
            "Endpoint URL contains invalid whitespace or control characters".into(),
        ));
    }
    let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
        return Err(Error::Invalid(
            "Endpoint URL must start with https:// or http://".into(),
        ));
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    let is_https = match scheme.as_str() {
        "https" => true,
        "http" => false,
        _ => {
            return Err(Error::Invalid(format!(
                "Unsupported endpoint URL scheme `{scheme}` (expected https or http)"
            )));
        }
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err(Error::Invalid("Endpoint URL is missing a host".into()));
    }
    if authority.contains('@') {
        return Err(Error::Invalid(
            "Endpoint URL must not contain embedded credentials or `@` in authority".into(),
        ));
    }
    if authority.contains('\\') {
        return Err(Error::Invalid(
            "Endpoint URL must not contain backslashes in authority".into(),
        ));
    }

    let (canonical_host, port, is_loopback) =
        if let Some(after_open) = authority.strip_prefix('[') {
            let Some((ip_raw, after_close)) = after_open.split_once(']') else {
                return Err(Error::Invalid(
                    "Endpoint URL has an unclosed IPv6 bracket".into(),
                ));
            };
            let ip: std::net::Ipv6Addr = ip_raw.parse().map_err(|_| {
                Error::Invalid(format!("Endpoint URL has invalid IPv6 host `[{ip_raw}]`"))
            })?;
            let port = if after_close.is_empty() {
                None
            } else if let Some(port_raw) = after_close.strip_prefix(':') {
                Some(parse_port(port_raw)?)
            } else {
                return Err(Error::Invalid(
                    "Endpoint URL has unexpected characters after IPv6 host".into(),
                ));
            };
            (format!("[{ip}]"), port, ip.is_loopback())
        } else {
            if authority.contains('[') || authority.contains(']') {
                return Err(Error::Invalid(
                    "Endpoint URL has misplaced brackets in host".into(),
                ));
            }
            let (host_raw, port) = if let Some((h, p)) = authority.split_once(':') {
                (h, Some(parse_port(p)?))
            } else {
                (authority, None)
            };
            let host = host_raw.to_ascii_lowercase();
            if host.is_empty()
                || host.starts_with('.')
                || host.ends_with('.')
                || host.contains("..")
                || !host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            {
                return Err(Error::Invalid(format!(
                    "Endpoint URL has invalid host `{host_raw}`"
                )));
            }
            let is_lb = host == "localhost"
                || host
                    .parse::<std::net::Ipv4Addr>()
                    .ok()
                    .is_some_and(|v4| v4.is_loopback());
            (host, port, is_lb)
        };

    let default_port = if is_https { 443 } else { 80 };
    let effective_port = port.filter(|&p| p != default_port);
    let origin = match effective_port {
        Some(p) => format!("{scheme}://{canonical_host}:{p}"),
        None => format!("{scheme}://{canonical_host}"),
    };

    Ok(ParsedOrigin {
        scheme,
        host: canonical_host,
        port: effective_port,
        origin,
        is_https,
        is_loopback,
    })
}

/// Builds a deterministic, collision-resistant secret group entry ID
/// (`[a-z0-9][a-z0-9._-]*`, max 64 chars) from a normalized HTTPS origin.
pub fn origin_secret_entry_id(parsed: &ParsedOrigin) -> Result<String, Error> {
    if !parsed.is_https {
        return Err(Error::Invalid(format!(
            "Cannot derive secret slot for non-HTTPS origin `{}` (HTTPS is required for credentials)",
            parsed.origin
        )));
    }
    let digest = Sha256::digest(parsed.origin.as_bytes());
    let hash16 = &hex::encode(digest)[..16];

    let raw_label = match parsed.port {
        Some(port) => format!("{}_{port}", parsed.host),
        None => parsed.host.clone(),
    };
    let mut prefix = String::with_capacity(raw_label.len().min(47));
    if parsed.host.starts_with('[') {
        prefix.push_str("ipv6-");
    }
    for ch in raw_label.chars() {
        if prefix.len() >= 47 {
            break;
        }
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || matches!(lower, '.' | '_' | '-') {
            prefix.push(lower);
        } else if matches!(lower, ':' | '[' | ']') {
            if !prefix.ends_with('-') && !prefix.is_empty() {
                prefix.push('-');
            }
        }
    }
    let trimmed = prefix.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let clean_prefix = if trimmed.is_empty()
        || !trimmed
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        "origin"
    } else {
        trimmed
    };
    let max_prefix = 64 - 1 - hash16.len();
    let bounded = &clean_prefix[..clean_prefix.len().min(max_prefix)];
    let bounded = bounded.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
    let final_prefix = if bounded.is_empty() { "origin" } else { bounded };
    Ok(format!("{final_prefix}-{hash16}"))
}

fn endpoint_secret_slot_for_parsed(group: &str, parsed: &ParsedOrigin) -> Result<String, Error> {
    let entry = origin_secret_entry_id(parsed)?;
    Ok(format!("{group}/{entry}"))
}

/// Returns the per-origin `<group>/<entry>` secret slot name and normalized HTTPS origin for `url`.
pub fn endpoint_secret_slot(group: &str, url: &str) -> Result<(String, ParsedOrigin), Error> {
    let parsed = parse_exact_origin(url)?;
    let slot = endpoint_secret_slot_for_parsed(group, &parsed)?;
    Ok((slot, parsed))
}

pub fn inspect_endpoint_secret(
    secret_group: &'static str,
    legacy_secret_name: &'static str,
    url: &str,
    allow_keyless_loopback: bool,
) -> EndpointSecretCheck {
    let parsed = match parse_exact_origin(url) {
        Ok(p) => p,
        Err(err) => return EndpointSecretCheck::InvalidUrl(err.to_string()),
    };

    if !parsed.is_https {
        if allow_keyless_loopback && parsed.is_loopback {
            return EndpointSecretCheck::ReadyKeylessLoopback {
                origin: parsed.origin,
            };
        }
        return EndpointSecretCheck::RequiresHttps {
            secret_group,
            origin: parsed.origin,
        };
    }

    let slot = match endpoint_secret_slot_for_parsed(secret_group, &parsed) {
        Ok(s) => s,
        Err(err) => return EndpointSecretCheck::InvalidUrl(err.to_string()),
    };

    if host::secret_is_set(&slot) {
        return EndpointSecretCheck::ReadyWithSecret {
            secret_name: slot,
            origin: parsed.origin,
        };
    }

    if allow_keyless_loopback && parsed.is_loopback {
        return EndpointSecretCheck::ReadyKeylessLoopback {
            origin: parsed.origin,
        };
    }

    EndpointSecretCheck::MissingSecret {
        secret_name: slot,
        origin: parsed.origin,
        legacy_secret_present: host::secret_is_set(legacy_secret_name),
        legacy_secret_name,
    }
}

fn resolve_from_check(check: EndpointSecretCheck) -> Result<EndpointAuth, Error> {
    match check {
        EndpointSecretCheck::ReadyWithSecret {
            secret_name,
            origin,
        } => Ok(EndpointAuth::AttachSecret {
            secret_name,
            origin,
        }),
        EndpointSecretCheck::ReadyKeylessLoopback { origin } => {
            Ok(EndpointAuth::KeylessLoopback { origin })
        }
        EndpointSecretCheck::MissingSecret {
            secret_name,
            origin,
            legacy_secret_present,
            legacy_secret_name,
        } => {
            if legacy_secret_present {
                Err(Error::Invalid(format!(
                    "Endpoint `{origin}` requires its own secret slot `{secret_name}`. Existing shared secret `{legacy_secret_name}` is no longer reused across origins; run `Translation: Configure API Key for Current Endpoint` to explicitly set up a key for `{origin}`."
                )))
            } else {
                Err(Error::Invalid(format!(
                    "Endpoint `{origin}` has no API key configured in slot `{secret_name}`. Run `Translation: Configure API Key for Current Endpoint` to set an API key for `{origin}`."
                )))
            }
        }
        EndpointSecretCheck::RequiresHttps {
            secret_group,
            origin,
        } => Err(Error::Invalid(format!(
            "Endpoint `{origin}` must use HTTPS when carrying credentials (`{secret_group}`). Plain HTTP is only allowed for keyless loopback endpoints."
        ))),
        EndpointSecretCheck::InvalidUrl(msg) => Err(Error::Invalid(msg)),
    }
}

pub fn resolve_endpoint_secret(
    secret_group: &'static str,
    legacy_secret_name: &'static str,
    url: &str,
    allow_keyless_loopback: bool,
) -> Result<EndpointAuth, Error> {
    resolve_from_check(inspect_endpoint_secret(
        secret_group,
        legacy_secret_name,
        url,
        allow_keyless_loopback,
    ))
}

pub fn is_loopback_url(url: &str) -> bool {
    parse_exact_origin(url).is_ok_and(|p| p.is_loopback)
}

fn host_display(url: &str) -> &str {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    rest.split(['/', '?', '#']).next().unwrap_or(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;

    #[test]
    fn snapshot_never_exposes_signing_secrets() {
        let host = MockHost::install().with_capabilities(&["storage", "secrets"]);
        host.set_setting("youdaoAppKey", "\"yd-key-123\"");
        host.set_setting("youdaoAppSecret", "\"SUPER_SECRET_YOUDAO\"");
        host.set_setting("baiduAppId", "\"bd-id-456\"");
        host.set_setting("baiduSecretKey", "\"SUPER_SECRET_BAIDU\"");
        host.set_setting("alibabaAccessKeyId", "\"ali-id-789\"");
        host.set_setting("alibabaAccessKeySecret", "\"SUPER_SECRET_ALIBABA\"");
        host.set_secret("azure-speech-api-key", "SECRET_AZURE_SPEECH");
        host.set_secret("openai-tts-api-key", "SECRET_OPENAI_TTS");

        let cfg = TranslationConfig::load();
        let snap = cfg.snapshot();
        let json = serde_json::to_string(&snap).unwrap();
        assert!(!json.contains("SUPER_SECRET_YOUDAO"));
        assert!(!json.contains("SUPER_SECRET_BAIDU"));
        assert!(!json.contains("SUPER_SECRET_ALIBABA"));
        assert!(!json.contains("SECRET_AZURE_SPEECH"));
        assert!(!json.contains("SECRET_OPENAI_TTS"));
        assert!(snap.engines.iter().find(|e| e.id == "youdao").unwrap().configured);
        assert!(snap.engines.iter().find(|e| e.id == "baidu").unwrap().configured);
        assert!(snap.engines.iter().find(|e| e.id == "alibaba").unwrap().configured);
        assert!(snap.tts_secrets_status.azure_speech_ready);
        // Legacy shared openai-tts-api-key must NOT be reported ready even at the official default origin.
        assert!(!snap.tts_secrets_status.openai_tts_ready);
        assert!(!snap.tts_secrets_status.has_separate_openai_tts_key);

        let (tts_slot, _) = endpoint_secret_slot(SECRET_GROUP_OPENAI_TTS, OPENAI_DEFAULT_ORIGIN).unwrap();
        host.set_secret(&tts_slot, "SECRET_OPENAI_TTS_ORIGIN");
        let snap_bound = cfg.snapshot();
        assert!(snap_bound.tts_secrets_status.openai_tts_ready);
        assert!(snap_bound.tts_secrets_status.has_separate_openai_tts_key);
    }

    #[test]
    fn endpoint_secret_slots_are_distinct_valid_ids_per_normalized_origin() {
        let (s_default, _) = endpoint_secret_slot(
            SECRET_GROUP_OPENAI,
            "https://API.OPENAI.COM:443/v1/chat/completions",
        )
        .unwrap();
        let (s_same, _) = endpoint_secret_slot(
            SECRET_GROUP_OPENAI,
            "https://api.openai.com/v1",
        )
        .unwrap();
        assert_eq!(s_default, s_same);

        let (s_port, _) = endpoint_secret_slot(
            SECRET_GROUP_OPENAI,
            "https://api.openai.com:8443/v1",
        )
        .unwrap();
        let (s_other, _) = endpoint_secret_slot(
            SECRET_GROUP_OPENAI,
            "https://api.deepseek.com/v1",
        )
        .unwrap();
        let (s_ipv6, _) = endpoint_secret_slot(
            SECRET_GROUP_OPENAI,
            "https://[2001:db8::1]:8443/v1",
        )
        .unwrap();
        let long_url = format!("https://{}.example.com/v1", "a".repeat(80));
        let (s_long, _) = endpoint_secret_slot(SECRET_GROUP_OPENAI, &long_url).unwrap();

        assert_ne!(s_default, s_port);
        assert_ne!(s_default, s_other);
        assert_ne!(s_default, s_ipv6);
        assert_ne!(s_default, s_long);

        for slot in [&s_default, &s_port, &s_other, &s_ipv6, &s_long] {
            let (group, entry) = slot.split_once('/').unwrap();
            assert_eq!(group, SECRET_GROUP_OPENAI);
            assert!(!entry.is_empty() && entry.len() <= 64, "bad len: {entry}");
            assert!(
                entry.chars().next().unwrap().is_ascii_lowercase()
                    || entry.chars().next().unwrap().is_ascii_digit(),
                "bad first char: {entry}"
            );
            assert!(
                entry
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-')),
                "bad chars: {entry}"
            );
        }
        assert!(endpoint_secret_slot(SECRET_GROUP_OPENAI, "http://api.openai.com/v1").is_err());
    }

    #[test]
    fn settings_changed_clears_matching_overrides() {
        let host = MockHost::install().with_capabilities(&["storage", "events"]);
        set_engine_override(EngineId::Deepl).unwrap();
        set_language_overrides(Some("en"), Some("ja")).unwrap();
        set_tts_engine_override(TtsEngineId::Edge).unwrap();
        set_doc_bilingual_override(true).unwrap();
        assert_eq!(TranslationConfig::load().engine, EngineId::Deepl);
        assert_eq!(TranslationConfig::load().tts_engine, TtsEngineId::Edge);
        assert!(TranslationConfig::load().doc_bilingual_mode);

        host.set_setting("engine", "\"openai\"");
        clear_overrides_for_changed_keys(r#"["ruyimg.translation.engine"]"#);
        let cfg = TranslationConfig::load();
        assert_eq!(cfg.engine, EngineId::Openai);
        // Unchanged overrides stay intact
        assert_eq!(cfg.target_language, "ja");
        assert_eq!(cfg.tts_engine, TtsEngineId::Edge);
        assert!(cfg.doc_bilingual_mode);
    }

    #[test]
    fn parse_exact_origin_normalizes_and_rejects_ambiguous_authorities() {
        let openai = parse_exact_origin("https://API.OPENAI.COM:443/v1/chat/completions").unwrap();
        assert_eq!(openai.origin, "https://api.openai.com");
        assert!(openai.is_https);
        assert!(!openai.is_loopback);

        let alt_port = parse_exact_origin("https://api.openai.com:8443/v1").unwrap();
        assert_eq!(alt_port.origin, "https://api.openai.com:8443");
        assert_ne!(alt_port.origin, openai.origin);

        let suffix = parse_exact_origin("https://api.openai.com.evil.com/v1").unwrap();
        assert_ne!(suffix.origin, openai.origin);

        let local_v4 = parse_exact_origin("http://127.0.0.1:11434/v1").unwrap();
        assert_eq!(local_v4.origin, "http://127.0.0.1:11434");
        assert!(!local_v4.is_https);
        assert!(local_v4.is_loopback);

        let local_v6 = parse_exact_origin("http://[0:0:0:0:0:0:0:1]:80/v1").unwrap();
        assert_eq!(local_v6.origin, "http://[::1]");
        assert!(local_v6.is_loopback);

        let spoof_lb = parse_exact_origin("http://localhost.evil.com/v1").unwrap();
        assert!(!spoof_lb.is_loopback);
        assert!(!is_loopback_url("http://127.0.0.1.evil.com/v1"));

        for bad in [
            "",
            "ftp://api.openai.com/v1",
            "https://api.openai.com@evil.com/v1",
            "https://api.openai.com\\@evil.com/v1",
            "https://api.openai.com:0/v1",
            "https://api.openai.com:0443/v1",
            "https://api.openai.com:99999/v1",
            "https://api.openai.com./v1",
            "https://api..openai.com/v1",
            "https://api.openai.com /v1",
        ] {
            assert!(parse_exact_origin(bad).is_err(), "expected error for `{bad}`");
        }
    }
}
